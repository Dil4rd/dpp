//! HFS+ image synthesizer for testing.
//!
//! Generates minimal valid HFSX filesystem images in memory, allowing tests
//! to exercise the full parser without external fixture files.

use crate::catalog::{self, CNID_ROOT_FOLDER, CNID_ROOT_PARENT};

/// Default allocation block size.
const BLOCK_SIZE: usize = 4096;
/// B-tree node size, independent of the block size.
const NODE_SIZE: usize = 4096;
const HFSX_SIGNATURE: u16 = 0x4858;
const HFSX_VERSION: u16 = 5;
const CNID_FIRST_USER: u32 = 16;

// Catalog record types
const RECORD_TYPE_FOLDER: u16 = 0x0001;
const RECORD_TYPE_FILE: u16 = 0x0002;
const RECORD_TYPE_FOLDER_THREAD: u16 = 0x0003;
const RECORD_TYPE_FILE_THREAD: u16 = 0x0004;

// B-tree node kinds
const NODE_KIND_INDEX: u8 = 0x00;
const NODE_KIND_HEADER: u8 = 0x01;
const NODE_KIND_LEAF: u8 = 0xFF;

// Extent overflow record constants
const FORK_TYPE_DATA: u8 = 0x00;
const CNID_CATALOG_FILE: u32 = 4;
const CNID_ATTRIBUTES_FILE: u32 = 8;

/// Byte poison written into gap blocks between fragmented extents so any
/// contiguous-read regression fails loudly instead of reading zeros.
const GAP_POISON_BYTE: u8 = 0xEE;

struct FileEntry {
    /// UTF-16 code units, as stored: need not be valid UTF-16.
    name: Vec<u16>,
    content: Vec<u8>,
    mode: u16,
    cnid: u32,
    /// Overrides the fork's declared `logical_size`. `None` means "state the
    /// truth", which is what a real volume does.
    declared_size: Option<u64>,
    /// Resource fork contents, empty for a file without one.
    resource_fork: Vec<u8>,
    /// Extended attributes, written as inline Attributes B-tree records.
    xattrs: Vec<(String, Vec<u8>)>,
    /// Finder `userInfo` (`FndrFileInfo`).
    user_info: catalog::FileInfo,
    /// Extended Finder `finderInfo` (`FndrOpaqueInfo`).
    finder_info: [u8; 16],
    /// HFS+ `createDate`.
    create_date: u32,
    /// HFS+ `contentModDate`.
    content_mod_date: u32,
    /// BSD `owner_flags` (e.g., [`catalog::UF_COMPRESSED`]).
    owner_flags: u8,
    /// Catalog record `flags` (e.g., [`catalog::FLAG_FILE_LOCKED`]).
    flags: u16,
    /// When set, fragment this file's data fork into extents of at most this
    /// many blocks separated by `0xEE`-poisoned gap blocks.
    fragment_blocks: Option<u32>,
}

struct FolderEntry {
    /// UTF-16 code units, as stored: need not be valid UTF-16.
    name: Vec<u16>,
    cnid: u32,
    mode: u16,
    user_info: catalog::FolderInfo,
    finder_info: [u8; 16],
    /// Catalog record `flags` (e.g., [`catalog::FLAG_HAS_ATTRIBUTES`]).
    flags: u16,
}

/// Builds a minimal valid HFSX filesystem image in memory.
///
/// The generated image uses 4096-byte blocks with the following layout:
/// - Block 0: Volume header (at byte offset 1024)
/// - Block 1: Extents overflow B-tree (header node, empty tree)
/// - Block 2: Catalog B-tree header node
/// - Block 3: Catalog B-tree leaf node (all catalog records)
/// - Block 4: Attributes B-tree header node
/// - Block 5: Attributes B-tree leaf node (all attribute records)
/// - Block 6+: File data blocks, then resource fork blocks
pub struct HfsPlusImageBuilder {
    volume_name: Vec<u16>,
    files: Vec<FileEntry>,
    folders: Vec<FolderEntry>,
    next_cnid: u32,
    block_size: usize,
    omit_extents_file: bool,
    volume_attributes: crate::volume::VolumeAttributes,
    journal_info_block: u32,
    catalog_records_per_leaf: Option<usize>,
    attributes_records_per_leaf: Option<usize>,
    fragment_catalog_extents: Option<u32>,
    fragment_attributes_extents: Option<u32>,
}

impl Default for HfsPlusImageBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl HfsPlusImageBuilder {
    /// Create a new builder with volume name "TestVolume".
    pub fn new() -> Self {
        Self {
            volume_name: "TestVolume".encode_utf16().collect(),
            files: Vec::new(),
            folders: Vec::new(),
            next_cnid: CNID_FIRST_USER,
            block_size: BLOCK_SIZE,
            omit_extents_file: false,
            volume_attributes: crate::volume::VolumeAttributes::default(),
            journal_info_block: 0,
            catalog_records_per_leaf: None,
            attributes_records_per_leaf: None,
            fragment_catalog_extents: None,
            fragment_attributes_extents: None,
        }
    }

    /// Cap records per leaf node in the Catalog B-tree, emitting index nodes
    /// (depth >= 2) when records spill past one leaf.
    pub fn catalog_records_per_leaf(&mut self, max_records: usize) -> &mut Self {
        assert!(max_records >= 1);
        self.catalog_records_per_leaf = Some(max_records);
        self
    }

    /// Cap records per leaf node in the Attributes B-tree, emitting index
    /// nodes (depth >= 2) when records spill past one leaf.
    pub fn attributes_records_per_leaf(&mut self, max_records: usize) -> &mut Self {
        assert!(max_records >= 1);
        self.attributes_records_per_leaf = Some(max_records);
        self
    }

    /// Fragment the Catalog B-tree fork into extents of at most
    /// `blocks_per_extent` blocks separated by `0xEE`-poisoned gap blocks,
    /// populating the Extents Overflow B-tree once past eight extents.
    pub fn fragment_catalog_extents(&mut self, blocks_per_extent: u32) -> &mut Self {
        assert!(blocks_per_extent >= 1);
        self.fragment_catalog_extents = Some(blocks_per_extent);
        self
    }

    /// Fragment the Attributes B-tree fork into extents of at most
    /// `blocks_per_extent` blocks separated by `0xEE`-poisoned gap blocks,
    /// populating the Extents Overflow B-tree once past eight extents.
    pub fn fragment_attributes_extents(&mut self, blocks_per_extent: u32) -> &mut Self {
        assert!(blocks_per_extent >= 1);
        self.fragment_attributes_extents = Some(blocks_per_extent);
        self
    }

    /// Fragment the last added file's data fork into extents of at most
    /// `blocks_per_extent` blocks separated by `0xEE`-poisoned gap blocks,
    /// populating the Extents Overflow B-tree once past eight extents.
    pub fn fragment_last_file_extents(&mut self, blocks_per_extent: u32) -> &mut Self {
        assert!(blocks_per_extent >= 1);
        self.files
            .last_mut()
            .expect("call add_file before fragment_last_file_extents")
            .fragment_blocks = Some(blocks_per_extent);
        self
    }

    /// Set the volume header's `attributes` bitmask.
    pub fn volume_attributes(&mut self, attributes: crate::volume::VolumeAttributes) -> &mut Self {
        self.volume_attributes = attributes;
        self
    }

    /// Set the volume header's `journal_info_block` allocation block number.
    pub fn journal_info_block(&mut self, block: u32) -> &mut Self {
        self.journal_info_block = block;
        self
    }

    /// Leave the volume header's `extents_file` fork empty (zero blocks and
    /// logical size), modelling a volume without an Extents Overflow B-tree.
    pub fn without_extents_file(&mut self) -> &mut Self {
        self.omit_extents_file = true;
        self
    }

    /// Use `block_size`-byte allocation blocks instead of 4096. B-tree nodes
    /// stay 4096 bytes, so `block_size` may be any power of two from 512 up
    /// (values below 4096 allow multi-block and straddling nodes).
    pub fn block_size(&mut self, block_size: u32) -> &mut Self {
        assert!(block_size.is_power_of_two() && block_size >= 512);
        self.block_size = block_size as usize;
        self
    }

    /// Name the volume `name` instead of "TestVolume". It is stored in the
    /// root folder's record and thread record.
    pub fn volume_name(&mut self, name: &str) -> &mut Self {
        self.volume_name_utf16(&name.encode_utf16().collect::<Vec<_>>())
    }

    /// Like [`Self::volume_name`], with the name as raw UTF-16 code units,
    /// which need not be valid UTF-16.
    pub fn volume_name_utf16(&mut self, name: &[u16]) -> &mut Self {
        self.volume_name = name.to_vec();
        self
    }

    /// Add a file to the root directory. `mode` is the Unix permission bits
    /// (e.g., 0o644). The S_IFREG bit is added automatically.
    ///
    /// `name` is the on-disk catalog name, written verbatim: it may contain
    /// `/` or `:`.
    pub fn add_file(&mut self, name: &str, content: &[u8], mode: u16) -> &mut Self {
        self.add_file_utf16(&name.encode_utf16().collect::<Vec<_>>(), content, mode)
    }

    /// Like [`Self::add_file`], with the name as raw UTF-16 code units,
    /// which need not be valid UTF-16 (an unpaired surrogate, say).
    pub fn add_file_utf16(&mut self, name: &[u16], content: &[u8], mode: u16) -> &mut Self {
        let cnid = self.next_cnid;
        self.next_cnid += 1;
        self.files.push(FileEntry {
            name: name.to_vec(),
            content: content.to_vec(),
            mode,
            cnid,
            declared_size: None,
            resource_fork: Vec::new(),
            xattrs: Vec::new(),
            user_info: catalog::FileInfo::default(),
            finder_info: [0u8; 16],
            create_date: 0,
            content_mod_date: 0,
            owner_flags: 0,
            flags: 0,
            fragment_blocks: None,
        });
        self
    }

    /// Add a file with a resource fork and no extended attributes.
    pub fn add_file_with_resource_fork(
        &mut self,
        name: &str,
        content: &[u8],
        resource_fork: &[u8],
        mode: u16,
    ) -> &mut Self {
        self.add_file(name, content, mode);
        self.files
            .last_mut()
            .expect("add_file just pushed an entry")
            .resource_fork = resource_fork.to_vec();
        self
    }

    /// Add a file carrying Finder `user_info` and extended `finder_info`.
    pub fn add_file_with_finder_info(
        &mut self,
        name: &str,
        content: &[u8],
        mode: u16,
        user_info: catalog::FileInfo,
        finder_info: [u8; 16],
    ) -> &mut Self {
        self.add_file(name, content, mode);
        self.set_last_file_finder_info(user_info, finder_info)
    }

    /// Set Finder `user_info` and extended `finder_info` on the most recently
    /// added file.
    pub fn set_last_file_finder_info(
        &mut self,
        user_info: catalog::FileInfo,
        finder_info: [u8; 16],
    ) -> &mut Self {
        let entry = self.files.last_mut().expect("no file added yet");
        entry.user_info = user_info;
        entry.finder_info = finder_info;
        self
    }

    /// Set `create_date` and `content_mod_date` on the most recently added
    /// file.
    pub fn set_last_file_dates(&mut self, create_date: u32, content_mod_date: u32) -> &mut Self {
        let entry = self.files.last_mut().expect("no file added yet");
        entry.create_date = create_date;
        entry.content_mod_date = content_mod_date;
        self
    }

    /// Set BSD `owner_flags` (e.g. [`catalog::UF_COMPRESSED`]) on the most
    /// recently added file.
    pub fn set_last_file_owner_flags(&mut self, owner_flags: u8) -> &mut Self {
        let entry = self.files.last_mut().expect("no file added yet");
        entry.owner_flags = owner_flags;
        self
    }

    /// Set catalog record `flags` (e.g. [`catalog::FLAG_FILE_LOCKED`]) on the
    /// most recently added file.
    pub fn set_last_file_flags(&mut self, flags: u16) -> &mut Self {
        let entry = self.files.last_mut().expect("no file added yet");
        entry.flags = flags;
        self
    }

    /// Add an empty folder directly under the root directory.
    pub fn add_folder(&mut self, name: &str, mode: u16) -> &mut Self {
        let cnid = self.next_cnid;
        self.next_cnid += 1;
        self.folders.push(FolderEntry {
            name: name.encode_utf16().collect(),
            cnid,
            mode,
            user_info: catalog::FolderInfo::default(),
            finder_info: [0u8; 16],
            flags: 0,
        });
        self
    }

    /// Set Finder `user_info` and extended `finder_info` on the most recently
    /// added folder.
    pub fn set_last_folder_finder_info(
        &mut self,
        user_info: catalog::FolderInfo,
        finder_info: [u8; 16],
    ) -> &mut Self {
        let entry = self.folders.last_mut().expect("no folder added yet");
        entry.user_info = user_info;
        entry.finder_info = finder_info;
        self
    }

    /// Set catalog record `flags` (e.g. [`catalog::FLAG_HAS_ATTRIBUTES`]) on
    /// the most recently added folder.
    pub fn set_last_folder_flags(&mut self, flags: u16) -> &mut Self {
        let entry = self.folders.last_mut().expect("no folder added yet");
        entry.flags = flags;
        self
    }

    /// Add a file carrying extended attributes and, optionally, a resource
    /// fork. Together these build a decmpfs-compressed file: the attribute
    /// holds the `com.apple.decmpfs` header, the fork holds the blocks.
    pub fn add_file_with_xattrs(
        &mut self,
        name: &str,
        content: &[u8],
        mode: u16,
        xattrs: &[(&str, &[u8])],
        resource_fork: &[u8],
    ) -> &mut Self {
        self.add_file(name, content, mode);
        let entry = self
            .files
            .last_mut()
            .expect("add_file just pushed an entry");
        entry.resource_fork = resource_fork.to_vec();
        entry.xattrs = xattrs
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.to_vec()))
            .collect();
        self
    }

    /// Add a file whose fork claims to be `declared_size` bytes while only
    /// `content` is actually allocated, modelling a volume whose extent chain
    /// ends before the file does. Used to test that readers do not present a
    /// short read as a complete file.
    pub fn add_file_with_declared_size(
        &mut self,
        name: &str,
        content: &[u8],
        mode: u16,
        declared_size: u64,
    ) -> &mut Self {
        self.add_file(name, content, mode);
        self.files
            .last_mut()
            .expect("add_file just pushed an entry")
            .declared_size = Some(declared_size);
        self
    }

    /// Build the HFSX image and return the raw bytes.
    pub fn build(&self) -> Vec<u8> {
        let block_size = self.block_size;
        let blocks_for_bytes = |bytes: usize| bytes.div_ceil(block_size) as u32;
        let count_extents = |blocks: u32, frag: Option<u32>| -> usize {
            if blocks == 0 {
                0
            } else if let Some(chunk) = frag {
                blocks.div_ceil(chunk) as usize
            } else {
                1
            }
        };

        // Pass 1: build Attributes B-tree and a sizing pass of Catalog B-tree
        // so we know exact node counts and overflow record counts before
        // allocating physical blocks.
        let attributes_bytes = self.build_attributes_btree_bytes();
        let placeholder_extents: Vec<Vec<(u32, u32)>> = vec![Vec::new(); self.files.len()];
        let sizing_catalog_bytes =
            self.build_catalog_btree_bytes(&placeholder_extents, &placeholder_extents);

        let catalog_blocks = blocks_for_bytes(sizing_catalog_bytes.len());
        let raw_attributes_blocks = blocks_for_bytes(attributes_bytes.len());
        // Preserve the legacy 2-node reservation (blocks 4-5 at 4096-byte
        // blocks) for default single-node/empty Attributes B-trees so existing
        // tests expecting file data at block 6 keep the exact same layout.
        let attributes_blocks = if self.attributes_records_per_leaf.is_none()
            && self.fragment_attributes_extents.is_none()
            && block_size >= NODE_SIZE
        {
            raw_attributes_blocks.max(blocks_for_bytes(2 * NODE_SIZE))
        } else {
            raw_attributes_blocks
        };
        let file_block_counts: Vec<u32> = self
            .files
            .iter()
            .map(|f| blocks_for_bytes(f.content.len()))
            .collect();
        let rsrc_block_counts: Vec<u32> = self
            .files
            .iter()
            .map(|f| blocks_for_bytes(f.resource_fork.len()))
            .collect();

        let overflow_count = if self.omit_extents_file {
            0
        } else {
            let mut total = 0usize;
            let add_overflow = |n_extents: usize, total: &mut usize| {
                if n_extents > 8 {
                    *total += (n_extents - 8).div_ceil(8);
                }
            };
            add_overflow(
                count_extents(catalog_blocks, self.fragment_catalog_extents),
                &mut total,
            );
            add_overflow(
                count_extents(attributes_blocks, self.fragment_attributes_extents),
                &mut total,
            );
            for (i, file) in self.files.iter().enumerate() {
                add_overflow(
                    count_extents(file_block_counts[i], file.fragment_blocks),
                    &mut total,
                );
                add_overflow(count_extents(rsrc_block_counts[i], None), &mut total);
            }
            total
        };

        let sizing_overflow_records: Vec<Vec<u8>> = (0..overflow_count)
            .map(|i| build_extent_overflow_record(0, 0, i as u32, &[]))
            .collect();
        let sizing_extents_bytes = build_btree_bytes(&sizing_overflow_records, None, 10, 0);
        let extents_blocks = blocks_for_bytes(sizing_extents_bytes.len());

        // Allocate physical blocks (preserving the legacy layout for default options).
        let first_system_block = (1024usize + 512).div_ceil(block_size) as u32;
        let mut next_block = first_system_block;
        let mut gap_blocks = Vec::new();

        let extents_extents = if self.omit_extents_file {
            Vec::new()
        } else {
            allocate_fork_extents(extents_blocks, None, &mut next_block, &mut gap_blocks)
        };
        let catalog_extents = allocate_fork_extents(
            catalog_blocks,
            self.fragment_catalog_extents,
            &mut next_block,
            &mut gap_blocks,
        );
        let attributes_extents = allocate_fork_extents(
            attributes_blocks,
            self.fragment_attributes_extents,
            &mut next_block,
            &mut gap_blocks,
        );

        let mut file_extents: Vec<Vec<(u32, u32)>> = Vec::with_capacity(self.files.len());
        let mut rsrc_extents: Vec<Vec<(u32, u32)>> = Vec::with_capacity(self.files.len());
        for (i, file) in self.files.iter().enumerate() {
            file_extents.push(allocate_fork_extents(
                file_block_counts[i],
                file.fragment_blocks,
                &mut next_block,
                &mut gap_blocks,
            ));
            rsrc_extents.push(allocate_fork_extents(
                rsrc_block_counts[i],
                None,
                &mut next_block,
                &mut gap_blocks,
            ));
        }

        let total_blocks = next_block;
        let mut image = vec![0u8; total_blocks as usize * block_size];

        // Poison inter-extent gaps so contiguous-read regressions fail loudly.
        for gap_block in gap_blocks {
            let start = gap_block as usize * block_size;
            image[start..start + block_size].fill(GAP_POISON_BYTE);
        }

        // Pass 2: build real Catalog B-tree and Extents Overflow B-tree bytes.
        let catalog_bytes = self.build_catalog_btree_bytes(&file_extents, &rsrc_extents);
        debug_assert_eq!(catalog_bytes.len(), sizing_catalog_bytes.len());

        let mut overflow_entries: Vec<(u32, u8, u32, Vec<u8>)> = Vec::new();
        if !self.omit_extents_file {
            collect_overflow_records(
                CNID_CATALOG_FILE,
                FORK_TYPE_DATA,
                &catalog_extents,
                &mut overflow_entries,
            );
            collect_overflow_records(
                CNID_ATTRIBUTES_FILE,
                FORK_TYPE_DATA,
                &attributes_extents,
                &mut overflow_entries,
            );
            for (i, file) in self.files.iter().enumerate() {
                collect_overflow_records(
                    file.cnid,
                    FORK_TYPE_DATA,
                    &file_extents[i],
                    &mut overflow_entries,
                );
                collect_overflow_records(file.cnid, 0xFF, &rsrc_extents[i], &mut overflow_entries);
            }
            overflow_entries.sort_by_key(|&(fid, ft, sb, _)| (fid, ft, sb));
        }
        let overflow_records: Vec<Vec<u8>> =
            overflow_entries.into_iter().map(|(_, _, _, r)| r).collect();
        let extents_bytes = build_btree_bytes(&overflow_records, None, 10, 0);
        debug_assert_eq!(extents_bytes.len(), sizing_extents_bytes.len());

        // Block 0: Volume header at offset 1024
        write_volume_header(
            &mut image,
            block_size,
            total_blocks,
            self.files.len() as u32,
            1 + self.folders.len() as u32,
            self.next_cnid,
            &extents_extents,
            extents_bytes.len() as u64,
            &catalog_extents,
            catalog_bytes.len() as u64,
            &attributes_extents,
            (attributes_blocks as u64 * block_size as u64).max(attributes_bytes.len() as u64),
            self.omit_extents_file,
            self.volume_attributes,
            self.journal_info_block,
        );

        if !self.omit_extents_file {
            write_bytes_to_extents(&mut image, block_size, &extents_extents, &extents_bytes);
        }
        write_bytes_to_extents(&mut image, block_size, &catalog_extents, &catalog_bytes);
        write_bytes_to_extents(
            &mut image,
            block_size,
            &attributes_extents,
            &attributes_bytes,
        );

        for (i, file) in self.files.iter().enumerate() {
            if !file.content.is_empty() {
                write_bytes_to_extents(&mut image, block_size, &file_extents[i], &file.content);
            }
            if !file.resource_fork.is_empty() {
                write_bytes_to_extents(
                    &mut image,
                    block_size,
                    &rsrc_extents[i],
                    &file.resource_fork,
                );
            }
        }

        image
    }

    /// Build the Attributes B-tree bytes (header + leaf/index nodes), sorted by
    /// `(fileID, name)` as `hfs_attrkeycompare` requires.
    fn build_attributes_btree_bytes(&self) -> Vec<u8> {
        let mut records: Vec<(u32, Vec<u16>, Vec<u8>)> = Vec::new();
        for file in &self.files {
            for (name, value) in &file.xattrs {
                records.push((
                    file.cnid,
                    name.encode_utf16().collect(),
                    build_inline_attribute(file.cnid, name, value),
                ));
            }
        }
        records.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let raw_records: Vec<Vec<u8>> = records.into_iter().map(|(_, _, r)| r).collect();
        build_btree_bytes(&raw_records, self.attributes_records_per_leaf, 266, 0)
    }

    fn build_catalog_btree_bytes(
        &self,
        file_extents: &[Vec<(u32, u32)>],
        rsrc_extents: &[Vec<(u32, u32)>],
    ) -> Vec<u8> {
        // Build all catalog records in sorted order: (parent_id, name)
        let mut records: Vec<Vec<u8>> = Vec::new();

        // 1. Root folder record: key=(1, volume_name)
        let root_valence = (self.files.len() + self.folders.len()) as u32;
        records.push(build_catalog_entry_utf16(
            CNID_ROOT_PARENT,
            &self.volume_name,
            &build_folder_record(CNID_ROOT_FOLDER, root_valence, 0o040755),
        ));

        // 2. Root folder thread: key=(2, "")
        records.push(build_catalog_entry_utf16(
            CNID_ROOT_FOLDER,
            &[],
            &build_thread_record_utf16(
                RECORD_TYPE_FOLDER_THREAD,
                CNID_ROOT_PARENT,
                &self.volume_name,
            ),
        ));

        // 3. Direct children (files and folders): key=(2, name) sorted by raw UTF-16 name
        enum Child<'a> {
            File(usize, &'a FileEntry),
            Folder(&'a FolderEntry),
        }
        impl Child<'_> {
            fn name(&self) -> &[u16] {
                match self {
                    Self::File(_, f) => &f.name,
                    Self::Folder(d) => &d.name,
                }
            }
        }
        let mut children: Vec<Child<'_>> = self
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| Child::File(i, f))
            .chain(self.folders.iter().map(Child::Folder))
            .collect();
        children.sort_by(|a, b| a.name().cmp(b.name()));

        for child in children {
            match child {
                Child::File(orig_idx, file) => {
                    let data_exts = &file_extents[orig_idx];
                    let rsrc_exts = &rsrc_extents[orig_idx];
                    let data_blocks: u32 = data_exts.iter().map(|e| e.1).sum();
                    let rsrc_blocks: u32 = rsrc_exts.iter().map(|e| e.1).sum();
                    records.push(build_catalog_entry_utf16(
                        CNID_ROOT_FOLDER,
                        &file.name,
                        &build_file_record_with_extents(
                            file.cnid,
                            file.declared_size.unwrap_or(file.content.len() as u64),
                            data_blocks,
                            data_exts,
                            0o100000 | file.mode,
                            file.resource_fork.len() as u64,
                            rsrc_blocks,
                            rsrc_exts,
                            &file.user_info,
                            &file.finder_info,
                            file.create_date,
                            file.content_mod_date,
                            file.owner_flags,
                            file.flags,
                        ),
                    ));
                }
                Child::Folder(folder) => {
                    records.push(build_catalog_entry_utf16(
                        CNID_ROOT_FOLDER,
                        &folder.name,
                        &build_folder_record_with_meta(
                            folder.cnid,
                            0,
                            0o040000 | folder.mode,
                            &folder.user_info,
                            &folder.finder_info,
                            folder.flags,
                        ),
                    ));
                }
            }
        }

        // 4. Thread records: key=(cnid, "") sorted by CNID
        let mut threads: Vec<(u32, u16, &[u16])> = self
            .files
            .iter()
            .map(|f| (f.cnid, RECORD_TYPE_FILE_THREAD, f.name.as_slice()))
            .chain(
                self.folders
                    .iter()
                    .map(|d| (d.cnid, RECORD_TYPE_FOLDER_THREAD, d.name.as_slice())),
            )
            .collect();
        threads.sort_by_key(|(cnid, _, _)| *cnid);
        for (cnid, record_type, name) in threads {
            records.push(build_catalog_entry_utf16(
                cnid,
                &[],
                &build_thread_record_utf16(record_type, CNID_ROOT_FOLDER, name),
            ));
        }

        build_btree_bytes(
            &records,
            self.catalog_records_per_leaf,
            516,
            crate::btree::KEY_COMPARE_BINARY as u8,
        )
    }
}

// ---------------------------------------------------------------------------
// Binary layout helpers
// ---------------------------------------------------------------------------

fn allocate_fork_extents(
    total_blocks: u32,
    fragment_blocks: Option<u32>,
    next_block: &mut u32,
    gap_blocks: &mut Vec<u32>,
) -> Vec<(u32, u32)> {
    if total_blocks == 0 {
        return Vec::new();
    }
    let Some(chunk) = fragment_blocks else {
        let start = *next_block;
        *next_block += total_blocks;
        return vec![(start, total_blocks)];
    };
    let mut extents = Vec::new();
    let mut remaining = total_blocks;
    while remaining > 0 {
        let count = remaining.min(chunk);
        extents.push((*next_block, count));
        *next_block += count;
        remaining -= count;
        if remaining > 0 {
            gap_blocks.push(*next_block);
            *next_block += 1;
        }
    }
    extents
}

fn write_bytes_to_extents(
    image: &mut [u8],
    block_size: usize,
    extents: &[(u32, u32)],
    data: &[u8],
) {
    let mut src_pos = 0usize;
    for &(start_block, block_count) in extents {
        if src_pos >= data.len() {
            break;
        }
        let dst_start = start_block as usize * block_size;
        let extent_len = block_count as usize * block_size;
        let to_copy = (data.len() - src_pos).min(extent_len);
        image[dst_start..dst_start + to_copy].copy_from_slice(&data[src_pos..src_pos + to_copy]);
        src_pos += to_copy;
    }
    assert_eq!(src_pos, data.len(), "extent allocation too small for data");
}

fn collect_overflow_records(
    file_id: u32,
    fork_type: u8,
    extents: &[(u32, u32)],
    out: &mut Vec<(u32, u8, u32, Vec<u8>)>,
) {
    if extents.len() <= 8 {
        return;
    }
    let mut start_block: u32 = extents[..8].iter().map(|&(_, c)| c).sum();
    for chunk in extents[8..].chunks(8) {
        out.push((
            file_id,
            fork_type,
            start_block,
            build_extent_overflow_record(file_id, fork_type, start_block, chunk),
        ));
        start_block += chunk.iter().map(|&(_, c)| c).sum::<u32>();
    }
}

fn build_extent_overflow_record(
    file_id: u32,
    fork_type: u8,
    start_block: u32,
    extents: &[(u32, u32)],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(2 + 10 + 64);
    push_u16(&mut buf, 10); // keyLength: fork_type(1) + pad(1) + file_id(4) + start_block(4)
    buf.push(fork_type);
    buf.push(0); // pad
    push_u32(&mut buf, file_id);
    push_u32(&mut buf, start_block);
    for i in 0..8 {
        let (start, count) = extents.get(i).copied().unwrap_or((0, 0));
        push_u32(&mut buf, start);
        push_u32(&mut buf, count);
    }
    buf
}

fn build_btree_bytes(
    records: &[Vec<u8>],
    max_records_per_leaf: Option<usize>,
    max_key_length: u16,
    key_compare_type: u8,
) -> Vec<u8> {
    if records.is_empty() {
        let mut out = vec![0u8; NODE_SIZE];
        write_btree_header_node_full(
            &mut out,
            0,
            0,
            0,
            0,
            0,
            0,
            1,
            max_key_length,
            key_compare_type,
        );
        return out;
    }

    let max_per_node = max_records_per_leaf.unwrap_or(usize::MAX);
    let pack_chunks = |items: &[Vec<u8>], cap: usize| -> Vec<Vec<Vec<u8>>> {
        let mut chunks: Vec<Vec<Vec<u8>>> = Vec::new();
        let mut cur: Vec<Vec<u8>> = Vec::new();
        let mut used = 14usize;
        for item in items {
            let need = item.len();
            let offset_bytes = (cur.len() + 2) * 2;
            let fits = cur.len() < cap && used + need + offset_bytes <= NODE_SIZE;
            if !cur.is_empty() && !fits {
                chunks.push(cur);
                cur = Vec::new();
                used = 14;
            }
            assert!(
                14 + need + 4 <= NODE_SIZE,
                "single B-tree record ({need} bytes) exceeds node size {NODE_SIZE}"
            );
            used += need;
            cur.push(item.clone());
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        chunks
    };

    let leaf_chunks = pack_chunks(records, max_per_node);
    let num_leaves = leaf_chunks.len();

    // Build levels bottom-up so arbitrarily large trees get valid index roots.
    type BTreeNodeChunks = Vec<Vec<u8>>;
    type BTreeLevel = (u8, u8, Vec<BTreeNodeChunks>);
    let mut levels: Vec<BTreeLevel> = vec![(NODE_KIND_LEAF, 1, leaf_chunks)];
    let mut height = 2u8;
    // Track node numbers assigned top-down once we know level counts:
    // header=0, then highest index level .. down to leaves.
    while levels.last().unwrap().2.len() > 1 {
        let child_count = levels.last().unwrap().2.len();
        // Placeholder index records for sizing the parent level.
        let child_first_keys: Vec<&[u8]> = levels
            .last()
            .unwrap()
            .2
            .iter()
            .map(|c| {
                let first = &c[0];
                let key_len = u16::from_be_bytes([first[0], first[1]]) as usize;
                &first[..2 + key_len]
            })
            .collect();
        let idx_records: Vec<Vec<u8>> = (0..child_count)
            .map(|i| {
                let mut r = Vec::with_capacity(child_first_keys[i].len() + 4);
                r.extend_from_slice(child_first_keys[i]);
                push_u32(&mut r, 0);
                r
            })
            .collect();
        let parent_chunks = pack_chunks(&idx_records, usize::MAX);
        levels.push((NODE_KIND_INDEX, height, parent_chunks));
        height += 1;
    }

    // Assign node numbers top-down starting at 1 (node 0 is the header node).
    let mut level_starts = vec![0u32; levels.len()];
    let mut next_node = 1u32;
    for lvl_idx in (0..levels.len()).rev() {
        level_starts[lvl_idx] = next_node;
        next_node += levels[lvl_idx].2.len() as u32;
    }
    let total_nodes = next_node;
    let root_node = 1u32;
    let first_leaf = level_starts[0];
    let last_leaf = first_leaf + num_leaves as u32 - 1;
    let tree_depth = levels.len() as u16;

    // Fill real child node numbers into every index level.
    for lvl_idx in 1..levels.len() {
        let mut child_node = level_starts[lvl_idx - 1];
        for chunk in &mut levels[lvl_idx].2 {
            for rec in chunk {
                let pos = rec.len() - 4;
                rec[pos..].copy_from_slice(&child_node.to_be_bytes());
                child_node += 1;
            }
        }
    }

    let mut out = vec![0u8; total_nodes as usize * NODE_SIZE];
    write_btree_header_node_full(
        &mut out,
        0,
        tree_depth,
        root_node,
        records.len() as u32,
        first_leaf,
        last_leaf,
        total_nodes,
        max_key_length,
        key_compare_type,
    );

    for (lvl_idx, (kind, lvl_height, chunks)) in levels.iter().enumerate() {
        let base = level_starts[lvl_idx];
        for (i, chunk) in chunks.iter().enumerate() {
            let node_num = base + i as u32;
            let fwd = if i + 1 < chunks.len() {
                node_num + 1
            } else {
                0
            };
            let bwd = if i > 0 { node_num - 1 } else { 0 };
            write_node_bytes(
                &mut out,
                node_num as usize * NODE_SIZE,
                *kind,
                *lvl_height,
                fwd,
                bwd,
                chunk,
            );
        }
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn write_volume_header(
    image: &mut [u8],
    block_size: usize,
    total_blocks: u32,
    file_count: u32,
    folder_count: u32,
    next_cnid: u32,
    extents_extents: &[(u32, u32)],
    extents_logical_size: u64,
    catalog_extents: &[(u32, u32)],
    catalog_logical_size: u64,
    attributes_extents: &[(u32, u32)],
    attributes_logical_size: u64,
    omit_extents_file: bool,
    volume_attributes: crate::volume::VolumeAttributes,
    journal_info_block: u32,
) {
    let total_for = |exts: &[(u32, u32)]| -> u32 { exts.iter().map(|&(_, c)| c).sum() };
    let mut buf = Vec::with_capacity(512);
    push_u16(&mut buf, HFSX_SIGNATURE);
    push_u16(&mut buf, HFSX_VERSION);
    push_u32(&mut buf, volume_attributes.bits());
    push_u32(&mut buf, 0); // last_mounted_version
    push_u32(&mut buf, journal_info_block);
    push_u32(&mut buf, 0); // create_date
    push_u32(&mut buf, 0); // modify_date
    push_u32(&mut buf, 0); // backup_date
    push_u32(&mut buf, 0); // checked_date
    push_u32(&mut buf, file_count);
    push_u32(&mut buf, folder_count);
    push_u32(&mut buf, block_size as u32);
    push_u32(&mut buf, total_blocks);
    push_u32(&mut buf, 0); // free_blocks
    push_u32(&mut buf, 0); // next_allocation
    push_u32(&mut buf, 0); // rsrc_clump_size
    push_u32(&mut buf, 0); // data_clump_size
    push_u32(&mut buf, next_cnid);
    push_u32(&mut buf, 0); // write_count
    push_u64(&mut buf, 0); // encoding_bitmap
    for _ in 0..8 {
        push_u32(&mut buf, 0); // finder_info
    }
    // allocation_file (empty)
    push_fork_data(&mut buf, 0, 0, 0, 0);
    if omit_extents_file {
        push_fork_data(&mut buf, 0, 0, 0, 0);
    } else {
        push_fork_data_extents(
            &mut buf,
            extents_logical_size,
            total_for(extents_extents),
            extents_extents,
        );
    }
    push_fork_data_extents(
        &mut buf,
        catalog_logical_size,
        total_for(catalog_extents),
        catalog_extents,
    );
    push_fork_data_extents(
        &mut buf,
        attributes_logical_size,
        total_for(attributes_extents),
        attributes_extents,
    );
    // startup_file (empty)
    push_fork_data(&mut buf, 0, 0, 0, 0);

    buf.resize(512, 0);
    image[1024..1024 + 512].copy_from_slice(&buf);
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn write_btree_header_node(
    image: &mut [u8],
    offset: usize,
    root_node: u32,
    leaf_records: u32,
    max_key_length: u16,
    key_compare_type: u8,
) {
    let depth = if root_node > 0 { 1u16 } else { 0u16 };
    let total_nodes = if root_node > 0 { 2u32 } else { 1u32 };
    write_btree_header_node_full(
        image,
        offset,
        depth,
        root_node,
        leaf_records,
        root_node,
        root_node,
        total_nodes,
        max_key_length,
        key_compare_type,
    );
}

#[cfg(test)]
fn write_leaf_node(image: &mut [u8], offset: usize, records: &[Vec<u8>]) {
    write_node_bytes(image, offset, NODE_KIND_LEAF, 1, 0, 0, records);
}

#[allow(clippy::too_many_arguments)]
fn write_btree_header_node_full(
    image: &mut [u8],
    offset: usize,
    tree_depth: u16,
    root_node: u32,
    leaf_records: u32,
    first_leaf: u32,
    last_leaf: u32,
    total_nodes: u32,
    max_key_length: u16,
    key_compare_type: u8,
) {
    let node = &mut image[offset..offset + NODE_SIZE];

    // Node descriptor (14 bytes)
    let mut hdr = Vec::with_capacity(64);
    push_u32(&mut hdr, 0); // forward_link
    push_u32(&mut hdr, 0); // backward_link
    hdr.push(NODE_KIND_HEADER);
    hdr.push(0); // height
    push_u16(&mut hdr, 1); // num_records
    push_u16(&mut hdr, 0); // reserved

    // Header record (starts at offset 14)
    push_u16(&mut hdr, tree_depth);
    push_u32(&mut hdr, root_node);
    push_u32(&mut hdr, leaf_records);
    push_u32(&mut hdr, first_leaf);
    push_u32(&mut hdr, last_leaf);
    push_u16(&mut hdr, NODE_SIZE as u16); // node_size
    push_u16(&mut hdr, max_key_length);
    push_u32(&mut hdr, total_nodes);
    push_u32(&mut hdr, 0); // free_nodes
    push_u16(&mut hdr, 0); // reserved
    push_u32(&mut hdr, 0); // clump_size
    hdr.push(0); // btree_type
    hdr.push(key_compare_type);
    push_u32(&mut hdr, 0); // attributes

    let record_end = hdr.len() as u16;
    node[..hdr.len()].copy_from_slice(&hdr);

    // Offset table: 2 entries for num_records=1
    let record_start: u16 = 14;
    write_u16_at(node, NODE_SIZE - 2, record_start); // record_offsets[0]
    write_u16_at(node, NODE_SIZE - 4, record_end); // record_offsets[1]
}

fn write_node_bytes(
    image: &mut [u8],
    offset: usize,
    kind: u8,
    height: u8,
    forward_link: u32,
    backward_link: u32,
    records: &[Vec<u8>],
) {
    let node = &mut image[offset..offset + NODE_SIZE];
    let num_records = records.len() as u16;

    // Node descriptor
    let mut desc = Vec::with_capacity(14);
    push_u32(&mut desc, forward_link);
    push_u32(&mut desc, backward_link);
    desc.push(kind);
    desc.push(height);
    push_u16(&mut desc, num_records);
    push_u16(&mut desc, 0); // reserved
    node[..14].copy_from_slice(&desc);

    // Write records and collect offsets
    let mut offsets: Vec<u16> = Vec::with_capacity(records.len() + 1);
    let mut pos: u16 = 14;

    for record in records {
        offsets.push(pos);
        let end = pos as usize + record.len();
        node[pos as usize..end].copy_from_slice(record);
        pos = end as u16;
    }
    offsets.push(pos); // free space offset

    // Write offset table at end of node (entry 0 at node_end-2, entry 1 at node_end-4, ...)
    for (i, &off) in offsets.iter().enumerate() {
        write_u16_at(node, NODE_SIZE - (i + 1) * 2, off);
    }
}

// ---------------------------------------------------------------------------
// Catalog record builders
// ---------------------------------------------------------------------------

#[cfg(test)]
fn build_catalog_entry(parent_id: u32, name: &str, record_data: &[u8]) -> Vec<u8> {
    build_catalog_entry_utf16(
        parent_id,
        &name.encode_utf16().collect::<Vec<_>>(),
        record_data,
    )
}

fn build_catalog_entry_utf16(parent_id: u32, name: &[u16], record_data: &[u8]) -> Vec<u8> {
    let name_bytes = encode_u16be(name);
    let name_len = name_bytes.len() / 2;
    let key_length = 4 + 2 + name_bytes.len(); // parent_id + name_length + name

    let mut buf = Vec::new();
    push_u16(&mut buf, key_length as u16);
    push_u32(&mut buf, parent_id);
    push_u16(&mut buf, name_len as u16);
    buf.extend_from_slice(&name_bytes);

    // Record data starts at offset 2 + key_length, aligned to even
    let mut record_offset = 2 + key_length;
    if !record_offset.is_multiple_of(2) {
        record_offset += 1;
    }
    buf.resize(record_offset, 0);
    buf.extend_from_slice(record_data);
    buf
}

fn build_folder_record(folder_id: u32, valence: u32, mode: u16) -> Vec<u8> {
    build_folder_record_with_meta(
        folder_id,
        valence,
        mode,
        &catalog::FolderInfo::default(),
        &[0u8; 16],
        0,
    )
}

fn build_folder_record_with_meta(
    folder_id: u32,
    valence: u32,
    mode: u16,
    user_info: &catalog::FolderInfo,
    finder_info: &[u8; 16],
    flags: u16,
) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u16(&mut buf, RECORD_TYPE_FOLDER);
    push_u16(&mut buf, flags);
    push_u32(&mut buf, valence);
    push_u32(&mut buf, folder_id);
    for _ in 0..5 {
        push_u32(&mut buf, 0); // dates
    }
    push_bsd_info(&mut buf, mode, 0);
    push_folder_info(&mut buf, user_info);
    buf.extend_from_slice(finder_info);
    push_u32(&mut buf, 0); // text_encoding
    buf
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_file_record_with_meta(
    file_id: u32,
    logical_size: u64,
    start_block: u32,
    block_count: u32,
    mode: u16,
    rsrc_size: u64,
    rsrc_start_block: u32,
    rsrc_block_count: u32,
    user_info: &catalog::FileInfo,
    finder_info: &[u8; 16],
    create_date: u32,
    content_mod_date: u32,
    owner_flags: u8,
    flags: u16,
) -> Vec<u8> {
    let data_ext = if block_count == 0 {
        Vec::new()
    } else {
        vec![(start_block, block_count)]
    };
    let rsrc_ext = if rsrc_block_count == 0 {
        Vec::new()
    } else {
        vec![(rsrc_start_block, rsrc_block_count)]
    };
    build_file_record_with_extents(
        file_id,
        logical_size,
        block_count,
        &data_ext,
        mode,
        rsrc_size,
        rsrc_block_count,
        &rsrc_ext,
        user_info,
        finder_info,
        create_date,
        content_mod_date,
        owner_flags,
        flags,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_file_record_with_extents(
    file_id: u32,
    logical_size: u64,
    data_total_blocks: u32,
    data_extents: &[(u32, u32)],
    mode: u16,
    rsrc_size: u64,
    rsrc_total_blocks: u32,
    rsrc_extents: &[(u32, u32)],
    user_info: &catalog::FileInfo,
    finder_info: &[u8; 16],
    create_date: u32,
    content_mod_date: u32,
    owner_flags: u8,
    flags: u16,
) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u16(&mut buf, RECORD_TYPE_FILE);
    push_u16(&mut buf, flags);
    push_u32(&mut buf, 0); // reserved
    push_u32(&mut buf, file_id);
    push_u32(&mut buf, create_date);
    push_u32(&mut buf, content_mod_date);
    for _ in 0..3 {
        push_u32(&mut buf, 0); // attribute_mod, access, backup dates
    }
    push_bsd_info(&mut buf, mode, owner_flags);
    push_file_info(&mut buf, user_info);
    buf.extend_from_slice(finder_info);
    push_u32(&mut buf, 0); // text_encoding
    push_u32(&mut buf, 0); // reserved2
    push_fork_data_extents(&mut buf, logical_size, data_total_blocks, data_extents);
    push_fork_data_extents(&mut buf, rsrc_size, rsrc_total_blocks, rsrc_extents);
    buf
}

fn push_file_info(buf: &mut Vec<u8>, info: &catalog::FileInfo) {
    buf.extend_from_slice(&info.file_type);
    buf.extend_from_slice(&info.file_creator);
    push_u16(buf, info.finder_flags);
    push_u16(buf, info.location.0 as u16);
    push_u16(buf, info.location.1 as u16);
    push_u16(buf, info.reserved as u16);
}

fn push_folder_info(buf: &mut Vec<u8>, info: &catalog::FolderInfo) {
    push_u16(buf, info.window_bounds.0 as u16);
    push_u16(buf, info.window_bounds.1 as u16);
    push_u16(buf, info.window_bounds.2 as u16);
    push_u16(buf, info.window_bounds.3 as u16);
    push_u16(buf, info.finder_flags);
    push_u16(buf, info.location.0);
    push_u16(buf, info.location.1);
    push_u16(buf, info.reserved as u16);
}

/// Build a `kHFSPlusAttrInlineData` record: the attribute key followed by
/// `recordType u32 | reserved[2] u32 | attrSize u32 | attrData`.
fn build_inline_attribute(file_id: u32, name: &str, value: &[u8]) -> Vec<u8> {
    let name_bytes = encode_utf16be(name);
    // keyLength counts everything after itself: pad(2), fileID(4),
    // startBlock(4), attrNameLen(2), then the name — Apple's
    // `kHFSPlusAttrKeyMinimumLength` of 12, plus the name.
    let key_length = 12 + name_bytes.len();

    let mut buf = Vec::new();
    push_u16(&mut buf, key_length as u16);
    push_u16(&mut buf, 0); // pad
    push_u32(&mut buf, file_id);
    push_u32(&mut buf, 0); // start_block
    push_u16(&mut buf, (name_bytes.len() / 2) as u16);
    buf.extend_from_slice(&name_bytes);
    if !buf.len().is_multiple_of(2) {
        buf.push(0);
    }

    push_u32(&mut buf, 0x10); // kHFSPlusAttrInlineData
    push_u32(&mut buf, 0); // reserved[0]
    push_u32(&mut buf, 0); // reserved[1]
    push_u32(&mut buf, value.len() as u32);
    buf.extend_from_slice(value);
    buf
}

#[cfg(test)]
fn build_thread_record(record_type: u16, parent_id: u32, name: &str) -> Vec<u8> {
    build_thread_record_utf16(
        record_type,
        parent_id,
        &name.encode_utf16().collect::<Vec<_>>(),
    )
}

fn build_thread_record_utf16(record_type: u16, parent_id: u32, name: &[u16]) -> Vec<u8> {
    let name_bytes = encode_u16be(name);
    let name_len = name_bytes.len() / 2;

    let mut buf = Vec::new();
    push_u16(&mut buf, record_type);
    push_u16(&mut buf, 0); // reserved
    push_u32(&mut buf, parent_id);
    push_u16(&mut buf, name_len as u16);
    buf.extend_from_slice(&name_bytes);
    buf
}

// ---------------------------------------------------------------------------
// Primitive helpers
// ---------------------------------------------------------------------------

fn push_bsd_info(buf: &mut Vec<u8>, mode: u16, owner_flags: u8) {
    push_u32(buf, 0); // owner_id
    push_u32(buf, 0); // group_id
    buf.push(0); // admin_flags
    buf.push(owner_flags);
    push_u16(buf, mode);
    push_u32(buf, 0); // special
}

fn push_fork_data(
    buf: &mut Vec<u8>,
    logical_size: u64,
    total_blocks: u32,
    start_block: u32,
    block_count: u32,
) {
    let ext = if block_count == 0 {
        &[][..]
    } else {
        &[(start_block, block_count)][..]
    };
    push_fork_data_extents(buf, logical_size, total_blocks, ext);
}

fn push_fork_data_extents(
    buf: &mut Vec<u8>,
    logical_size: u64,
    total_blocks: u32,
    extents: &[(u32, u32)],
) {
    push_u64(buf, logical_size);
    push_u32(buf, 0); // clump_size
    push_u32(buf, total_blocks);
    for i in 0..8 {
        let (start, count) = extents.get(i).copied().unwrap_or((0, 0));
        push_u32(buf, start);
        push_u32(buf, count);
    }
}

fn encode_utf16be(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|cp| cp.to_be_bytes()).collect()
}

fn encode_u16be(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|cp| cp.to_be_bytes()).collect()
}

fn push_u16(buf: &mut Vec<u8>, val: u16) {
    buf.extend_from_slice(&val.to_be_bytes());
}

fn push_u32(buf: &mut Vec<u8>, val: u32) {
    buf.extend_from_slice(&val.to_be_bytes());
}

fn push_u64(buf: &mut Vec<u8>, val: u64) {
    buf.extend_from_slice(&val.to_be_bytes());
}

fn write_u16_at(buf: &mut [u8], offset: usize, val: u16) {
    let bytes = val.to_be_bytes();
    buf[offset] = bytes[0];
    buf[offset + 1] = bytes[1];
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
