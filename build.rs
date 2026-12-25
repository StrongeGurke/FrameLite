//! Puts the icon, version info and manifest into the program.
//!
//! Usually `windres` or `rc` does this, but the GNU toolchain from rustup has neither. The object
//! file is simple enough to write by hand: one `.rsrc` section with a three-level directory.

use std::path::Path;
use std::{env, fs};

const ICON: u16 = 3;
const GROUP_ICON: u16 = 14;
const VERSION: u16 = 16;
const MANIFEST: u16 = 24;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let (icons, group) = split_icon(&fs::read("assets/icon.ico").unwrap());
    let mut resources: Vec<(u16, u16, Vec<u8>)> = icons
        .into_iter()
        .zip(1..)
        .map(|(image, id)| (ICON, id, image))
        .collect();
    resources.push((GROUP_ICON, 1, group));
    resources.push((VERSION, 1, version_info()));
    resources.push((MANIFEST, 1, MANIFEST_XML.as_bytes().to_vec()));

    let file = Path::new(&env::var("OUT_DIR").unwrap()).join("resources.o");
    fs::write(&file, object_file(&resources)).unwrap();
    println!("cargo:rustc-link-arg-bins={}", file.display());
}

/// The compatibility entry keeps Windows from suspecting a failed installation; the dependency
/// gives buttons and lists their current look.
const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="frame-lite" version="1.0.0.0" processorArchitecture="amd64"/>
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="amd64" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application></compatibility>
</assembly>
"#;

fn put16(out: &mut Vec<u8>, value: usize) {
    out.extend(u16::try_from(value).unwrap().to_le_bytes());
}

fn put32(out: &mut Vec<u8>, value: usize) {
    out.extend(u32::try_from(value).unwrap().to_le_bytes());
}

fn align(out: &mut Vec<u8>, to: usize) {
    out.resize(out.len().next_multiple_of(to), 0);
}

/// An .ico file is a table followed by images. As a resource the table refers to IDs, not offsets.
fn split_icon(ico: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
    let count = usize::from(ico[4]);
    let mut group = ico[..6].to_vec();
    let mut images = Vec::new();
    for (i, entry) in ico[6..].chunks(16).take(count).enumerate() {
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        let (size, offset) = (number(8), number(12));
        images.push(ico[offset..offset + size].to_vec());
        group.extend(&entry[..12]);
        put16(&mut group, i + 1);
    }
    (images, group)
}

/// One block of the version resource: length, value, key and the blocks inside it.
fn block(key: &str, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0; 2];
    put16(&mut out, if text { value.len() / 2 } else { value.len() });
    put16(&mut out, usize::from(text));
    out.extend(utf16(key));
    align(&mut out, 4);
    out.extend(value);
    for child in children {
        align(&mut out, 4);
        out.extend(child);
    }
    let len = u16::try_from(out.len()).unwrap().to_le_bytes();
    out[..2].copy_from_slice(&len);
    out
}

fn utf16(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

/// Task Manager, the startup list and the file properties show these texts.
fn version_info() -> Vec<u8> {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let part = |name: &str| -> usize { env::var(name).unwrap().parse().unwrap() };
    let high = part("CARGO_PKG_VERSION_MAJOR") << 16 | part("CARGO_PKG_VERSION_MINOR");
    let low = part("CARGO_PKG_VERSION_PATCH") << 16;
    let mut fixed = Vec::new();
    // Signature, structure version, file and product version, flags, Windows NT, application.
    for value in [
        0xfeef_04bd,
        0x1_0000,
        high,
        low,
        high,
        low,
        0x3f,
        0,
        0x4_0004,
        1,
        0,
        0,
        0,
    ] {
        put32(&mut fixed, value);
    }
    let strings = [
        ("CompanyName", "StrongeGurke"),
        ("FileDescription", "frame-lite"),
        ("FileVersion", &version),
        ("InternalName", "frame-lite"),
        ("LegalCopyright", "GPL-3.0-only"),
        ("OriginalFilename", "frame-lite.exe"),
        ("ProductName", "frame-lite"),
        ("ProductVersion", &version),
    ]
    .map(|(key, value)| block(key, true, &utf16(value), &[]));
    // 0409 = English (US), 04b0 = Unicode.
    let table = block("040904b0", true, &[], &strings);
    let language = block("Translation", false, &[0x09, 0x04, 0xb0, 0x04], &[]);
    block(
        "VS_VERSION_INFO",
        false,
        &fixed,
        &[
            block("StringFileInfo", true, &[], &[table]),
            block("VarFileInfo", true, &[], &[language]),
        ],
    )
}

/// `resources` must be sorted by type and ID.
fn object_file(resources: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    const SUBDIRECTORY: usize = 1 << 31;
    let mut types: Vec<u16> = resources.iter().map(|r| r.0).collect();
    types.dedup();
    let table = |out: &mut Vec<u8>, entries: usize| {
        out.extend([0; 12]);
        put16(out, 0);
        put16(out, entries);
    };
    let languages = 16 + 8 * types.len() + 16 * types.len() + 8 * resources.len();
    let entries = languages + 24 * resources.len();

    let mut section = Vec::new();
    table(&mut section, types.len());
    let mut at = 16 + 8 * types.len();
    for &kind in &types {
        put32(&mut section, kind.into());
        put32(&mut section, SUBDIRECTORY | at);
        at += 16 + 8 * resources.iter().filter(|r| r.0 == kind).count();
    }
    let mut index = 0;
    for &kind in &types {
        let ids: Vec<u16> = resources
            .iter()
            .filter(|r| r.0 == kind)
            .map(|r| r.1)
            .collect();
        table(&mut section, ids.len());
        for id in ids {
            put32(&mut section, id.into());
            put32(&mut section, SUBDIRECTORY | (languages + 24 * index));
            index += 1;
        }
    }
    for i in 0..resources.len() {
        table(&mut section, 1);
        put32(&mut section, 0x409);
        put32(&mut section, entries + 16 * i);
    }
    let mut data = entries + 16 * resources.len();
    for (_, _, bytes) in resources {
        put32(&mut section, data);
        put32(&mut section, bytes.len());
        put32(&mut section, 0);
        put32(&mut section, 0);
        data += bytes.len().next_multiple_of(8);
    }
    for (_, _, bytes) in resources {
        section.extend(bytes);
        align(&mut section, 8);
    }

    const HEADERS: usize = 20 + 40;
    let relocations = HEADERS + section.len();
    let symbols = relocations + 10 * resources.len();
    let mut out = Vec::new();
    // File header: x64, one section, one symbol.
    put16(&mut out, 0x8664);
    put16(&mut out, 1);
    put32(&mut out, 0);
    put32(&mut out, symbols);
    put32(&mut out, 1);
    put32(&mut out, 0);
    // Section header: readable data, aligned to 8 bytes.
    out.extend(b".rsrc\0\0\0");
    put32(&mut out, 0);
    put32(&mut out, 0);
    put32(&mut out, section.len());
    put32(&mut out, HEADERS);
    put32(&mut out, relocations);
    put32(&mut out, 0);
    put16(&mut out, resources.len());
    put16(&mut out, 0);
    put32(&mut out, 0x4040_0040);
    out.extend(&section);
    // The linker turns each data offset into an address relative to the program start.
    for i in 0..resources.len() {
        put32(&mut out, entries + 16 * i);
        put32(&mut out, 0);
        put16(&mut out, 3);
    }
    // The symbol for the section itself, then an empty string table.
    out.extend(b".rsrc\0\0\0");
    put32(&mut out, 0);
    put16(&mut out, 1);
    put16(&mut out, 0);
    out.extend([3, 0]);
    put32(&mut out, 4);
    out
}
