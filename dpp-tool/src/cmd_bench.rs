use std::io::Cursor;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::style::*;

pub(crate) fn run(
    dmg_path: &Path,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let dmg_str = dmg_path.display();

    header(&format!("Benchmark: {dmg_str}"));

    // Stage 1: DMG open
    section("Stage 1: DMG Open (UDIF parse)");
    let t = Instant::now();
    let mut pipeline = crate::pipeline::open_pipeline_quiet(dmg_path)?;
    let dmg_time = t.elapsed();
    let partitions = pipeline.partitions();
    kv("Time", &format_duration(dmg_time));
    kv("Partitions found", &partitions.len().to_string());

    // Find main partition size
    let main_partition = partitions
        .iter()
        .find(|p| p.name.contains("Apple_HFS") || p.name.contains("Apple_APFS"))
        .or_else(|| partitions.iter().max_by_key(|p| p.size));

    if let Some(mp) = main_partition {
        kv(
            "Main partition",
            &format!("{} ({})", mp.name, format_size(mp.size)),
        );
    }

    // Determine filesystem type label from partition metadata
    let has_hfs = partitions.iter().any(|p| {
        matches!(
            p.partition_type,
            udif::PartitionType::Hfs | udif::PartitionType::Hfsx
        )
    });
    let fs_label = if has_hfs { "HFS+" } else { "APFS" };

    // Stage 2: Filesystem extraction
    section(&format!(
        "Stage 2: {fs_label} Extraction (decompress + parse)"
    ));
    let t = Instant::now();
    let fs_result = pipeline.open_filesystem_with_mode(mode);
    let fs_time = t.elapsed();

    let (d, r, b, g, y, rd) = (dim(), reset(), bold(), green(), yellow(), red());

    match fs_result {
        Ok(mut fs) => {
            let vi = fs.volume_info();
            kv("Time", &format_duration(fs_time));
            kv("Block size", &format!("{} bytes", vi.block_size));
            kv("Files", &format_commas(vi.file_count));
            kv("Directories", &format_commas(vi.directory_count));

            if let Some(mp) = main_partition
                && mp.size > 0
                && fs_time.as_secs_f64() > 0.0
            {
                let throughput = mp.size as f64 / fs_time.as_secs_f64() / (1024.0 * 1024.0);
                kv_highlight("Throughput", &format!("{:.1} MB/s", throughput));
            }

            // Stage 3: Filesystem walk
            section("Stage 3: Filesystem Walk (B-tree traversal)");
            let t = Instant::now();
            let entries = fs.walk()?;
            let walk_time = t.elapsed();
            let file_count = entries
                .iter()
                .filter(|e| e.entry.kind == dpp::FsEntryKind::File)
                .count();
            let dir_count = entries
                .iter()
                .filter(|e| e.entry.kind == dpp::FsEntryKind::Directory)
                .count();
            let total_size: u64 = entries.iter().map(|e| e.entry.size).sum();
            kv("Time", &format_duration(walk_time));
            kv("Files", &format_commas(file_count as u64));
            kv("Directories", &format_commas(dir_count as u64));
            kv("Total content", &format_size(total_size));

            if !entries.is_empty() && walk_time.as_secs_f64() > 0.0 {
                kv_highlight(
                    "Entries/sec",
                    &format!("{:.0}", entries.len() as f64 / walk_time.as_secs_f64()),
                );
            }

            // Stage 4: PKG discovery
            let mut pkg_time = None;
            let mut pbzx_total_time = None;
            let mut payload_label = "PBZX payload";
            let pkg_files: Vec<String> = entries
                .iter()
                .filter(|e| e.entry.kind == dpp::FsEntryKind::File)
                .filter_map(|e| e.path_str().ok().filter(|p| p.ends_with(".pkg")))
                .collect();

            if !pkg_files.is_empty() {
                section("Stage 4: PKG Open (XAR parse)");
                let pkg_path = &pkg_files[0];
                let t = Instant::now();
                let pkg = fs.open_pkg_with_mode(pkg_path, mode)?;
                let pkg_time_local = t.elapsed();
                pkg_time = Some(pkg_time_local);
                kv("Time", &format_duration(pkg_time_local));
                kv("Package", pkg_path);
                kv(
                    "Type",
                    if pkg.is_product_package() {
                        "product"
                    } else {
                        "component"
                    },
                );
                kv("Components", &pkg.components().len().to_string());
                kv("XAR entries", &pkg.xar().files().len().to_string());

                // Stage 5: PBZX payload
                let components = pkg.components();
                if !components.is_empty() {
                    section("Stage 5: Payload (decompress + CPIO parse)");
                    let comp = &components[0];
                    let payload_path = if comp.is_empty() {
                        "Payload".to_string()
                    } else {
                        format!("{comp}/Payload")
                    };

                    // Find payload size
                    if let Some(payload_file) = pkg.xar().find(&payload_path)
                        && let Some(data) = &payload_file.data
                    {
                        kv("Component", if comp.is_empty() { "(root)" } else { comp });
                        kv("Compressed payload", &format_size(data.length));
                        kv("Uncompressed payload", &format_size(data.size));
                    }

                    let mut pkg_mut = fs.open_pkg_with_mode(pkg_path, mode)?;
                    let t = Instant::now();
                    let payload = pkg_mut.payload(comp)?;
                    let payload_time = t.elapsed();
                    kv("Payload read time", &format_duration(payload_time));

                    if payload.len() >= 4 && &payload[..4] == b"pbzx" {
                        let t = Instant::now();
                        let archive = match dpp::pbzx_archive(
                            Cursor::new(&payload),
                            crate::pipeline::limits().payload,
                        ) {
                            Ok(archive) => archive,
                            Err(e) if e.limit_exceeded().is_some() => {
                                warn_msg(&format!("payload not decompressed: {e}"));
                                return Ok(());
                            }
                            Err(e) => return Err(e.into()),
                        };
                        let pbzx_entries = archive.list()?;
                        let pbzx_time = t.elapsed();

                        kv("PBZX parse time", &format_duration(pbzx_time));
                        kv("CPIO entries", &format_commas(pbzx_entries.len() as u64));

                        if !payload.is_empty() && pbzx_time.as_secs_f64() > 0.0 {
                            let throughput =
                                payload.len() as f64 / pbzx_time.as_secs_f64() / (1024.0 * 1024.0);
                            kv_highlight("PBZX throughput", &format!("{:.1} MB/s", throughput));
                        }

                        pbzx_total_time = Some(payload_time + pbzx_time);
                    } else if !payload.is_empty() {
                        // gzip or bare CPIO: dpp reads these through
                        // open_payload, which reads the payload again, so this
                        // times the read and the decode together.
                        let t = Instant::now();
                        let decoded = fs
                            .open_payload(&mut pkg_mut, comp)
                            .and_then(|archive| Ok(archive.list()?));
                        match decoded {
                            Ok(entries) => {
                                let decode_time = t.elapsed();
                                kv("Read + decode time", &format_duration(decode_time));
                                kv("CPIO entries", &format_commas(entries.len() as u64));
                                payload_label = "Payload (gzip/CPIO)";
                                pbzx_total_time = Some(decode_time);
                            }
                            Err(e) => warn_msg(&format!("payload not decoded: {e}")),
                        }
                    }
                }
            }

            // Summary
            section("Pipeline Summary");
            let extraction_label = format!("{fs_label} extraction");
            let mut stages: Vec<(&str, Duration)> = vec![
                ("DMG open", dmg_time),
                (extraction_label.as_str(), fs_time),
                ("Filesystem walk", walk_time),
            ];
            if let Some(t) = pkg_time {
                stages.push(("PKG open", t));
            }
            if let Some(t) = pbzx_total_time {
                stages.push((payload_label, t));
            }
            let total: Duration = stages.iter().map(|(_, t)| *t).sum();
            outln!();
            outln!("  {d}Stage{r}                        {d}Time{r}          {d}%{r}");
            outln!("  {d}{}{r}", "-".repeat(50));

            let bar_total = 40;
            for (name, time) in &stages {
                let pct = time.as_secs_f64() / total.as_secs_f64() * 100.0;
                let bar_len = ((pct / 100.0 * bar_total as f64) as usize).min(bar_total);
                let bar: String = (0..bar_len).map(|_| '#').collect();
                let color = if pct > 50.0 {
                    rd
                } else if pct > 20.0 {
                    y
                } else {
                    g
                };
                outln!(
                    "  {:<25} {:>10}  {color}{:>5.1}%{r}  {color}{bar}{r}",
                    name,
                    format_duration(*time),
                    pct,
                );
            }
            outln!("  {d}{}{r}", "-".repeat(50));
            outln!("  {b}{:<25}{r} {:>10}", "Total", format_duration(total),);
            outln!();
        }
        Err(dpp::DppError::NoFilesystemPartition) => {
            outln!("  {y}No HFS+ or APFS partition found. Skipping filesystem stages.{r}");

            section("Pipeline Summary");
            outln!();
            kv("DMG open", &format_duration(dmg_time));
            outln!("  {d}(Filesystem stages skipped — no compatible partition){r}");
            outln!();
        }
        Err(e) => return Err(e.into()),
    }

    Ok(())
}
