//! Selenium's file upload (`POST /session/{id}/se/file`, a Grid extension every Selenium
//! client uses before typing a local path into a file input on a remote driver): the body is
//! a base64 zip holding one file; the server unpacks it and answers with the path to type.

use std::io::Read;
use std::path::{Path, PathBuf};

use base64::Engine as _;

use super::error::WdError;

/// Unpacked files larger than this are refused (zip bombs).
const MAX_FILE: u64 = 512 * 1024 * 1024;
/// Entries accepted in one zip; WebDriver clients send one file at a time.
const MAX_ENTRIES: usize = 1000;

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// One file in a zip: its name and contents.
#[derive(Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

/// Read the files of a zip (stored or deflated entries, no zip64), from its central directory.
pub fn read_zip(b: &[u8]) -> Result<Vec<ZipEntry>, String> {
    read_zip_up_to(b, MAX_FILE)
}

fn read_zip_up_to(b: &[u8], limit: u64) -> Result<Vec<ZipEntry>, String> {
    let bad = |what: &str| format!("not a zip Selenium would send: {what}");
    // the end-of-central-directory record is in the last 64 KiB + 22 bytes
    let start = b.len().saturating_sub(22 + 65535);
    let eocd = (start..b.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(b, i) == Some(0x0605_4b50))
        .ok_or_else(|| bad("no end of central directory"))?;
    let count = u16_at(b, eocd + 10).ok_or_else(|| bad("short record"))? as usize;
    let mut at = u32_at(b, eocd + 16).ok_or_else(|| bad("short record"))? as usize;
    if count > MAX_ENTRIES {
        return Err(format!("the zip has {count} entries (limit {MAX_ENTRIES})"));
    }
    let mut out = Vec::new();
    let mut left = limit;
    for _ in 0..count {
        if u32_at(b, at) != Some(0x0201_4b50) {
            return Err(bad("broken central directory"));
        }
        let method = u16_at(b, at + 10).ok_or_else(|| bad("short entry"))?;
        let comp = u32_at(b, at + 20).ok_or_else(|| bad("short entry"))? as usize;
        let size = u32_at(b, at + 24).ok_or_else(|| bad("short entry"))? as u64;
        let n = u16_at(b, at + 28).ok_or_else(|| bad("short entry"))? as usize;
        let e = u16_at(b, at + 30).ok_or_else(|| bad("short entry"))? as usize;
        let c = u16_at(b, at + 32).ok_or_else(|| bad("short entry"))? as usize;
        let local = u32_at(b, at + 42).ok_or_else(|| bad("short entry"))? as usize;
        let name = b
            .get(at + 46..at + 46 + n)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .ok_or_else(|| bad("short name"))?;
        at += 46 + n + e + c;
        if name.ends_with('/') {
            continue; // a folder
        }
        if size > limit {
            return Err(format!("`{name}` is larger than {limit} bytes"));
        }
        if u32_at(b, local) != Some(0x0403_4b50) {
            return Err(bad("broken local header"));
        }
        let ln = u16_at(b, local + 26).ok_or_else(|| bad("short local header"))? as usize;
        let le = u16_at(b, local + 28).ok_or_else(|| bad("short local header"))? as usize;
        let from = local + 30 + ln + le;
        let raw = b
            .get(from..from + comp)
            .ok_or_else(|| bad("truncated data"))?;
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                // the size it claims is the client's word
                let mut d = Vec::new();
                flate2::read::DeflateDecoder::new(raw)
                    .take(left + 1)
                    .read_to_end(&mut d)
                    .map_err(|e| format!("inflating `{name}`: {e}"))?;
                d
            }
            m => {
                return Err(format!(
                    "`{name}` uses zip compression method {m} (only 0 and 8)"
                ));
            }
        };
        // a small zip can unpack to any size, and entries can share the same bytes
        left = left
            .checked_sub(data.len() as u64)
            .ok_or_else(|| format!("the zip holds more than {limit} bytes once unpacked"))?;
        out.push(ZipEntry { name, data });
    }
    Ok(out)
}

/// The last component of a zip entry name, refused if it could leave the folder.
fn safe_name(name: &str) -> Option<&str> {
    let last = name.rsplit(['/', '\\']).next()?;
    (!last.is_empty() && last != "." && last != ".." && !last.contains(':')).then_some(last)
}

/// Unpack an upload body (`{"file": base64 zip}`) into `dir` and return the path of the file
/// (or of the folder, when the zip held several).
pub fn unpack(body: &serde_json::Value, dir: &Path) -> Result<PathBuf, WdError> {
    let b64 = body
        .get("file")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| WdError::invalid_argument("`file` is missing or not a string"))?;
    let clean: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let zip = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .map_err(|e| WdError::invalid_argument(format!("`file` is not base64: {e}")))?;
    let entries = read_zip(&zip).map_err(WdError::invalid_argument)?;
    if entries.is_empty() {
        return Err(WdError::invalid_argument("the zip holds no file"));
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| WdError::invalid_argument(format!("upload folder: {e}")))?;
    let mut last = None;
    for e in &entries {
        let name = safe_name(&e.name)
            .ok_or_else(|| WdError::invalid_argument(format!("bad file name `{}`", e.name)))?;
        let p = dir.join(name);
        std::fs::write(&p, &e.data)
            .map_err(|err| WdError::invalid_argument(format!("writing {}: {err}", p.display())))?;
        last = Some(p);
    }
    Ok(if entries.len() == 1 {
        last.unwrap_or_else(|| dir.to_path_buf())
    } else {
        dir.to_path_buf()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A zip as Python's zipfile writes it: local header, data, central directory, end record.
    fn zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data, deflate) in entries {
            let body = if *deflate {
                let mut e =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0; 8]); // time, date, crc (not checked)
            out.extend((body.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&body);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend([20, 0, 20, 0, 0, 0]);
            central.extend(method.to_le_bytes());
            central.extend([0; 8]);
            central.extend((body.len() as u32).to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0; 12]); // extra, comment, disk, attributes
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let cd_at = out.len() as u32;
        let n = entries.len() as u16;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0; 4]);
        out.extend(n.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_at.to_le_bytes());
        out.extend([0; 2]);
        out
    }

    #[test]
    fn a_zip_that_unpacks_to_too_much_is_refused() {
        let big = vec![0u8; 5000];
        // each fits, together they do not
        let two = zip(&[("a", &big, true), ("b", &big, true)]);
        assert_eq!(read_zip_up_to(&two, 10_000).unwrap().len(), 2);
        assert!(read_zip_up_to(&two, 9_999).is_err());
        // the size it claims is a lie
        let mut lie = zip(&[("a", &big, true)]);
        let claimed = 5000u32.to_le_bytes();
        let at = lie.windows(4).rposition(|w| w == claimed).unwrap();
        lie[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
        assert!(read_zip_up_to(&lie, 1000).is_err());
        let many: Vec<_> = (0..=MAX_ENTRIES).map(|_| ("x", &b""[..], false)).collect();
        assert!(read_zip(&zip(&many)).is_err());
    }

    #[test]
    fn reads_stored_and_deflated_entries() {
        let z = zip(&[
            ("a.txt", b"synthetic", false),
            ("dir/b.csv", b"x,y\n1,2\n", true),
        ]);
        let e = read_zip(&z).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(
            e[0],
            ZipEntry {
                name: "a.txt".into(),
                data: b"synthetic".to_vec()
            }
        );
        assert_eq!(e[1].name, "dir/b.csv");
        assert_eq!(e[1].data, b"x,y\n1,2\n");
        assert!(read_zip(b"not a zip at all, no records here").is_err());
    }

    #[test]
    fn unpacks_one_file_and_refuses_escapes() {
        let dir =
            std::env::temp_dir().join(format!("pneumatic-wd-upload-test-{}", std::process::id()));
        let z = zip(&[("sample.txt", b"synthetic", true)]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&z);
        // Python's base64.encodebytes adds newlines every 76 characters
        let wrapped: String = b64
            .as_bytes()
            .chunks(76)
            .map(|c| format!("{}\n", std::str::from_utf8(c).unwrap()))
            .collect();
        let p = unpack(&serde_json::json!({ "file": wrapped }), &dir).unwrap();
        assert_eq!(p, dir.join("sample.txt"));
        assert_eq!(std::fs::read(&p).unwrap(), b"synthetic");
        let z = zip(&[("..", b"x", false)]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&z);
        assert!(unpack(&serde_json::json!({ "file": b64 }), &dir).is_err());
        assert_eq!(safe_name("../../etc/passwd"), Some("passwd"));
        assert_eq!(safe_name("C:evil"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
