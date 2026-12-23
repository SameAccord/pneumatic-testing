//! Files the downloads page offers: a PDF report, CSV, XLSX, DOCX, ZIP, a PNG chart, a text file
//! with a non-ASCII name and a large file. Every one is built here from the seeded records, so
//! the same request gives the same bytes and `/api/files` can list the size and SHA-1 each
//! download must have (the source of truth for a download check).

use std::fmt::Write as _;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::data::{Record, records};

/// Size of `/download/large.bin`.
pub const LARGE_BYTES: usize = 20 * 1024 * 1024;

/// One file on offer: URL name, the name the browser should save it as, type and bytes.
pub struct DemoFile {
    pub path: &'static str,
    pub save_as: &'static str,
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
}

/// The rows the CSV, XLSX and PDF hold.
pub fn report_rows() -> Vec<Record> {
    records().into_iter().take(12).collect()
}

/// Every file name the page links to, in page order.
pub const FILES: [&str; 8] = [
    "report.pdf",
    "orders.csv",
    "orders.xlsx",
    "letter.docx",
    "bundle.zip",
    "chart.png",
    "notes.txt",
    "large.bin",
];

/// Build one file by its URL name.
pub fn file(name: &str) -> Option<DemoFile> {
    let f = |path, save_as, content_type, bytes| DemoFile {
        path,
        save_as,
        content_type,
        bytes,
    };
    Some(match name {
        "report.pdf" => f(
            "report.pdf",
            "sales-report.pdf",
            "application/pdf",
            pdf_report(),
        ),
        "orders.csv" => f("orders.csv", "orders.csv", "text/csv; charset=utf-8", csv()),
        "orders.xlsx" => f(
            "orders.xlsx",
            "orders.xlsx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            xlsx(),
        ),
        "letter.docx" => f(
            "letter.docx",
            "letter.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            docx(),
        ),
        "bundle.zip" => f("bundle.zip", "bundle.zip", "application/zip", bundle()),
        "chart.png" => f("chart.png", "chart.png", "image/png", png_chart()),
        "notes.txt" => f(
            "notes.txt",
            "Résumé notes 2026.txt",
            "text/plain; charset=utf-8",
            "Made-up notes for the download checks.\nLine two: ünïcödé survives.\n"
                .as_bytes()
                .to_vec(),
        ),
        "large.bin" => f(
            "large.bin",
            "large.bin",
            "application/octet-stream",
            large(),
        ),
        _ => return None,
    })
}

/// `Content-Disposition` for a download, with the UTF-8 name too (RFC 6266).
pub fn disposition(save_as: &str) -> String {
    let ascii: String = save_as
        .chars()
        .map(|c| if c.is_ascii() && c != '"' { c } else { '_' })
        .collect();
    let mut enc = String::new();
    for b in save_as.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            enc.push(b as char);
        } else {
            let _ = write!(enc, "%{b:02X}");
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{enc}")
}

pub fn sha1_hex(b: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(b);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `/api/files`: what each download must be.
pub fn manifest() -> Value {
    let files: Vec<Value> = FILES
        .iter()
        .filter_map(|n| file(n))
        .map(|f| {
            json!({
                "url": format!("/download/{}", f.path),
                "save_as": f.save_as,
                "type": f.content_type.split(';').next().unwrap_or(""),
                "size": f.bytes.len(),
                "sha1": sha1_hex(&f.bytes),
            })
        })
        .collect();
    let rows: Vec<Value> = report_rows()
        .iter()
        .map(|r| json!({"Order": r.id, "Customer": r.name, "Region": r.region, "Amount": r.amount}))
        .collect();
    json!({ "files": files, "rows": rows })
}

fn csv() -> Vec<u8> {
    let mut s = String::from("Order,Customer,Region,Amount\r\n");
    for r in report_rows() {
        let _ = write!(s, "{},{},{},{}\r\n", r.id, r.name, r.region, r.amount);
    }
    s.into_bytes()
}

// ------------------------------------------------------------------------------------------
// PDF: one page, Helvetica, a title, two label/value pairs and the table

fn pdf_esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

pub fn pdf_report() -> Vec<u8> {
    let rows = report_rows();
    let total: i64 = rows.iter().map(|r| r.cents).sum();
    let mut c = String::new();
    let mut text = |x: f64, y: f64, size: f64, s: &str| {
        let _ = writeln!(c, "BT /F1 {size} Tf {x} {y} Td ({}) Tj ET", pdf_esc(s));
    };
    text(72.0, 740.0, 16.0, "Sales report");
    text(72.0, 712.0, 11.0, "Orders:");
    text(200.0, 712.0, 11.0, &rows.len().to_string());
    text(72.0, 696.0, 11.0, "Total:");
    text(200.0, 696.0, 11.0, &super::data::money(total));
    let cols = [72.0, 150.0, 300.0, 400.0];
    let mut y = 660.0;
    for (i, h) in ["Order", "Customer", "Region", "Amount"].iter().enumerate() {
        text(cols[i], y, 11.0, h);
    }
    for r in &rows {
        y -= 16.0;
        for (i, v) in [&r.id, &r.name, &r.region.to_string(), &r.amount]
            .iter()
            .enumerate()
        {
            text(cols[i], y, 10.0, v);
        }
    }
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_string(),
        "<< /Title (Sales report) /Producer (pneumatic demo) >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 6 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{c}endstream", c.len()),
    ];
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    let mut x = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
    for off in offsets {
        let _ = writeln!(x, "{off:010} 00000 n ");
    }
    let _ = write!(
        x,
        "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objs.len() + 1
    );
    out.extend_from_slice(x.as_bytes());
    out
}

// ------------------------------------------------------------------------------------------
// ZIP (stored entries): the container for XLSX, DOCX and the bundle

pub fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let crc = crc.sum();
        let offset = out.len() as u32;
        let n = name.as_bytes();
        // local header: version 20, flags 0x0800 (UTF-8 names), stored, fixed 1980 date
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        for v in [20u16, 0x0800, 0, 0, 0x21] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(n);
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        for v in [20u16, 20, 0x0800, 0, 0, 0x21] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(n.len() as u16).to_le_bytes());
        for v in [0u16, 0, 0, 0] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(n);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";

/// A one-sheet workbook with inline strings and numbers.
pub fn xlsx() -> Vec<u8> {
    let types = format!(
        "{XML}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
<Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
</Types>"
    );
    let rels = format!(
        "{XML}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
</Relationships>"
    );
    let workbook = format!(
        "{XML}<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
<sheets><sheet name=\"Orders\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>"
    );
    let wb_rels = format!(
        "{XML}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
</Relationships>"
    );
    let cols = ["A", "B", "C", "D"];
    let s = |r: usize, c: usize, v: &str| {
        format!(
            "<c r=\"{}{r}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
            cols[c],
            xml_esc(v)
        )
    };
    let mut sheet = format!(
        "{XML}<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>"
    );
    sheet.push_str("<row r=\"1\">");
    for (i, h) in ["Order", "Customer", "Region", "Amount"].iter().enumerate() {
        sheet.push_str(&s(1, i, h));
    }
    sheet.push_str("</row>");
    for (n, r) in report_rows().iter().enumerate() {
        let row = n + 2;
        let _ = write!(
            sheet,
            "<row r=\"{row}\">{}{}{}<c r=\"D{row}\"><v>{}</v></c></row>",
            s(row, 0, &r.id),
            s(row, 1, &r.name),
            s(row, 2, r.region),
            r.amount
        );
    }
    sheet.push_str("</sheetData></worksheet>");
    zip(&[
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("xl/workbook.xml", workbook.as_bytes()),
        ("xl/_rels/workbook.xml.rels", wb_rels.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ])
}

/// A Word document with a heading and three paragraphs.
pub fn docx() -> Vec<u8> {
    let types = format!(
        "{XML}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
</Types>"
    );
    let rels = format!(
        "{XML}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
</Relationships>"
    );
    let mut body = String::new();
    for p in LETTER {
        let _ = write!(
            body,
            "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
            xml_esc(p)
        );
    }
    let doc = format!(
        "{XML}<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}</w:body></w:document>"
    );
    zip(&[
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/document.xml", doc.as_bytes()),
    ])
}

/// The paragraphs of `letter.docx`.
pub const LETTER: [&str; 4] = [
    "Order confirmation",
    "Dear Avery Example,",
    "Thank you for order R-00001. It ships within two working days.",
    "Made-up letter for the download checks.",
];

fn bundle() -> Vec<u8> {
    let readme = b"Made-up bundle: orders.csv and sales-report.pdf.\n";
    zip(&[
        ("readme.txt", readme),
        ("orders.csv", &csv()),
        ("sales-report.pdf", &pdf_report()),
    ])
}

/// A 240x120 bar chart of the first six records' amounts.
pub fn png_chart() -> Vec<u8> {
    let (w, h) = (240u32, 120u32);
    let rows = report_rows();
    let max = rows.iter().take(6).map(|r| r.cents).max().unwrap_or(1) as f64;
    let mut px = vec![255u8; (w * h * 3) as usize];
    for (i, r) in rows.iter().take(6).enumerate() {
        let bar_h = ((r.cents as f64 / max) * 100.0) as u32;
        let x0 = 12 + i as u32 * 38;
        for x in x0..x0 + 26 {
            for y in (h - 10 - bar_h)..(h - 10) {
                let o = ((y * w + x) * 3) as usize;
                px[o..o + 3].copy_from_slice(&[0xE8, 0x6A, 0x1C]);
            }
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        if let Ok(mut wr) = enc.write_header() {
            let _ = wr.write_image_data(&px);
        }
    }
    out
}

fn large() -> Vec<u8> {
    let mut rng = super::data::Seeded::new(42);
    let mut out = Vec::with_capacity(LARGE_BYTES);
    while out.len() < LARGE_BYTES {
        out.extend_from_slice(&rng.next().to_le_bytes());
    }
    out.truncate(LARGE_BYTES);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webdriver::upload::read_zip;

    #[test]
    fn zips_open_and_hold_what_they_say() {
        let x = read_zip(&xlsx()).unwrap();
        let sheet = x
            .iter()
            .find(|e| e.name == "xl/worksheets/sheet1.xml")
            .unwrap();
        let s = String::from_utf8_lossy(&sheet.data);
        let first = &report_rows()[0];
        assert!(s.contains(&first.id) && s.contains(&first.amount), "{s}");
        let d = read_zip(&docx()).unwrap();
        let doc = String::from_utf8_lossy(
            &d.iter()
                .find(|e| e.name == "word/document.xml")
                .unwrap()
                .data,
        )
        .to_string();
        assert!(doc.contains(LETTER[2]));
        let b = read_zip(&bundle()).unwrap();
        let names: Vec<_> = b.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["readme.txt", "orders.csv", "sales-report.pdf"]);
        assert_eq!(b[1].data, csv());
    }

    #[test]
    fn the_png_decodes() {
        let img = crate::visual::Image::decode(&png_chart()).unwrap();
        assert_eq!((img.width, img.height), (240, 120));
    }

    #[cfg(feature = "pdf")]
    #[test]
    fn the_pdf_reads_back_with_its_table() {
        let pdf = crate::pdf::read(&pdf_report()).unwrap();
        assert!(pdf.contains_text("Sales report"));
        assert_eq!(pdf.value("Orders").as_deref(), Some("12"));
        let col = pdf.column("Order").unwrap();
        assert_eq!(col.len(), 12);
    }

    #[test]
    fn manifest_lists_every_file_with_its_hash() {
        let m = manifest();
        let files = m["files"].as_array().unwrap();
        assert_eq!(files.len(), FILES.len());
        let large = files
            .iter()
            .find(|f| f["url"] == "/download/large.bin")
            .unwrap();
        assert_eq!(large["size"], LARGE_BYTES);
        assert_eq!(large["sha1"].as_str().unwrap().len(), 40);
        assert_eq!(
            disposition("Résumé notes 2026.txt"),
            "attachment; filename=\"R_sum_ notes 2026.txt\"; filename*=UTF-8''R%C3%A9sum%C3%A9%20notes%202026.txt"
        );
    }
}
