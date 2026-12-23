//! The zip container of a .docx or .xlsx: every part in memory, in its original order, so a
//! changed file is written back with the parts it did not touch unchanged.

use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result, bail};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Largest total of unpacked parts read (a guard against zip bombs).
pub const MAX_UNPACKED: u64 = 512 * 1024 * 1024;
/// Most parts in one file.
const MAX_PARTS: usize = 20_000;

#[derive(Debug, Clone)]
pub struct Package {
    parts: Vec<(String, Vec<u8>)>,
}

impl Package {
    pub fn read(bytes: &[u8]) -> Result<Package> {
        if bytes.len() < 4 || &bytes[..2] != b"PK" {
            if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
                bail!(
                    "this is an old Office file (.doc or .xls, before 2007) or a password-protected \
                     one: save it as .docx or .xlsx first"
                );
            }
            bail!("not a .docx or .xlsx file (it is not a zip package)");
        }
        let mut z = ZipArchive::new(Cursor::new(bytes)).context("reading the zip package")?;
        if z.len() > MAX_PARTS {
            bail!("{} parts in one file is more than this reads", z.len());
        }
        let mut parts = Vec::with_capacity(z.len());
        let mut total = 0u64;
        for i in 0..z.len() {
            let mut f = z.by_index(i)?;
            if f.is_dir() {
                continue;
            }
            if f.encrypted() {
                bail!("the file is password-protected");
            }
            let name = f.name()?.to_string();
            let mut buf = Vec::new();
            let left = MAX_UNPACKED.saturating_sub(total);
            (&mut f)
                .take(left + 1)
                .read_to_end(&mut buf)
                .with_context(|| format!("unpacking {name}"))?;
            total += buf.len() as u64;
            if total > MAX_UNPACKED {
                bail!(
                    "the file unpacks to more than {} MB",
                    MAX_UNPACKED / 1024 / 1024
                );
            }
            parts.push((name, buf));
        }
        Ok(Package { parts })
    }

    #[cfg(test)]
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().map(|(n, _)| n.as_str())
    }

    /// A part by name (`word/document.xml`); a leading `/` is allowed.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        let name = name.trim_start_matches('/');
        self.parts
            .iter()
            .find(|(n, _)| n == name || n.eq_ignore_ascii_case(name))
            .map(|(_, b)| b.as_slice())
    }

    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Replace a part, or add it at the end.
    pub fn set(&mut self, name: &str, bytes: Vec<u8>) {
        let name = name.trim_start_matches('/');
        match self.parts.iter_mut().find(|(n, _)| n == name) {
            Some(p) => p.1 = bytes,
            None => self.parts.push((name.to_string(), bytes)),
        }
    }

    pub fn new_empty() -> Package {
        Package { parts: Vec::new() }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            // a fixed time, so the same content gives the same bytes
            .last_modified_time(zip::DateTime::default());
        for (name, bytes) in &self.parts {
            w.start_file(name.as_str(), opts)?;
            w.write_all(bytes)?;
        }
        Ok(w.finish()?.into_inner())
    }

    /// Where a relationship points, from a part's `_rels` file: `rId3` of `xl/workbook.xml` is
    /// `xl/worksheets/sheet1.xml`.
    #[cfg(test)]
    pub fn rel_target(&self, part: &str, id: &str) -> Option<String> {
        self.rels(part)
            .into_iter()
            .find(|(i, _, _)| i == id)
            .map(|(_, _, t)| t)
    }

    /// Every relationship of a part: (id, type, target part path).
    pub fn rels(&self, part: &str) -> Vec<(String, String, String)> {
        let part = part.trim_start_matches('/');
        let (dir, file) = match part.rfind('/') {
            Some(i) => (&part[..i], &part[i + 1..]),
            None => ("", part),
        };
        let rels = if dir.is_empty() {
            format!("_rels/{file}.rels")
        } else {
            format!("{dir}/_rels/{file}.rels")
        };
        let Some(b) = self.get(&rels) else {
            return Vec::new();
        };
        let Ok(d) = super::xml::parse(b) else {
            return Vec::new();
        };
        d.root
            .elements()
            .filter(|e| e.is("Relationship"))
            .filter(|e| e.attr("TargetMode") != Some("External"))
            .filter_map(|e| {
                let id = e.attr("Id")?.to_string();
                let ty = e.attr("Type").unwrap_or_default().to_string();
                let t = e.attr("Target")?;
                Some((id, ty, join(dir, t)))
            })
            .collect()
    }
}

/// A relationship target relative to the part's folder, as a package path.
fn join(dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in target.trim_start_matches('/').split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rels() {
        let mut p = Package::new_empty();
        p.set("[Content_Types].xml", b"<Types/>".to_vec());
        p.set(
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Type="t/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId9" Type="x" Target="/xl/sharedStrings.xml"/><Relationship Id="rId5" TargetMode="External" Target="http://example.test"/></Relationships>"#.to_vec(),
        );
        p.set("xl/workbook.xml", b"<workbook/>".to_vec());
        let back = Package::read(&p.to_bytes().unwrap()).unwrap();
        assert_eq!(
            back.names().collect::<Vec<_>>(),
            vec![
                "[Content_Types].xml",
                "xl/_rels/workbook.xml.rels",
                "xl/workbook.xml"
            ]
        );
        assert_eq!(
            back.rel_target("xl/workbook.xml", "rId1").as_deref(),
            Some("xl/worksheets/sheet1.xml")
        );
        assert_eq!(
            back.rel_target("/xl/workbook.xml", "rId9").as_deref(),
            Some("xl/sharedStrings.xml")
        );
        assert_eq!(back.rel_target("xl/workbook.xml", "rId5"), None);
        assert_eq!(
            join("word", "../customXml/item1.xml"),
            "customXml/item1.xml"
        );
        // the same content gives the same bytes
        assert_eq!(p.to_bytes().unwrap(), p.to_bytes().unwrap());
    }

    #[test]
    fn refuses_what_is_not_a_package() {
        let e = Package::read(b"%PDF-1.7").unwrap_err().to_string();
        assert!(e.contains("not a .docx or .xlsx"), "{e}");
        let e = Package::read(&[0xD0, 0xCF, 0x11, 0xE0, 0, 0])
            .unwrap_err()
            .to_string();
        assert!(e.contains("old Office file"), "{e}");
    }
}
