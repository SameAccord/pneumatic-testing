//! Gives `pneumatic-monitor.exe` a Windows version resource: original file name, product name and
//! version. WDAC "FilePublisher" and AppLocker publisher rules match on those fields, so without
//! them a hospital can allow the exe only by hash, again at every release (docs/allow-listing.md).
//!
//! The resource file is written here byte by byte (one VERSIONINFO, a fixed and documented
//! layout), so it needs neither a build dependency nor the Windows SDK's rc.exe. MSVC's
//! linker takes a .res file as an input; other targets get no resource.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    let var = |n: &str| std::env::var(n).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let part = |n: &str| var(n).parse::<u16>().unwrap_or(0);
    let version = [
        part("CARGO_PKG_VERSION_MAJOR"),
        part("CARGO_PKG_VERSION_MINOR"),
        part("CARGO_PKG_VERSION_PATCH"),
        0,
    ];
    let text = var("CARGO_PKG_VERSION");
    let info = version_info(
        version,
        &[
            ("CompanyName", "pneumatic contributors"),
            (
                "FileDescription",
                "pneumatic-monitor: synthetic checks for servers",
            ),
            ("FileVersion", &text),
            ("InternalName", "pneumatic-monitor"),
            ("LegalCopyright", "MIT OR Apache-2.0"),
            ("OriginalFilename", "pneumatic-monitor.exe"),
            ("ProductName", "pneumatic-monitor"),
            ("ProductVersion", &text),
        ],
    );
    let out = Path::new(&var("OUT_DIR")).join("pneumatic-monitor.res");
    std::fs::write(&out, res_file(&info)).expect("writing the version resource");
    println!(
        "cargo:rustc-link-arg-bin=pneumatic-monitor={}",
        out.display()
    );
}

fn u16s(out: &mut Vec<u8>, v: &[u16]) {
    for x in v {
        out.extend(x.to_le_bytes());
    }
}

fn u32s(out: &mut Vec<u8>, v: &[u32]) {
    for x in v {
        out.extend(x.to_le_bytes());
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn pad(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// One block of a VERSIONINFO tree: length, value length, type (1 text, 0 binary), key,
/// value, children. Every part starts on a 4-byte boundary.
fn block(key: &str, value_len: u16, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::new();
    u16s(&mut b, &[0, value_len, u16::from(text)]);
    u16s(&mut b, &wide(key));
    pad(&mut b);
    b.extend(value);
    for c in children {
        pad(&mut b);
        b.extend(c);
    }
    let len = b.len() as u16;
    b[..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn version_info(v: [u16; 4], strings: &[(&str, &str)]) -> Vec<u8> {
    let high = u32::from(v[0]) << 16 | u32::from(v[1]);
    let low = u32::from(v[2]) << 16 | u32::from(v[3]);
    let mut fixed = Vec::new();
    // VS_FIXEDFILEINFO: signature, structure version, file and product version, flags mask,
    // flags, OS (NT, Win32), type (application), subtype, date
    u32s(
        &mut fixed,
        &[
            0xFEEF_04BD,
            0x0001_0000,
            high,
            low,
            high,
            low,
            0x3F,
            0,
            0x0004_0004,
            1,
            0,
            0,
            0,
        ],
    );
    let entries: Vec<Vec<u8>> = strings
        .iter()
        .map(|(k, s)| {
            let w = wide(s);
            let mut bytes = Vec::new();
            u16s(&mut bytes, &w);
            block(k, w.len() as u16, true, &bytes, &[])
        })
        .collect();
    // US English, Unicode (0x0409, 1200)
    let table = block("040904B0", 0, true, &[], &entries);
    let mut translation = Vec::new();
    u16s(&mut translation, &[0x0409, 0x04B0]);
    let var = block("Translation", 4, false, &translation, &[]);
    block(
        "VS_VERSION_INFO",
        fixed.len() as u16,
        false,
        &fixed,
        &[
            block("StringFileInfo", 0, true, &[], &[table]),
            block("VarFileInfo", 0, true, &[], &[var]),
        ],
    )
}

/// A .res file: the empty entry that marks the 32-bit format, then the version resource.
fn res_file(data: &[u8]) -> Vec<u8> {
    let mut f = Vec::new();
    entry(&mut f, 0, 0, 0, 0, &[]);
    // type 16 (RT_VERSION), name 1, MOVEABLE | PURE, US English
    entry(&mut f, 16, 1, 0x0030, 0x0409, data);
    f
}

fn entry(f: &mut Vec<u8>, kind: u16, name: u16, flags: u16, lang: u16, data: &[u8]) {
    // data size, header size, type and name as ordinals, data version, flags, language,
    // version, characteristics
    u32s(f, &[data.len() as u32, 32]);
    u16s(f, &[0xFFFF, kind, 0xFFFF, name]);
    u32s(f, &[0]);
    u16s(f, &[flags, lang]);
    u32s(f, &[0, 0]);
    f.extend(data);
    pad(f);
}
