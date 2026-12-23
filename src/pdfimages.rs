//! The pictures on a PDF's pages, for reading scanned pages with OCR ([`crate::ocr`]).
//!
//! A scanner's PDF holds one picture per page. Those kept as JPEG (`DCTDecode`) and as fax
//! images (`CCITTFaxDecode`, wrapped here in a TIFF header) go to the OCR engine as they are;
//! plain 8-bit grey or colour pictures (`FlateDecode` or none) become raw pixels. JBIG2 and
//! JPEG 2000 pictures cannot be read here: the page is reported as not read.

use anyhow::{Context, Result};
use lopdf::{Dictionary, Document, Object};

/// Most one picture may unpack to (an A3 page in colour at 600 dpi is about 210 MB).
const MAX_PICTURE: usize = 512 * 1024 * 1024;

/// One page's largest picture, in a form the OCR engine takes.
#[derive(Debug, Clone, PartialEq)]
pub enum PagePicture {
    /// JPEG or TIFF bytes, decoded by the engine
    Encoded(Vec<u8>),
    /// width x height pixels of blue, green, red, alpha
    Bgra {
        width: u32,
        height: u32,
        px: Vec<u8>,
    },
    /// a picture in a format that cannot be read here (its filter name)
    Unsupported(String),
    /// no picture on the page
    None,
}

fn name_of(o: &Object) -> String {
    o.as_name()
        .map(|n| String::from_utf8_lossy(n).to_string())
        .unwrap_or_default()
}

fn int(d: &Dictionary, k: &[u8], default: i64) -> i64 {
    d.get(k)
        .ok()
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(default)
}

/// A TIFF holding one CCITT fax-coded strip, so a TIFF decoder can read it.
pub fn ccitt_tiff(data: &[u8], width: u32, height: u32, k: i64, black_is_1: bool) -> Vec<u8> {
    let compression: u16 = if k < 0 { 4 } else { 3 };
    // (tag, type SHORT=3 / LONG=4, value)
    let mut tags: Vec<(u16, u16, u32)> = vec![
        (256, 4, width),
        (257, 4, height),
        (258, 3, 1),
        (259, 3, compression as u32),
        (262, 3, if black_is_1 { 1 } else { 0 }),
        (273, 4, 0), // strip offset, set below
        (277, 3, 1),
        (278, 4, height),
        (279, 4, data.len() as u32),
    ];
    if compression == 3 {
        tags.push((292, 4, if k > 0 { 1 } else { 0 }));
    }
    tags.sort_by_key(|t| t.0);
    let ifd_len = 2 + tags.len() * 12 + 4;
    let data_at = (8 + ifd_len) as u32;
    let mut out = Vec::with_capacity(data_at as usize + data.len());
    out.extend_from_slice(b"II*\0");
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
    for (tag, ty, v) in tags {
        let v = if tag == 273 { data_at } else { v };
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        if ty == 3 {
            out.extend_from_slice(&(v as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
        } else {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// 8-bit grey (1 channel) or RGB (3) pixels as BGRA.
fn to_bgra(raw: &[u8], width: u32, height: u32, channels: usize) -> Option<Vec<u8>> {
    let n = width as usize * height as usize;
    if raw.len() < n * channels {
        return None;
    }
    let mut px = Vec::with_capacity(n * 4);
    for i in 0..n {
        match channels {
            1 => {
                let g = raw[i];
                px.extend_from_slice(&[g, g, g, 255]);
            }
            _ => {
                let p = &raw[i * 3..i * 3 + 3];
                px.extend_from_slice(&[p[2], p[1], p[0], 255]);
            }
        }
    }
    Some(px)
}

fn picture(doc: &Document, d: &Dictionary, content: &[u8], stream: &lopdf::Stream) -> PagePicture {
    let width = int(d, b"Width", 0).max(0) as u32;
    let height = int(d, b"Height", 0).max(0) as u32;
    let filters: Vec<String> = match d.get(b"Filter") {
        Ok(Object::Array(a)) => a.iter().map(name_of).collect(),
        Ok(o) => vec![name_of(o)],
        Err(_) => Vec::new(),
    };
    let last = filters.last().cloned().unwrap_or_default();
    let parms = d
        .get(b"DecodeParms")
        .ok()
        .and_then(|p| match p {
            Object::Array(a) => a.last().cloned(),
            o => Some(o.clone()),
        })
        .and_then(|p| doc.dereference(&p).ok().map(|(_, o)| o.clone()))
        .and_then(|p| p.as_dict().ok().cloned())
        .unwrap_or_default();
    match last.as_str() {
        "DCTDecode" if filters.len() == 1 => PagePicture::Encoded(content.to_vec()),
        "CCITTFaxDecode" if filters.len() == 1 => {
            let k = int(&parms, b"K", 0);
            let cols = int(&parms, b"Columns", 1728).max(1) as u32;
            let rows = int(&parms, b"Rows", height as i64).max(1) as u32;
            let black1 = parms
                .get(b"BlackIs1")
                .ok()
                .and_then(|b| b.as_bool().ok())
                .unwrap_or(false);
            PagePicture::Encoded(ccitt_tiff(content, cols, rows, k, black1))
        }
        "FlateDecode" | "" => {
            let bpc = int(d, b"BitsPerComponent", 8);
            let cs = d
                .get(b"ColorSpace")
                .ok()
                .and_then(|c| doc.dereference(c).ok().map(|(_, o)| o.clone()))
                .map(|c| name_of(&c))
                .unwrap_or_default();
            let channels = match cs.as_str() {
                "DeviceGray" | "CalGray" => 1,
                "DeviceRGB" | "CalRGB" => 3,
                _ => 0,
            };
            if bpc != 8 || channels == 0 || width == 0 || height == 0 {
                return PagePicture::Unsupported(format!(
                    "{} {bpc}-bit {cs}",
                    if last.is_empty() {
                        "uncompressed"
                    } else {
                        "Flate"
                    }
                ));
            }
            let raw = if last.is_empty() {
                content.to_vec()
            } else {
                match stream.decompressed_content_with_limit(MAX_PICTURE) {
                    Ok(r) => r,
                    Err(_) => return PagePicture::Unsupported("damaged Flate data".into()),
                }
            };
            match to_bgra(&raw, width, height, channels) {
                Some(px) => PagePicture::Bgra { width, height, px },
                None => PagePicture::Unsupported("short pixel data".into()),
            }
        }
        other => PagePicture::Unsupported(other.to_string()),
    }
}

/// The largest picture on each of these pages (numbered from 1).
pub fn page_pictures(bytes: &[u8], pages: &[u32]) -> Result<Vec<(u32, PagePicture)>> {
    let mut doc = Document::load_mem(bytes).context("reading the PDF")?;
    if doc.is_encrypted() {
        let _ = doc.decrypt("");
    }
    let all = doc.get_pages();
    let mut out = Vec::new();
    for &n in pages {
        let Some(&id) = all.get(&n) else { continue };
        let mut best: Option<(u64, PagePicture)> = None;
        let (res, ids) = doc.get_page_resources(id).unwrap_or((None, Vec::new()));
        let mut dicts: Vec<Dictionary> = res.cloned().into_iter().collect();
        for rid in ids {
            if let Ok(d) = doc.get_dictionary(rid) {
                dicts.push(d.clone());
            }
        }
        for r in dicts {
            let Ok(x) = r.get(b"XObject") else { continue };
            let Ok((_, x)) = doc.dereference(x) else {
                continue;
            };
            let Ok(x) = x.as_dict() else { continue };
            for (_, o) in x.iter() {
                let Ok(rid) = o.as_reference() else { continue };
                let Ok(Object::Stream(s)) = doc.get_object(rid) else {
                    continue;
                };
                if s.dict.get(b"Subtype").map(name_of).unwrap_or_default() != "Image" {
                    continue;
                }
                let area = int(&s.dict, b"Width", 0).max(0) as u64
                    * int(&s.dict, b"Height", 0).max(0) as u64;
                if best.as_ref().is_none_or(|(a, _)| area > *a) {
                    best = Some((area, picture(&doc, &s.dict, &s.content, s)));
                }
            }
        }
        out.push((n, best.map(|b| b.1).unwrap_or(PagePicture::None)));
    }
    Ok(out)
}

/// Text read from scanned pages: (page, text) for each page read, and a line for each page
/// that could not be read.
pub type OcrPages = (Vec<(u32, String)>, Vec<String>);

/// Read scanned pages with the OCR engine (Windows only).
pub fn ocr_pages(bytes: &[u8], pages: &[u32]) -> Result<OcrPages> {
    crate::ocr::check_available(None)?;
    let mut texts = Vec::new();
    let mut problems = Vec::new();
    for (n, pic) in page_pictures(bytes, pages)? {
        let r = match pic {
            PagePicture::Encoded(b) => crate::ocr::recognize_image(&b, None),
            PagePicture::Bgra { width, height, px } => {
                crate::ocr::recognize_bgra(&px, width, height, None)
            }
            PagePicture::Unsupported(f) => {
                problems.push(format!(
                    "page {n}: its picture is {f}, which cannot be read here"
                ));
                continue;
            }
            PagePicture::None => {
                problems.push(format!("page {n}: no text and no picture"));
                continue;
            }
        };
        match r {
            Ok(r) => texts.push((n, r.text())),
            Err(e) => problems.push(format!("page {n}: OCR failed: {e:#}")),
        }
    }
    Ok((texts, problems))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_fax_data_in_a_tiff() {
        let t = ccitt_tiff(&[1, 2, 3], 1728, 2200, -1, false);
        assert_eq!(&t[..4], b"II*\0");
        let n = u16::from_le_bytes([t[8], t[9]]) as usize;
        assert_eq!(n, 9);
        // compression 4 (G4), and the data at the end
        let comp = (0..n)
            .map(|i| 10 + i * 12)
            .find(|&o| u16::from_le_bytes([t[o], t[o + 1]]) == 259)
            .unwrap();
        assert_eq!(u16::from_le_bytes([t[comp + 8], t[comp + 9]]), 4);
        assert_eq!(&t[t.len() - 3..], &[1, 2, 3]);
        assert_eq!(
            ccitt_tiff(&[0], 8, 8, 0, true).len(),
            8 + 2 + 10 * 12 + 4 + 1
        );
        assert_eq!(
            to_bgra(&[10, 20, 30], 1, 1, 3).unwrap(),
            vec![30, 20, 10, 255]
        );
        assert!(to_bgra(&[1], 2, 1, 1).is_none());
    }

    #[test]
    fn finds_the_scan_on_a_page() {
        // one page, one 2x1 RGB picture (uncompressed) and no text
        let px = [255u8, 0, 0, 0, 0, 255];
        let objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            [
                b"<< /Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 6 >>\nstream\n".as_slice(),
                &px,
                b"\nendstream",
            ]
            .concat(),
            b"<< /Length 30 >>\nstream\nq 612 0 0 792 0 0 cm /Im1 Do Q\nendstream".to_vec(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        let mut t = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        for o in offs {
            t.push_str(&format!("{o:010} 00000 n \n"));
        }
        t.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
            objs.len() + 1
        ));
        out.extend_from_slice(t.as_bytes());
        let pics = page_pictures(&out, &[1]).unwrap();
        assert_eq!(
            pics,
            vec![(
                1,
                PagePicture::Bgra {
                    width: 2,
                    height: 1,
                    px: vec![0, 0, 255, 255, 255, 0, 0, 255]
                }
            )]
        );
        let pdf = crate::pdf::read(&out).unwrap();
        assert_eq!(pdf.looks_scanned(), vec![1]);
        if !cfg!(windows) {
            let e = ocr_pages(&out, &[1]).unwrap_err().to_string();
            assert!(e.contains("Windows only"), "{e}");
        }
    }
}
