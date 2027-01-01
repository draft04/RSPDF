//! Embed the Windows icon resource without an external resource compiler.
//!
//! The GNU toolchain used by RSPDF ships `ld` but not `windres`. This script
//! converts assets/branding/rspdf.ico into a COFF object with one `.rsrc`
//! section (RT_ICON resources 1..N and RT_GROUP_ICON resource 1). The linker
//! then places it in the PE resource directory.

use std::env;
use std::fs;
use std::path::PathBuf;

const ICO: &str = "assets/branding/rspdf.ico";
const APP_MANIFEST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#;

fn u16_at(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn put_u16(out: &mut [u8], offset: usize, value: u16) {
    out[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

struct Entry {
    width: u8,
    height: u8,
    color_count: u8,
    planes: u16,
    bit_count: u16,
    bytes: Vec<u8>,
}

fn parse_ico(data: &[u8]) -> Result<Vec<Entry>, String> {
    if data.len() < 6 {
        return Err("ICO header is truncated".into());
    }
    if u16_at(data, 0) != 0 || u16_at(data, 2) != 1 {
        return Err("ICO header is invalid".into());
    }
    let count = u16_at(data, 4) as usize;
    if count == 0 || count > 64 || data.len() < 6 + count * 16 {
        return Err("ICO directory is invalid".into());
    }
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let at = 6 + index * 16;
        let size = u32_at(data, at + 8) as usize;
        let offset = u32_at(data, at + 12) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| "ICO entry offset overflows".to_string())?;
        if size == 0 || end > data.len() {
            return Err("ICO entry data is out of range".into());
        }
        entries.push(Entry {
            width: data[at],
            height: data[at + 1],
            color_count: data[at + 2],
            planes: u16_at(data, at + 4),
            bit_count: u16_at(data, at + 6),
            bytes: data[offset..end].to_vec(),
        });
    }
    Ok(entries)
}

/// Pad a byte buffer to a 4-byte boundary.
fn pad4(bytes: &mut Vec<u8>) {
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Build one version resource block: header, key, value and children.
fn version_block(key: &str, value: &[u8], value_len: u16, kind: u16, children: &[u8]) -> Vec<u8> {
    let mut block = vec![0u8; 6];
    block.extend_from_slice(&utf16z(key));
    pad4(&mut block);
    block.extend_from_slice(value);
    pad4(&mut block);
    block.extend_from_slice(children);
    pad4(&mut block);
    let length = block.len() as u16;
    put_u16(&mut block, 0, length);
    put_u16(&mut block, 2, value_len);
    put_u16(&mut block, 4, kind);
    block
}

fn version_string(key: &str, value: &str) -> Vec<u8> {
    let bytes = utf16z(value);
    version_block(
        key,
        &bytes,
        (value.encode_utf16().count() + 1) as u16,
        1,
        &[],
    )
}

/// Build the RT_VERSION VS_VERSIONINFO resource from the package version.
fn version_info(version: &str) -> Vec<u8> {
    let core = version.split(['-', '+']).next().expect("Cargo version");
    let mut parts = core.split('.').map(|part| {
        part.parse::<u16>()
            .expect("Cargo version component must fit Windows VERSIONINFO")
    });
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    let fixed_version = ((major as u32) << 16) | minor as u32;
    let fixed_build = ((patch as u32) << 16) | build as u32;

    let mut fixed = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BDu32,
        0x0001_0000,
        fixed_version,
        fixed_build,
        fixed_version,
        fixed_build,
        0x3F,
        0,
        0x0004_0004,
        1,
        0,
        0,
        0,
    ] {
        fixed.extend_from_slice(&word.to_le_bytes());
    }

    let file_version = format!("{major}.{minor}.{patch}.{build}");
    let strings = [
        ("CompanyName", "RSPDF contributors"),
        ("FileDescription", "RSPDF - PDF reader and editor"),
        ("FileVersion", file_version.as_str()),
        ("InternalName", "rspdf"),
        ("LegalCopyright", "Copyright (c) 2026 RSPDF contributors"),
        ("OriginalFilename", "rspdf.exe"),
        ("ProductName", "RSPDF"),
        (
            "Comments",
            "GPL v3 only with a Section 7 linking permission",
        ),
        ("ProductVersion", version),
    ];
    let mut table_children = Vec::new();
    for (key, value) in strings {
        table_children.extend_from_slice(&version_string(key, value));
    }
    let table = version_block("040904B0", &[], 0, 1, &table_children);
    let string_info = version_block("StringFileInfo", &[], 0, 1, &table);

    let mut translation = Vec::new();
    for word in [0x0409u16, 0x04B0u16] {
        translation.extend_from_slice(&word.to_le_bytes());
    }
    let var = version_block("Translation", &translation, 4, 0, &[]);
    let var_info = version_block("VarFileInfo", &[], 0, 1, &var);

    let mut children = string_info;
    children.extend_from_slice(&var_info);
    version_block("VS_VERSION_INFO", &fixed, 52, 0, &children)
}

/// Build the IMAGE_RESOURCE_DIRECTORY tree with icons, version and manifest.
///
/// Each type directory points to a language directory, which points to the
/// data entry, as required by the PE resource format.
fn resource_section(entries: &[Entry], version: &[u8]) -> (Vec<u8>, Vec<usize>) {
    let icon_count = entries.len();
    let root_at = 0usize;
    let root_size = 16 + 4 * 8;
    let icon_dir_at = root_at + root_size;
    let icon_dir_size = 16 + icon_count * 8;
    let group_dir_at = icon_dir_at + icon_dir_size;
    let group_dir_size = 16 + 8;
    let version_dir_at = group_dir_at + group_dir_size;
    let version_dir_size = 16 + 8;
    let manifest_dir_at = version_dir_at + version_dir_size;
    let icon_lang_at = manifest_dir_at + 24;
    let icon_lang_size = icon_count * 24;
    let group_lang_at = icon_lang_at + icon_lang_size;
    let group_lang_size = 24;
    let version_lang_at = group_lang_at + group_lang_size;
    let version_lang_size = 24;
    let manifest_lang_at = version_lang_at + version_lang_size;
    let icon_entries_at = manifest_lang_at + 24;
    let group_entry_at = icon_entries_at + icon_count * 16;
    let version_entry_at = group_entry_at + 16;

    let manifest_entry_at = version_entry_at + 16;
    let mut cursor = manifest_entry_at + 16;
    let mut icon_blob_at = Vec::with_capacity(icon_count);
    for entry in entries {
        cursor = (cursor + 7) & !7;
        icon_blob_at.push(cursor);
        cursor += entry.bytes.len();
    }
    cursor = (cursor + 7) & !7;
    let group_blob_at = cursor;
    cursor += 6 + icon_count * 14;
    cursor = (cursor + 7) & !7;
    let version_blob_at = cursor;
    cursor += version.len();
    cursor = (cursor + 7) & !7;
    let manifest_blob_at = cursor;
    cursor += APP_MANIFEST.len();

    let mut group = Vec::with_capacity(6 + icon_count * 14);
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(icon_count as u16).to_le_bytes());
    for (index, entry) in entries.iter().enumerate() {
        group.push(entry.width);
        group.push(entry.height);
        group.push(entry.color_count);
        group.push(0);
        group.extend_from_slice(&entry.planes.max(1).to_le_bytes());
        group.extend_from_slice(&entry.bit_count.max(32).to_le_bytes());
        group.extend_from_slice(&(entry.bytes.len() as u32).to_le_bytes());
        group.extend_from_slice(&((index + 1) as u16).to_le_bytes());
    }

    let mut section = vec![0u8; cursor];
    let mut relocs = Vec::new();

    // Root directory: RT_ICON (3), RT_GROUP_ICON (14), RT_VERSION (16), RT_MANIFEST (24).
    put_u16(&mut section, 14, 4);
    for (index, (id, offset)) in [
        (3u32, icon_dir_at),
        (14, group_dir_at),
        (16, version_dir_at),
        (24, manifest_dir_at),
    ]
    .into_iter()
    .enumerate()
    {
        let at = root_at + 16 + index * 8;
        put_u32(&mut section, at, id);
        put_u32(&mut section, at + 4, 0x8000_0000 | offset as u32);
    }

    // RT_ICON type directory: one named entry per icon image.
    put_u16(&mut section, icon_dir_at + 14, icon_count as u16);
    for index in 0..icon_count {
        let at = icon_dir_at + 16 + index * 8;
        put_u32(&mut section, at, (index + 1) as u32);
        put_u32(
            &mut section,
            at + 4,
            0x8000_0000 | (icon_lang_at + index * 24) as u32,
        );
        let lang = icon_lang_at + index * 24;
        put_u16(&mut section, lang + 14, 1);
        put_u32(&mut section, lang + 16, 0);
        put_u32(
            &mut section,
            lang + 20,
            (icon_entries_at + index * 16) as u32,
        );
        let leaf = icon_entries_at + index * 16;
        put_u32(&mut section, leaf, icon_blob_at[index] as u32);
        put_u32(&mut section, leaf + 4, entries[index].bytes.len() as u32);
        relocs.push(leaf);
    }

    // RT_GROUP_ICON type directory with one group resource (ID 1).
    put_u16(&mut section, group_dir_at + 14, 1);
    put_u32(&mut section, group_dir_at + 16, 1);
    put_u32(
        &mut section,
        group_dir_at + 20,
        0x8000_0000 | group_lang_at as u32,
    );
    put_u16(&mut section, group_lang_at + 14, 1);
    put_u32(&mut section, group_lang_at + 16, 0);
    put_u32(&mut section, group_lang_at + 20, group_entry_at as u32);
    put_u32(&mut section, group_entry_at, group_blob_at as u32);
    put_u32(&mut section, group_entry_at + 4, group.len() as u32);
    relocs.push(group_entry_at);

    // RT_VERSION type directory with one version resource (ID 1, en-US).
    put_u16(&mut section, version_dir_at + 14, 1);
    put_u32(&mut section, version_dir_at + 16, 1);
    put_u32(
        &mut section,
        version_dir_at + 20,
        0x8000_0000 | version_lang_at as u32,
    );
    put_u16(&mut section, version_lang_at + 14, 1);
    put_u32(&mut section, version_lang_at + 16, 0x0409);
    put_u32(&mut section, version_lang_at + 20, version_entry_at as u32);
    put_u32(&mut section, version_entry_at, version_blob_at as u32);
    put_u32(&mut section, version_entry_at + 4, version.len() as u32);
    put_u32(&mut section, version_entry_at + 8, 1200);
    relocs.push(version_entry_at);

    // RT_MANIFEST ID 1 is the process manifest used by the loader.
    put_u16(&mut section, manifest_dir_at + 14, 1);
    put_u32(&mut section, manifest_dir_at + 16, 1);
    put_u32(
        &mut section,
        manifest_dir_at + 20,
        0x8000_0000 | manifest_lang_at as u32,
    );
    put_u16(&mut section, manifest_lang_at + 14, 1);
    put_u32(
        &mut section,
        manifest_lang_at + 20,
        manifest_entry_at as u32,
    );
    put_u32(&mut section, manifest_entry_at, manifest_blob_at as u32);
    put_u32(
        &mut section,
        manifest_entry_at + 4,
        APP_MANIFEST.len() as u32,
    );
    relocs.push(manifest_entry_at);

    for (index, entry) in entries.iter().enumerate() {
        let at = icon_blob_at[index];
        section[at..at + entry.bytes.len()].copy_from_slice(&entry.bytes);
    }
    section[group_blob_at..group_blob_at + group.len()].copy_from_slice(&group);
    section[version_blob_at..version_blob_at + version.len()].copy_from_slice(version);
    section[manifest_blob_at..].copy_from_slice(APP_MANIFEST);
    (section, relocs)
}

fn object(section: &[u8], relocs: &[usize]) -> Vec<u8> {
    let header_size = 20 + 40;
    let raw_at = header_size;
    let reloc_at = raw_at + section.len();
    let symbols_at = reloc_at + relocs.len() * 10;
    let string_at = symbols_at + 18;
    let mut out = vec![0u8; string_at + 4];

    // IMAGE_FILE_HEADER
    put_u16(&mut out, 0, 0x8664);
    put_u16(&mut out, 2, 1);
    put_u32(&mut out, 4, 0);
    put_u32(&mut out, 8, symbols_at as u32);
    put_u32(&mut out, 12, 1);
    put_u16(&mut out, 16, 0);
    put_u16(&mut out, 18, 0);

    // Section header: .rsrc
    out[20..28].copy_from_slice(b".rsrc\0\0\0");
    put_u32(&mut out, 28, section.len() as u32);
    put_u32(&mut out, 32, 0);
    put_u32(&mut out, 36, section.len() as u32);
    put_u32(&mut out, 40, raw_at as u32);
    put_u32(&mut out, 44, reloc_at as u32);
    put_u32(&mut out, 48, 0);
    put_u16(&mut out, 52, relocs.len() as u16);
    put_u16(&mut out, 54, 0);
    put_u32(&mut out, 56, 0x4000_0040);

    out[raw_at..raw_at + section.len()].copy_from_slice(section);
    for (index, offset) in relocs.iter().enumerate() {
        let at = reloc_at + index * 10;
        put_u32(&mut out, at, *offset as u32);
        put_u32(&mut out, at + 4, 0);
        put_u16(&mut out, at + 8, 3); // IMAGE_REL_AMD64_ADDR32NB
    }

    // Static section symbol for .rsrc, index 0.
    out[symbols_at..symbols_at + 8].copy_from_slice(b".rsrc\0\0\0");
    put_u32(&mut out, symbols_at + 8, 0);
    put_u16(&mut out, symbols_at + 12, 1);
    put_u16(&mut out, symbols_at + 14, 0);
    out[symbols_at + 16] = 3;
    out[symbols_at + 17] = 0;
    put_u32(&mut out, string_at, 4);
    out
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(rspdf_updater_qa)");
    if std::path::Path::new("tests/updater/unit.rs").is_file() {
        println!("cargo:rerun-if-changed=tests/updater/unit.rs");
        println!("cargo:rustc-cfg=rspdf_updater_qa");
    }

    // The COFF resource object only applies to Windows targets.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed={ICO}");
    let data = fs::read(ICO).unwrap_or_else(|error| panic!("cannot read {ICO}: {error}"));
    let entries = parse_ico(&data).unwrap_or_else(|error| panic!("invalid {ICO}: {error}"));
    let version = version_info(&env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION"));
    let (section, relocs) = resource_section(&entries, &version);
    let bytes = object(&section, &relocs);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let target = out_dir.join("rspdf_icon_res.o");
    fs::write(&target, bytes).expect("write resource object");
    println!("cargo:rustc-link-arg-bin=rspdf={}", target.display());
}
