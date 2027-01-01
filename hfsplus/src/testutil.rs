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

/// Where the system files sit for a given block size: the volume header in
/// block 0, then the extents B-tree (one node), the catalog and the
/// attributes B-trees (two nodes each), then file data. At the default
/// 4096-byte blocks that is blocks 1, 2-3, 4-5, and data from block 6.
struct Layout {
    block_size: usize,
    extents: (u32, u32),
    catalog: (u32, u32),
    attributes: (u32, u32),
    first_data_block: u32,
}

impl Layout {
    fn new(block_size: usize) -> Self {
        let blocks_for = |nodes: usize| (nodes * NODE_SIZE).div_ceil(block_size) as u32;
        let extents = (1, blocks_for(1));
        let catalog = (extents.0 + extents.1, blocks_for(2));
        let attributes = (catalog.0 + catalog.1, blocks_for(2));
        Layout {
            block_size,
            extents,
            catalog,
            attributes,
            first_data_block: attributes.0 + attributes.1,
        }
    }

    /// Byte offset of node `node` of a B-tree whose fork starts at `start`.
    fn node_offset(&self, start: u32, node: usize) -> usize {
        start as usize * self.block_size + node * NODE_SIZE
    }
}

// Catalog record types
const RECORD_TYPE_FOLDER: u16 = 0x0001;
const RECORD_TYPE_FILE: u16 = 0x0002;
const RECORD_TYPE_FOLDER_THREAD: u16 = 0x0003;
const RECORD_TYPE_FILE_THREAD: u16 = 0x0004;

// B-tree node kinds
const NODE_KIND_HEADER: u8 = 0x01;
const NODE_KIND_LEAF: u8 = 0xFF;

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
        }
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
    /// stay 4096 bytes, so `block_size` must be at least 4096 and a power of
    /// two. The image holds every file's data, so it grows with the block
    /// size.
    pub fn block_size(&mut self, block_size: u32) -> &mut Self {
        assert!(block_size.is_power_of_two() && block_size as usize >= NODE_SIZE);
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
        let layout = Layout::new(self.block_size);
        let block_size = self.block_size;

        // Calculate block allocation for file data and resource forks
        let mut data_block = layout.first_data_block;
        let mut file_blocks: Vec<(u32, u32)> = Vec::new();
        let mut rsrc_blocks: Vec<(u32, u32)> = Vec::new();

        let allocate = |content: &[u8], next: &mut u32| {
            let blocks = if content.is_empty() {
                0
            } else {
                content.len().div_ceil(block_size) as u32
            };
            let start = *next;
            *next += blocks;
            (start, blocks)
        };

        for file in &self.files {
            file_blocks.push(allocate(&file.content, &mut data_block));
            rsrc_blocks.push(allocate(&file.resource_fork, &mut data_block));
        }

        let total_blocks = data_block;
        let mut image = vec![0u8; total_blocks as usize * block_size];

        // Block 0: Volume header at offset 1024
        write_volume_header(
            &mut image,
            &layout,
            total_blocks,
            self.files.len() as u32,
            1 + self.folders.len() as u32,
            self.next_cnid,
            self.omit_extents_file,
            self.volume_attributes,
            self.journal_info_block,
        );

        // Extents overflow B-tree header node (empty tree)
        if !self.omit_extents_file {
            write_btree_header_node(
                &mut image,
                layout.node_offset(layout.extents.0, 0),
                0,
                0,
                10,
                0,
            );
        }

        // Catalog B-tree header node, then its leaf node
        let num_catalog_records = 2 + (self.files.len() + self.folders.len()) * 2;
        write_btree_header_node(
            &mut image,
            layout.node_offset(layout.catalog.0, 0),
            1,
            num_catalog_records as u32,
            516,
            crate::btree::KEY_COMPARE_BINARY as u8,
        );
        self.write_catalog_leaf(&mut image, &layout, &file_blocks, &rsrc_blocks);

        // Attributes B-tree
        self.write_attributes_btree(&mut image, &layout);

        // File data, then resource forks
        for (i, file) in self.files.iter().enumerate() {
            for (content, (start_block, _)) in [
                (&file.content, file_blocks[i]),
                (&file.resource_fork, rsrc_blocks[i]),
            ] {
                if content.is_empty() {
                    continue;
                }
                let offset = start_block as usize * block_size;
                image[offset..offset + content.len()].copy_from_slice(content);
            }
        }

        image
    }

    /// Write the Attributes B-tree header and its single leaf of inline
    /// records, sorted by `(fileID, name)` as `hfs_attrkeycompare` requires.
    fn write_attributes_btree(&self, image: &mut [u8], layout: &Layout) {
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

        let count = records.len() as u32;
        // Node numbers are relative to the attributes fork: the header is
        // node 0 and the leaf node 1.
        let root = if count == 0 { 0 } else { 1 };
        let start = layout.attributes.0;
        write_btree_header_node(image, layout.node_offset(start, 0), root, count, 266, 0);

        if count > 0 {
            let records: Vec<Vec<u8>> = records.into_iter().map(|(_, _, r)| r).collect();
            write_leaf_node(image, layout.node_offset(start, 1), &records);
        }
    }

    fn write_catalog_leaf(
        &self,
        image: &mut [u8],
        layout: &Layout,
        file_blocks: &[(u32, u32)],
        rsrc_blocks: &[(u32, u32)],
    ) {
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
                    let (start_block, block_count) = file_blocks[orig_idx];
                    let (rsrc_start, rsrc_count) = rsrc_blocks[orig_idx];
                    records.push(build_catalog_entry_utf16(
                        CNID_ROOT_FOLDER,
                        &file.name,
                        &build_file_record_with_meta(
                            file.cnid,
                            file.declared_size.unwrap_or(file.content.len() as u64),
                            start_block,
                            block_count,
                            0o100000 | file.mode,
                            file.resource_fork.len() as u64,
                            rsrc_start,
                            rsrc_count,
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

        // The leaf is node 1 of the catalog fork
        write_leaf_node(image, layout.node_offset(layout.catalog.0, 1), &records);
    }
}

// ---------------------------------------------------------------------------
// Binary layout helpers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn write_volume_header(
    image: &mut [u8],
    layout: &Layout,
    total_blocks: u32,
    file_count: u32,
    folder_count: u32,
    next_cnid: u32,
    omit_extents_file: bool,
    volume_attributes: crate::volume::VolumeAttributes,
    journal_info_block: u32,
) {
    let system_fork = |buf: &mut Vec<u8>, (start, blocks): (u32, u32)| {
        let bytes = blocks as u64 * layout.block_size as u64;
        push_fork_data(buf, bytes, blocks, start, blocks);
    };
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
    push_u32(&mut buf, layout.block_size as u32);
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
        system_fork(&mut buf, layout.extents);
    }
    system_fork(&mut buf, layout.catalog);
    system_fork(&mut buf, layout.attributes);
    // startup_file (empty)
    push_fork_data(&mut buf, 0, 0, 0, 0);

    buf.resize(512, 0);
    image[1024..1024 + 512].copy_from_slice(&buf);
}

fn write_btree_header_node(
    image: &mut [u8],
    offset: usize,
    root_node: u32,
    leaf_records: u32,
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
    let depth = if root_node > 0 { 1u16 } else { 0u16 };
    let total_nodes = if root_node > 0 { 2u32 } else { 1u32 };
    let first_leaf = root_node;
    let last_leaf = root_node;

    push_u16(&mut hdr, depth);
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

fn write_leaf_node(image: &mut [u8], offset: usize, records: &[Vec<u8>]) {
    let node = &mut image[offset..offset + NODE_SIZE];
    let num_records = records.len() as u16;

    // Node descriptor
    let mut desc = Vec::with_capacity(14);
    push_u32(&mut desc, 0); // forward_link
    push_u32(&mut desc, 0); // backward_link
    desc.push(NODE_KIND_LEAF);
    desc.push(1); // height (1 for leaf)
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
    push_fork_data(
        &mut buf,
        logical_size,
        block_count,
        start_block,
        block_count,
    );
    push_fork_data(
        &mut buf,
        rsrc_size,
        rsrc_block_count,
        rsrc_start_block,
        rsrc_block_count,
    );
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
    push_u64(buf, logical_size);
    push_u32(buf, 0); // clump_size
    push_u32(buf, total_blocks);
    push_u32(buf, start_block);
    push_u32(buf, block_count);
    // Extents 1-7 (empty)
    for _ in 1..8 {
        push_u32(buf, 0);
        push_u32(buf, 0);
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
