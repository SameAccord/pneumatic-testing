//! A small ZIP writer and reader for evidence packages: deflate (flate2) or stored entries,
//! UTF-8 names, no ZIP64 (each file and the archive under 4 GB), no encryption. The reader
//! reads what the writer writes and ordinary archives from other tools, and checks each
//! entry's CRC.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::DeflateEncoder;

struct Central {
    name: String,
    method: u16,
    crc: u32,
    csize: u32,
    usize_: u32,
    offset: u32,
}

/// Write `entries` (archive name, file on disk) to `out`.
pub fn write_zip(out: &Path, entries: &[(String, std::path::PathBuf)]) -> Result<()> {
    let tmp = out.with_extension("zip.partial");
    let mut f = std::io::BufWriter::new(
        std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?,
    );
    let (date, time) = dos_now();
    let mut central = Vec::new();
    let mut offset: u64 = 0;
    for (name, path) in entries {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        if data.len() as u64 >= u32::MAX as u64 {
            bail!(
                "{} is 4 GB or more: too large for this zip writer",
                path.display()
            );
        }
        let mut crc = flate2::Crc::new();
        crc.update(&data);
        let crc = crc.sum();
        let stored_ext = matches!(
            Path::new(name)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .as_deref(),
            Some("png" | "jpg" | "jpeg" | "webm" | "mp4" | "zip" | "gz" | "woff2")
        );
        let (method, body) = if stored_ext || data.is_empty() {
            (0u16, data.clone())
        } else {
            let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
            e.write_all(&data)?;
            let c = e.finish()?;
            if c.len() < data.len() {
                (8u16, c)
            } else {
                (0u16, data.clone())
            }
        };
        let off = u32::try_from(offset).context("archive is 4 GB or more")?;
        let nb = name.as_bytes();
        let mut h = Vec::with_capacity(30 + nb.len());
        h.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        h.extend_from_slice(&20u16.to_le_bytes()); // version needed
        h.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
        h.extend_from_slice(&method.to_le_bytes());
        h.extend_from_slice(&time.to_le_bytes());
        h.extend_from_slice(&date.to_le_bytes());
        h.extend_from_slice(&crc.to_le_bytes());
        h.extend_from_slice(&(body.len() as u32).to_le_bytes());
        h.extend_from_slice(&(data.len() as u32).to_le_bytes());
        h.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(nb);
        f.write_all(&h)?;
        f.write_all(&body)?;
        offset += h.len() as u64 + body.len() as u64;
        central.push(Central {
            name: name.clone(),
            method,
            crc,
            csize: body.len() as u32,
            usize_: data.len() as u32,
            offset: off,
        });
    }
    let cd_start = u32::try_from(offset).context("archive is 4 GB or more")?;
    let mut cd = Vec::new();
    for c in &central {
        let nb = c.name.as_bytes();
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0x0800u16.to_le_bytes());
        cd.extend_from_slice(&c.method.to_le_bytes());
        cd.extend_from_slice(&time.to_le_bytes());
        cd.extend_from_slice(&date.to_le_bytes());
        cd.extend_from_slice(&c.crc.to_le_bytes());
        cd.extend_from_slice(&c.csize.to_le_bytes());
        cd.extend_from_slice(&c.usize_.to_le_bytes());
        cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        cd.extend_from_slice(&c.offset.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    if central.len() > u16::MAX as usize {
        bail!("more than 65535 files: too many for this zip writer");
    }
    f.write_all(&cd)?;
    let mut end = Vec::new();
    end.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    end.extend_from_slice(&(central.len() as u16).to_le_bytes());
    end.extend_from_slice(&(central.len() as u16).to_le_bytes());
    end.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    end.extend_from_slice(&cd_start.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    f.write_all(&end)?;
    f.flush()?;
    drop(f);
    std::fs::rename(&tmp, out).with_context(|| format!("writing {}", out.display()))?;
    Ok(())
}

fn u16_at(b: &[u8], i: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        b.get(i..i + 2).context("truncated zip")?.try_into()?,
    ))
}
fn u32_at(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(i..i + 4).context("truncated zip")?.try_into()?,
    ))
}

/// Most a package may unpack to: a few MB of zip can claim, and hold, far more than fits in
/// memory.
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;

/// Every file in a zip archive, by name (folders left out). Fails on a bad CRC, an unknown
/// compression method or a damaged archive.
pub fn read_zip(path: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let min = b.len().saturating_sub(22 + 65_535);
    let eocd = (min..b.len().saturating_sub(21))
        .rev()
        .find(|&i| b[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .context("not a zip archive (no end record)")?;
    let count = u16_at(&b, eocd + 10)? as usize;
    let mut p = u32_at(&b, eocd + 16)? as usize;
    let mut out = BTreeMap::new();
    let mut total = 0u64;
    for _ in 0..count {
        if u32_at(&b, p)? != 0x0201_4b50 {
            bail!("damaged zip: bad central directory entry");
        }
        let method = u16_at(&b, p + 10)?;
        let crc = u32_at(&b, p + 16)?;
        let csize = u32_at(&b, p + 20)? as usize;
        let usize_ = u32_at(&b, p + 24)? as usize;
        let nlen = u16_at(&b, p + 28)? as usize;
        let xlen = u16_at(&b, p + 30)? as usize;
        let clen = u16_at(&b, p + 32)? as usize;
        let off = u32_at(&b, p + 42)? as usize;
        let name = String::from_utf8_lossy(b.get(p + 46..p + 46 + nlen).context("truncated zip")?)
            .into_owned();
        p += 46 + nlen + xlen + clen;
        if name.ends_with('/') {
            continue;
        }
        if u32_at(&b, off)? != 0x0403_4b50 {
            bail!("damaged zip: bad local header for {name}");
        }
        let start = off + 30 + u16_at(&b, off + 26)? as usize + u16_at(&b, off + 28)? as usize;
        let raw = b
            .get(start..start + csize)
            .with_context(|| format!("truncated zip at {name}"))?;
        total += usize_ as u64;
        if total > MAX_UNPACKED {
            bail!(
                "the zip unpacks to more than {} GB",
                MAX_UNPACKED / 1024 / 1024 / 1024
            );
        }
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                // no more than the size it claims, plus one byte to notice that it lied
                let mut v = Vec::new();
                flate2::read::DeflateDecoder::new(raw)
                    .take(usize_ as u64 + 1)
                    .read_to_end(&mut v)
                    .with_context(|| format!("inflating {name}"))?;
                v
            }
            m => bail!("{name}: compression method {m} is not supported"),
        };
        let mut c = flate2::Crc::new();
        c.update(&data);
        if c.sum() != crc || data.len() != usize_ {
            bail!("{name}: CRC or size does not match (damaged archive)");
        }
        // which copy another program unpacks is anybody's guess
        if out.contains_key(&name) {
            bail!("the zip holds {name} twice");
        }
        out.insert(name, data);
    }
    Ok(out)
}

fn dos_now() -> (u16, u16) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = super::civil(secs);
    let date = (((y - 1980).clamp(0, 127) as u16) << 9) | ((m as u16) << 5) | d as u16;
    let time = ((hh as u16) << 11) | ((mm as u16) << 5) | (ss as u16 / 2);
    (date, time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_back() {
        let d = std::env::temp_dir().join(format!("pneumatic-zip-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let a = d.join("a.txt");
        std::fs::write(&a, "hello hello hello hello hello hello".repeat(50)).unwrap();
        let b = d.join("b.png");
        std::fs::write(&b, [137u8, 80, 78, 71, 1, 2, 3]).unwrap();
        let e = d.join("empty");
        std::fs::write(&e, "").unwrap();
        let z = d.join("out.zip");
        write_zip(
            &z,
            &[
                ("pkg/a.txt".into(), a),
                ("pkg/shots/b.png".into(), b),
                ("pkg/ü.txt".into(), e),
            ],
        )
        .unwrap();
        let m = read_zip(&z).unwrap();
        assert_eq!(m.len(), 3);
        assert!(m["pkg/a.txt"].starts_with(b"hello hello"));
        assert_eq!(m["pkg/shots/b.png"], [137u8, 80, 78, 71, 1, 2, 3]);
        assert!(m["pkg/ü.txt"].is_empty());
        // two files of one name: another program could unpack the other one
        let twice = d.join("twice.zip");
        let a = d.join("a.txt");
        write_zip(&twice, &[("x".into(), a.clone()), ("x".into(), a)]).unwrap();
        assert!(read_zip(&twice).is_err());
        // a flipped byte in the stored entry is caught by the CRC
        let mut bytes = std::fs::read(&z).unwrap();
        let i = bytes
            .windows(4)
            .position(|w| w == [137, 80, 78, 71])
            .unwrap();
        bytes[i + 4] ^= 1;
        std::fs::write(&z, &bytes).unwrap();
        assert!(read_zip(&z).is_err());
        // an entry that unpacks to more than it says
        let big = d.join("big");
        std::fs::write(&big, vec![0u8; 1 << 20]).unwrap();
        let liar = d.join("liar.zip");
        write_zip(&liar, &[("big".into(), big)]).unwrap();
        let mut bytes = std::fs::read(&liar).unwrap();
        let entry = bytes
            .windows(4)
            .rposition(|w| w == [0x50, 0x4b, 0x01, 0x02])
            .unwrap();
        bytes[entry + 24..entry + 28].copy_from_slice(&10u32.to_le_bytes());
        std::fs::write(&liar, &bytes).unwrap();
        assert!(read_zip(&liar).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
