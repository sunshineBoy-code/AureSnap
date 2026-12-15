//! Build script that embeds `assets/hg_prism.ico` (RT_GROUP_ICON ID=1 + RT_ICON IDs 1..=N)
//! and Windows `VS_VERSION_INFO` (RT_VERSION ID=1) into a native x86_64 COFF `.rsrc` object
//! file linked into `AureSnap.exe`, with zero external resource-compiler dependencies.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const LANG_EN_US: u32 = 0x0409;

const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_REL_AMD64_ADDR32NB: u16 = 0x0003;
const IMAGE_SYM_CLASS_STATIC: u8 = 3;
const IMAGE_SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
const IMAGE_SCN_ALIGN_4BYTES: u32 = 0x0030_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;

struct IcoFrame {
    width: u8,
    height: u8,
    color_count: u8,
    reserved: u8,
    planes: u16,
    bit_count: u16,
    data: Vec<u8>,
}

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn parse_ico(bytes: &[u8]) -> Result<Vec<IcoFrame>, String> {
    if bytes.len() < 6 {
        return Err("ICO file too small".to_string());
    }
    let reserved = read_u16_le(bytes, 0);
    let icon_type = read_u16_le(bytes, 2);
    let count = read_u16_le(bytes, 4) as usize;
    if reserved != 0 || icon_type != 1 || count == 0 {
        return Err(format!(
            "invalid ICO header: reserved={reserved}, type={icon_type}, count={count}"
        ));
    }

    let dir_end = 6 + count * 16;
    if bytes.len() < dir_end {
        return Err("truncated ICO directory entries".to_string());
    }

    let mut frames = Vec::with_capacity(count);
    for i in 0..count {
        let base = 6 + i * 16;
        let width = bytes[base];
        let height = bytes[base + 1];
        let color_count = bytes[base + 2];
        let entry_reserved = bytes[base + 3];
        let planes = read_u16_le(bytes, base + 4);
        let bit_count = read_u16_le(bytes, base + 6);
        let size = read_u32_le(bytes, base + 8) as usize;
        let offset = read_u32_le(bytes, base + 12) as usize;

        let end = offset
            .checked_add(size)
            .ok_or_else(|| "ICO frame offset overflow".to_string())?;
        if end > bytes.len() || size == 0 {
            return Err(format!(
                "ICO frame {i} out of bounds: offset={offset}, size={size}, file_len={}",
                bytes.len()
            ));
        }

        frames.push(IcoFrame {
            width,
            height,
            color_count,
            reserved: entry_reserved,
            planes: if planes == 0 { 1 } else { planes },
            bit_count: if bit_count == 0 { 32 } else { bit_count },
            data: bytes[offset..end].to_vec(),
        });
    }

    Ok(frames)
}

fn build_group_icon_data(frames: &[IcoFrame]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + frames.len() * 14);
    out.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    out.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICON)
    out.extend_from_slice(&(frames.len() as u16).to_le_bytes()); // idCount

    for (idx, frame) in frames.iter().enumerate() {
        out.push(frame.width);
        out.push(frame.height);
        out.push(frame.color_count);
        out.push(frame.reserved);
        out.extend_from_slice(&frame.planes.to_le_bytes());
        out.extend_from_slice(&frame.bit_count.to_le_bytes());
        out.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&((idx + 1) as u16).to_le_bytes()); // nID (1-based RT_ICON ID)
    }

    out
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16() {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
}

fn build_version_string_node(key: &str, value: &str) -> Vec<u8> {
    let mut node = Vec::new();
    let val_units = value.encode_utf16().count() + 1; // includes terminating NUL
    node.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    node.extend_from_slice(&(val_units as u16).to_le_bytes()); // wValueLength in UTF-16 words
    node.extend_from_slice(&1u16.to_le_bytes()); // wType = 1 (text)
    push_utf16_nul(&mut node, key);
    pad4(&mut node);
    push_utf16_nul(&mut node, value);

    let len = node.len() as u16;
    node[0..2].copy_from_slice(&len.to_le_bytes());
    node
}

fn build_version_info() -> Vec<u8> {
    // 1. StringTable ("040904b0")
    let mut string_table = Vec::new();
    string_table.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    string_table.extend_from_slice(&0u16.to_le_bytes()); // wValueLength
    string_table.extend_from_slice(&1u16.to_le_bytes()); // wType = 1 (text)
    push_utf16_nul(&mut string_table, "040904b0");
    pad4(&mut string_table);

    let version = concat!(env!("CARGO_PKG_VERSION"), ".0");
    let entries = [
        ("ProductName", "AureSnap"),
        (
            "FileDescription",
            "AureSnap — 极速原生截图·贴图·OCR·长截图·翻译工具",
        ),
        ("FileVersion", version),
        ("ProductVersion", version),
        ("OriginalFilename", "AureSnap.exe"),
        ("InternalName", "AureSnap"),
    ];
    for (i, (k, v)) in entries.iter().enumerate() {
        let child = build_version_string_node(k, v);
        string_table.extend_from_slice(&child);
        if i + 1 < entries.len() {
            pad4(&mut string_table);
        }
    }
    let st_len = string_table.len() as u16;
    string_table[0..2].copy_from_slice(&st_len.to_le_bytes());

    // 2. StringFileInfo
    let mut sfi = Vec::new();
    sfi.extend_from_slice(&0u16.to_le_bytes());
    sfi.extend_from_slice(&0u16.to_le_bytes());
    sfi.extend_from_slice(&1u16.to_le_bytes());
    push_utf16_nul(&mut sfi, "StringFileInfo");
    pad4(&mut sfi);
    sfi.extend_from_slice(&string_table);
    let sfi_len = sfi.len() as u16;
    sfi[0..2].copy_from_slice(&sfi_len.to_le_bytes());

    // 3. Var ("Translation")
    let mut var_node = Vec::new();
    var_node.extend_from_slice(&0u16.to_le_bytes());
    var_node.extend_from_slice(&4u16.to_le_bytes()); // wValueLength = 4 bytes
    var_node.extend_from_slice(&0u16.to_le_bytes()); // wType = 0 (binary)
    push_utf16_nul(&mut var_node, "Translation");
    pad4(&mut var_node);
    var_node.extend_from_slice(&(LANG_EN_US as u16).to_le_bytes());
    var_node.extend_from_slice(&0x04B0u16.to_le_bytes()); // Unicode code page 1200
    let var_len = var_node.len() as u16;
    var_node[0..2].copy_from_slice(&var_len.to_le_bytes());

    // 4. VarFileInfo
    let mut vfi = Vec::new();
    vfi.extend_from_slice(&0u16.to_le_bytes());
    vfi.extend_from_slice(&0u16.to_le_bytes());
    vfi.extend_from_slice(&1u16.to_le_bytes());
    push_utf16_nul(&mut vfi, "VarFileInfo");
    pad4(&mut vfi);
    vfi.extend_from_slice(&var_node);
    let vfi_len = vfi.len() as u16;
    vfi[0..2].copy_from_slice(&vfi_len.to_le_bytes());

    // 5. VS_VERSION_INFO root
    let mut root = Vec::new();
    root.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    root.extend_from_slice(&52u16.to_le_bytes()); // wValueLength = sizeof(VS_FIXEDFILEINFO)
    root.extend_from_slice(&0u16.to_le_bytes()); // wType = 0 (binary)
    push_utf16_nul(&mut root, "VS_VERSION_INFO");
    pad4(&mut root);

    // VS_FIXEDFILEINFO (52 bytes)
    let major = env!("CARGO_PKG_VERSION_MAJOR").parse::<u16>().unwrap();
    let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u16>().unwrap();
    let patch = env!("CARGO_PKG_VERSION_PATCH").parse::<u16>().unwrap();
    let ver_ms = (u32::from(major) << 16) | u32::from(minor);
    let ver_ls = u32::from(patch) << 16;
    let fixed_fields: [u32; 13] = [
        0xFEEF_04BD, // dwSignature
        0x0001_0000, // dwStrucVersion
        ver_ms,      // dwFileVersionMS
        ver_ls,      // dwFileVersionLS
        ver_ms,      // dwProductVersionMS
        ver_ls,      // dwProductVersionLS
        0x0000_003F, // dwFileFlagsMask
        0x0000_0000, // dwFileFlags
        0x0004_0004, // dwFileOS = VOS_NT_WINDOWS32
        0x0000_0001, // dwFileType = VFT_APP
        0x0000_0000, // dwFileSubtype
        0x0000_0000, // dwFileDateMS
        0x0000_0000, // dwFileDateLS
    ];
    for word in fixed_fields {
        root.extend_from_slice(&word.to_le_bytes());
    }
    pad4(&mut root);

    root.extend_from_slice(&sfi);
    pad4(&mut root);
    root.extend_from_slice(&vfi);

    let root_len = root.len() as u16;
    root[0..2].copy_from_slice(&root_len.to_le_bytes());
    root
}

struct ResourceTypeGroup {
    type_id: u32,
    items: Vec<(u32, u32, Vec<u8>)>, // (resource_id, lang_id, data)
}

fn push_resource_dir_header(buf: &mut Vec<u8>, id_count: u16) {
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    buf.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    buf.extend_from_slice(&id_count.to_le_bytes()); // NumberOfIdEntries
}

/// Builds a valid x86_64 COFF `.o` object containing a `.rsrc` section with the supplied
/// resource groups (must be sorted ascending by `type_id`, and items sorted ascending by `id`).
fn build_coff_rsrc_object(mut groups: Vec<ResourceTypeGroup>) -> Vec<u8> {
    groups.sort_by_key(|g| g.type_id);
    for g in &mut groups {
        g.items.sort_by_key(|(id, lang, _)| (*id, *lang));
    }

    // Calculate layout offsets inside `.rsrc`:
    // 1. Root directory (type level)
    let root_dir_size = 16 + groups.len() * 8;

    // 2. Name/ID directories (one per type)
    let mut type_dir_offsets = Vec::with_capacity(groups.len());
    let mut cursor = root_dir_size;
    for g in &groups {
        type_dir_offsets.push(cursor);
        cursor += 16 + g.items.len() * 8;
    }

    // 3. Language directories (one per (type, id))
    let total_items: usize = groups.iter().map(|g| g.items.len()).sum();
    let mut lang_dir_offsets = Vec::with_capacity(total_items);
    for g in &groups {
        for _ in &g.items {
            lang_dir_offsets.push(cursor);
            cursor += 16 + 8; // 1 language entry per item
        }
    }

    // 4. IMAGE_RESOURCE_DATA_ENTRY table (16 bytes each)
    let data_entries_offset = cursor;
    cursor += total_items * 16;
    cursor = (cursor + 3) & !3;

    // 5. Raw resource data blobs (each 4-byte aligned)
    let mut blob_offsets = Vec::with_capacity(total_items);
    for g in &groups {
        for (_, _, data) in &g.items {
            blob_offsets.push(cursor);
            cursor += data.len();
            cursor = (cursor + 3) & !3;
        }
    }

    let mut rsrc = Vec::with_capacity(cursor);

    // Write 1. Root directory
    push_resource_dir_header(&mut rsrc, groups.len() as u16);
    for (gi, g) in groups.iter().enumerate() {
        rsrc.extend_from_slice(&g.type_id.to_le_bytes());
        let subdir_off = 0x8000_0000u32 | (type_dir_offsets[gi] as u32);
        rsrc.extend_from_slice(&subdir_off.to_le_bytes());
    }

    // Write 2. Type -> ID directories
    let mut flat_idx = 0usize;
    for g in &groups {
        push_resource_dir_header(&mut rsrc, g.items.len() as u16);
        for (res_id, _, _) in &g.items {
            rsrc.extend_from_slice(&res_id.to_le_bytes());
            let lang_off = 0x8000_0000u32 | (lang_dir_offsets[flat_idx] as u32);
            rsrc.extend_from_slice(&lang_off.to_le_bytes());
            flat_idx += 1;
        }
    }

    // Write 3. ID -> Language directories
    flat_idx = 0;
    for g in &groups {
        for (_, lang_id, _) in &g.items {
            push_resource_dir_header(&mut rsrc, 1);
            rsrc.extend_from_slice(&lang_id.to_le_bytes());
            let entry_off = (data_entries_offset + flat_idx * 16) as u32;
            rsrc.extend_from_slice(&entry_off.to_le_bytes());
            flat_idx += 1;
        }
    }

    // Write 4. IMAGE_RESOURCE_DATA_ENTRY records + collect ADDR32NB relocations
    let mut reloc_offsets = Vec::with_capacity(total_items);
    flat_idx = 0;
    for g in &groups {
        for (_, _, data) in &g.items {
            let offset_field_pos = rsrc.len() as u32;
            reloc_offsets.push(offset_field_pos);
            rsrc.extend_from_slice(&(blob_offsets[flat_idx] as u32).to_le_bytes()); // OffsetToData (relocated)
            rsrc.extend_from_slice(&(data.len() as u32).to_le_bytes()); // Size
            rsrc.extend_from_slice(&0u32.to_le_bytes()); // CodePage
            rsrc.extend_from_slice(&0u32.to_le_bytes()); // Reserved
            flat_idx += 1;
        }
    }
    pad4(&mut rsrc);

    // Write 5. Raw resource payloads
    for g in &groups {
        for (_, _, data) in &g.items {
            rsrc.extend_from_slice(data);
            pad4(&mut rsrc);
        }
    }

    // Wrap `.rsrc` into an x86_64 COFF object file.
    let ptr_to_raw_data: u32 = 20 + 40;
    let ptr_to_relocs: u32 = ptr_to_raw_data + rsrc.len() as u32;
    let reloc_bytes_len: u32 = (reloc_offsets.len() * 10) as u32;
    let ptr_to_symtab: u32 = ptr_to_relocs + reloc_bytes_len;

    let mut obj = Vec::with_capacity((ptr_to_symtab + 18 + 4) as usize);

    // COFF File Header (20 bytes)
    obj.extend_from_slice(&IMAGE_FILE_MACHINE_AMD64.to_le_bytes()); // Machine
    obj.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    obj.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    obj.extend_from_slice(&ptr_to_symtab.to_le_bytes()); // PointerToSymbolTable
    obj.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols
    obj.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    obj.extend_from_slice(&0u16.to_le_bytes()); // Characteristics

    // Section Header for `.rsrc` (40 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0"); // Name
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    obj.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    obj.extend_from_slice(&ptr_to_raw_data.to_le_bytes()); // PointerToRawData
    obj.extend_from_slice(&ptr_to_relocs.to_le_bytes()); // PointerToRelocations
    obj.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    obj.extend_from_slice(&(reloc_offsets.len() as u16).to_le_bytes()); // NumberOfRelocations
    obj.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    let section_chars =
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_ALIGN_4BYTES | IMAGE_SCN_MEM_READ;
    obj.extend_from_slice(&section_chars.to_le_bytes()); // Characteristics

    // Section raw data
    obj.extend_from_slice(&rsrc);

    // Relocation entries (10 bytes each)
    for rel_off in reloc_offsets {
        obj.extend_from_slice(&rel_off.to_le_bytes()); // VirtualAddress
        obj.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex (.rsrc)
        obj.extend_from_slice(&IMAGE_REL_AMD64_ADDR32NB.to_le_bytes()); // Type
    }

    // Symbol table: 1 section symbol for `.rsrc` (18 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0"); // Name
    obj.extend_from_slice(&0u32.to_le_bytes()); // Value
    obj.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber (1-based)
    obj.extend_from_slice(&0u16.to_le_bytes()); // Type
    obj.push(IMAGE_SYM_CLASS_STATIC); // StorageClass
    obj.push(0); // NumberOfAuxSymbols

    // Empty COFF String Table (4-byte size header)
    obj.extend_from_slice(&4u32.to_le_bytes());

    obj
}

fn main() {
    println!("cargo:rerun-if-changed=assets/hg_prism.ico");
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os != "windows" || target_arch != "x86_64" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("assets").join("hg_prism.ico");
    let ico_bytes = fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));
    let frames = parse_ico(&ico_bytes)
        .unwrap_or_else(|e| panic!("failed to parse {}: {e}", ico_path.display()));

    let icon_items: Vec<(u32, u32, Vec<u8>)> = frames
        .iter()
        .enumerate()
        .map(|(i, f)| ((i + 1) as u32, LANG_EN_US, f.data.clone()))
        .collect();
    let group_icon_data = build_group_icon_data(&frames);
    let version_info_data = build_version_info();

    let groups = vec![
        ResourceTypeGroup {
            type_id: RT_ICON,
            items: icon_items,
        },
        ResourceTypeGroup {
            type_id: RT_GROUP_ICON,
            items: vec![(1, LANG_EN_US, group_icon_data)],
        },
        ResourceTypeGroup {
            type_id: RT_VERSION,
            items: vec![(1, LANG_EN_US, version_info_data)],
        },
    ];

    let coff_obj = build_coff_rsrc_object(groups);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let fallback = frames
        .iter()
        .find(|f| f.width == 32 && f.height == 32)
        .expect("tray fallback requires a 32x32 icon");
    fs::write(out_dir.join("tray.dib"), &fallback.data).expect("write fallback icon");
    let out_path: PathBuf = Path::new(&out_dir).join("jietu_res.o");
    fs::write(&out_path, &coff_obj)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", out_path.display()));

    println!("cargo:rustc-link-arg={}", out_path.display());
    println!("cargo:rustc-env=JIETU_RES_OBJ={}", out_path.display());
}
