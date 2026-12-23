#!/usr/bin/env python3
"""Edge-case files for Pneumatic's office readers, made with independent libraries
(openpyxl, xlsxwriter, python-docx, reportlab, pypdf) and LibreOffice where it is installed.

    python3 scripts/make-edge-files.py OUT_DIR

Every name, number and record in them is made up. The files are not kept in the repository:
`tests/office_edge.rs` reads them when PNEUMATIC_EDGE_DIR points at OUT_DIR, and checks each one
against what this script wrote into OUT_DIR/expected.json.
"""

import datetime as dt
import json
import os
import shutil
import subprocess
import sys
import zipfile

out = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "edge")
os.makedirs(out, exist_ok=True)
expected = {}


def path(name):
    return os.path.join(out, name)


def expect(name, **facts):
    expected[name] = facts


NAMES = ["Exámple, Zoë", "O'Brien-Ñúñez, José", "Ślęzak, Łucja", "李, 小明", "Smith  Jr., Bob", "  Leading, Space"]

# ---------------------------------------------------------------- Excel
try:
    import openpyxl
    from openpyxl.styles import numbers

    wb = openpyxl.Workbook()
    wb.save(path("empty.xlsx"))
    expect("empty.xlsx", kind="xlsx", sheets=["Sheet"], rows=0)

    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Ünit 4 West"
    ws.append(["Name", "MRN", "Admitted", "Dose mg", "Discharged", "Notes"])
    rows = []
    for i, n in enumerate(NAMES):
        r = [n, f"{i:07d}", dt.datetime(2026, 12, 1 + i, 7, 30), 12.5 * (i + 1), i % 2 == 0, "line one\nline two" if i == 0 else "😀 ok"]
        ws.append(r)
        rows.append(r)
    for c in ws["C"][1:]:
        c.number_format = "mm/dd/yyyy hh:mm"
    ws2 = wb.create_sheet("O'Brien's list")
    ws2["A1"] = "Total"
    ws2["B1"] = "=SUM('Ünit 4 West'!D2:D7)"
    ws3 = wb.create_sheet("Hidden")
    ws3.sheet_state = "hidden"
    ws3["A1"] = "secret-ish"
    wb.save(path("multi-sheet.xlsx"))
    expect(
        "multi-sheet.xlsx",
        kind="xlsx",
        sheets=["Ünit 4 West", "O'Brien's list", "Hidden"],
        headers=["Name", "MRN", "Admitted", "Dose mg", "Discharged", "Notes"],
        rows=len(NAMES),
        first_row=[NAMES[0], "0000000", "12/01/2026 07:30", "12.5", "TRUE", "line one\nline two"],
        contains=["李, 小明", "Ślęzak", "0000005", "😀 ok"],
    )

    wb = openpyxl.Workbook()
    ws = wb.active
    ws["A1"] = "Unit census"
    ws.merge_cells("A1:D1")
    ws["A3"], ws["B3"], ws["C3"], ws["D3"] = "Bed", "Name", "Age", "Allergies"
    ws.append(["4W-01", NAMES[0], 67, "Penicillin"])
    ws.append([None, None, None, None])
    ws.append(["4W-03", NAMES[1], 54, None])
    ws["B5"] = None
    ws.merge_cells("C7:D7")
    ws["A7"], ws["B7"], ws["C7"] = "4W-04", NAMES[2], "see chart"
    wb.save(path("merged-and-blank.xlsx"))
    expect("merged-and-blank.xlsx", kind="xlsx", contains=["Unit census", "4W-03", "see chart", "Penicillin"])

    wb = openpyxl.Workbook()
    ws = wb.active
    ws.append(["What", "Value"])
    cases = [
        ("percent", 0.125, "0.0%", "12.5%"),
        ("currency", -1234.5, '"$"#,##0.00_);[Red]("$"#,##0.00)', "($1,234.50)"),
        ("thousands", 1234567, "#,##0", "1,234,567"),
        ("date iso", dt.date(2026, 2, 28), "yyyy-mm-dd", "2026-02-28"),
        ("date long", dt.date(2026, 12, 22), "dddd, mmmm d, yyyy", "Tuesday, December 22, 2026"),
        ("time", dt.time(14, 5), "h:mm AM/PM", "2:05 PM"),
        ("leap day", dt.date(2024, 2, 29), "mm/dd/yyyy", "02/29/2024"),
        ("text zip", "07030", "@", "07030"),
        ("scientific", 0.000123, "0.00E+00", "1.23E-04"),
        ("fraction", 0.5, "# ?/?", "1/2"),
        ("big int", 12345678901234, "0", "12345678901234"),
        ("negative zero dp", -0.4, "0", "-0"),
        ("bool", True, "General", "TRUE"),
    ]
    for name, v, fmt, _ in cases:
        ws.append([name, v])
        ws.cell(ws.max_row, 2).number_format = fmt
    wb.save(path("formats.xlsx"))
    expect("formats.xlsx", kind="xlsx", cells={name: shown for name, _, _, shown in cases})
except ImportError:
    print("openpyxl missing: no Excel files")

try:
    import xlsxwriter

    wb = xlsxwriter.Workbook(path("big.xlsx"), {"constant_memory": True})
    ws = wb.add_worksheet("Results")
    ws.write_row(0, 0, ["MRN", "Name", "Test", "Value", "Unit", "Flag", "Collected", "Ward", "Doctor", "Note"])
    datef = wb.add_format({"num_format": "yyyy-mm-dd"})
    for i in range(1, 50001):
        ws.write_row(i, 0, [f"{i:07d}", f"Example, Patient {i}", "Potassium", 3.5 + (i % 20) / 10, "mmol/L", "H" if i % 7 == 0 else ""])
        ws.write_datetime(i, 6, dt.datetime(2026, 1, 1) + dt.timedelta(days=i % 365), datef)
        ws.write_row(i, 7, ["4 West", "Dr. Example", "note " * (i % 5)])
    wb.close()
    expect("big.xlsx", kind="xlsx", rows=50000, contains=["0050000", "Example, Patient 49999"])

    wb = xlsxwriter.Workbook(path("formulas-no-cache.xlsx"))
    ws = wb.add_worksheet()
    ws.write_row(0, 0, ["a", "b", "sum"])
    ws.write_row(1, 0, [2, 3])
    ws.write_formula(1, 2, "=A2+B2")  # xlsxwriter stores 0 as the cached value
    ws.write_formula(2, 2, "=A2*B2", None, 6)  # with a cached value
    wb.close()
    expect("formulas-no-cache.xlsx", kind="xlsx", note="formula cells: C2 has no real cached value, C3 has 6")
except ImportError:
    print("xlsxwriter missing")

# ---------------------------------------------------------------- Word
try:
    import docx
    from docx.enum.text import WD_BREAK
    from docx.oxml import OxmlElement
    from docx.oxml.ns import qn

    d = docx.Document()
    d.save(path("empty.docx"))
    expect("empty.docx", kind="docx", text="")

    d = docx.Document()
    d.add_heading("Discharge letter", 1)
    p = d.add_paragraph("Dear ")
    # a placeholder split over runs with different formatting, as Word does
    p.add_run("{{pa").bold = True
    p.add_run("tient ")
    p.add_run("name}}").italic = True
    p.add_run(", born {{birth date}}.")
    d.add_paragraph("Allergies: {{allergies}}")
    d.add_paragraph("Ünïcödé: café, naïve, 李小明, עברית, 😀, Ω≈ç√")
    sec = d.sections[0]
    sec.header.paragraphs[0].text = "MRN {{mrn}}"
    sec.footer.paragraphs[0].text = "Page footer {{ward}}"
    t = d.add_table(rows=1, cols=3)
    t.rows[0].cells[0].text, t.rows[0].cells[1].text, t.rows[0].cells[2].text = "Medicine", "Dose", "When"
    r = t.add_row().cells
    r[0].text, r[1].text, r[2].text = "{{row.medicine}}", "{{row.dose}}", "{{row.when}}"
    # a merged header cell and a nested table
    t2 = d.add_table(rows=3, cols=3)
    a = t2.cell(0, 0).merge(t2.cell(0, 2))
    a.text = "Vitals (merged across)"
    t2.cell(1, 0).text, t2.cell(1, 1).text, t2.cell(1, 2).text = "BP", "Pulse", "Temp"
    t2.cell(2, 0).text, t2.cell(2, 1).text, t2.cell(2, 2).text = "120/80", "72", "36.8"
    inner = t2.cell(2, 2).add_table(rows=1, cols=2)
    inner.cell(0, 0).text, inner.cell(0, 1).text = "nested", "cell"
    v = d.add_table(rows=3, cols=2)
    v.cell(0, 0).merge(v.cell(1, 0)).text = "vertical merge"
    v.cell(0, 1).text, v.cell(1, 1).text, v.cell(2, 1).text = "x", "y", "z"
    pb = d.add_paragraph("before break")
    pb.add_run().add_break(WD_BREAK.PAGE)
    pb.add_run("after break")
    d.add_paragraph("Bullet one", style="List Bullet")
    d.save(path("letter-template.docx"))
    expect(
        "letter-template.docx",
        kind="docx",
        placeholders=["patient name", "birth date", "allergies", "row.medicine", "row.dose", "row.when"],
        contains=["Discharge letter", "李小明", "עברית", "Vitals (merged across)", "120/80", "after break", "Bullet one"],
        fill={"patient name": "O'Brien & <Sons>", "birth date": "03/14/1958", "allergies": "none known", "mrn": "0000101", "ward": "4 West"},
        rows=[{"medicine": "Amoxicillin", "dose": "875 mg", "when": "twice daily"}, {"medicine": "Paracétamol", "dose": "1 g", "when": "as needed"}],
    )

    d = docx.Document()
    for i in range(3000):
        d.add_paragraph(f"Paragraph {i}: the quick brown fox. Patient {NAMES[i % len(NAMES)]}.")
    t = d.add_table(rows=1, cols=4)
    for i in range(1500):
        c = t.add_row().cells
        c[0].text, c[1].text, c[2].text, c[3].text = f"{i:05d}", "Potassium", f"{3.5 + i % 20 / 10:.1f}", "mmol/L"
    d.save(path("big.docx"))
    expect("big.docx", kind="docx", contains=["Paragraph 2999", "01499"])
except ImportError:
    print("python-docx missing: no Word files")

# ---------------------------------------------------------------- PDF
try:
    from reportlab.lib.pagesizes import letter
    from reportlab.pdfbase import pdfmetrics
    from reportlab.pdfbase.ttfonts import TTFont
    from reportlab.pdfgen import canvas

    pdfmetrics.registerFont(TTFont("DejaVu", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"))

    c = canvas.Canvas(path("unicode.pdf"), pagesize=letter)
    c.setFont("DejaVu", 12)
    y = 740
    for line in ["Patient: Exámple, Zoë", "MRN: 0000101", "Allergies: Pénicilline", "Ślęzak, Łucja ✓", "Glucose: 162 mg/dL (H)"]:
        c.drawString(72, y, line)
        y -= 20
    c.showPage()
    c.save()
    expect("unicode.pdf", kind="pdf", pages=1, contains=["Exámple, Zoë", "0000101", "Pénicilline", "Ślęzak"], values={"MRN": "0000101", "Patient": "Exámple, Zoë"})

    c = canvas.Canvas(path("many-pages.pdf"), pagesize=letter)
    for page in range(1, 201):
        c.setFont("Helvetica", 11)
        c.drawString(72, 740, f"Page {page} of 200")
        for j in range(40):
            c.drawString(72, 700 - j * 15, f"Line {j}: result {page * 100 + j}")
        c.showPage()
    c.save()
    expect("many-pages.pdf", kind="pdf", pages=200, contains=["Page 200 of 200", "result 20039"])

    c = canvas.Canvas(path("empty-page.pdf"), pagesize=letter)
    c.showPage()
    c.save()
    expect("empty-page.pdf", kind="pdf", pages=1)

    c = canvas.Canvas(path("form-kinds.pdf"), pagesize=letter)
    f = c.acroForm
    c.drawString(72, 720, "Name:")
    f.textfield(name="patient_name", x=150, y=710, width=200, height=20)
    c.drawString(72, 680, "Smoker:")
    f.checkbox(name="smoker", x=150, y=675, size=15, checked=False)
    c.drawString(72, 640, "Sex:")
    f.radio(name="sex", value="F", x=150, y=635, selected=False)
    f.radio(name="sex", value="M", x=180, y=635, selected=False)
    f.choice(name="ward", options=["4 West", "5 East", "ICU"], value="4 West", x=150, y=600, width=120, height=20)
    f.textfield(name="notes", x=150, y=500, width=300, height=60, fieldFlags="multiline")
    c.showPage()
    c.save()
    expect("form-kinds.pdf", kind="pdf", fields=["patient_name", "smoker", "sex", "ward", "notes"], fill={"patient name": "Exámple, Zoë (H)", "smoker": "yes", "sex": "F", "ward": "ICU", "notes": "line 1\nline 2"})

    from pypdf import PdfReader, PdfWriter

    for name, user in [("encrypted-open.pdf", ""), ("encrypted-password.pdf", "secret")]:
        w = PdfWriter(clone_from=path("unicode.pdf"))
        w.encrypt(user_password=user, owner_password="owner", algorithm="AES-128")
        with open(path(name), "wb") as fh:
            w.write(fh)
    expect("encrypted-open.pdf", kind="pdf", note="encrypted, empty user password: should read")
    expect("encrypted-password.pdf", kind="pdf", error=True, note="needs a password: should fail clearly")

    b = open(path("unicode.pdf"), "rb").read()
    open(path("truncated.pdf"), "wb").write(b[: len(b) // 2])
    expect("truncated.pdf", kind="pdf", error=True, note="cut in half: a clear error, never a crash")
except ImportError as e:
    print("reportlab or pypdf missing:", e)

# ---------------------------------------------------------------- text formats
open(path("bom-semicolon.csv"), "wb").write("\ufeffName;MRN;Note\r\nExámple, Zoë;007;\"two\r\nlines\"\r\nSmith;008;ok\r\n".encode("utf-8"))
expect("bom-semicolon.csv", kind="csv", headers=["Name", "MRN", "Note"], rows=2, first_row=["Exámple, Zoë", "007", "two\r\nlines"])
open(path("latin1.csv"), "wb").write("Name,City\nJosé,Bogotá\nZoë,Köln\n".encode("latin-1"))
expect("latin1.csv", kind="csv", contains=["José", "Bogotá", "Köln"], note="Windows-1252 / Latin-1, as old Excel saves")
open(path("utf16.csv"), "wb").write("Name\tMRN\nExámple, Zoë\t007\n".encode("utf-16"))
expect("utf16.csv", kind="csv", contains=["Exámple, Zoë", "007"], note="Excel's 'Unicode text' export is UTF-16")
open(path("ragged.csv"), "w").write("a,b,c\n1,2\n3,4,5,6\n\n,,\n")
expect("ragged.csv", kind="csv")
open(path("header-only.csv"), "w").write("Name,MRN\n")
expect("header-only.csv", kind="csv", headers=["Name", "MRN"], rows=0)
open(path("empty.csv"), "w").write("")
expect("empty.csv", kind="csv")

open(path("array.json"), "w").write(json.dumps([{"name": n, "mrn": f"{i:07d}"} for i, n in enumerate(NAMES)], ensure_ascii=False))
expect("array.json", kind="json", rows=len(NAMES), contains=["李, 小明"])
open(path("deep.json"), "w").write("[" * 100 + "1" + "]" * 100)
expect("deep.json", kind="json")
open(path("too-deep.json"), "w").write("[" * 5000 + "]" * 5000)
expect("too-deep.json", kind="json", error=True)
open(path("ndjson.json"), "w").write('{"a":1}\n{"a":2}\n')
expect("ndjson.json", kind="json", error=True, note="newline-delimited JSON is not one JSON value")
open(path("bom.json"), "wb").write('\ufeff{"resourceType":"Patient","name":[{"family":"Exámple","given":["Zoë"]}],"birthDate":"1958-03-14"}'.encode("utf-8"))
expect("bom.json", kind="json", values={"patient name": "Exámple, Zoë"})
open(path("bignum.json"), "w").write('{"mrn": 12345678901234567890, "dose": 1e400, "x": -0.0}')
expect("bignum.json", kind="json", error=True, note="1e400 is past what a 64-bit number holds: refused with a clear message")

hl7 = "MSH|^~\\&|LAB|HOSP|EHR|HOSP|20261222073000||ORU^R01|MSG0001|P|2.5.1\rPID|1||0000101^^^HOSP^MR~XX-99^^^SSA||O\\T\\Brien^Jos\\S\\e^Q||19580314|F\rOBR|1||LAB1|CHEM^Chemistry\rOBX|1|NM|2823-3^Potassium^LN||4.1|mmol/L|3.5-5.1|N|||F\rOBX|2|ST|NOTE^Note||line one\\X0D\\line two \\F\\ pipe||||||F\rZZZ|custom|segment\r"
open(path("escapes.hl7"), "w", newline="").write(hl7)
expect("escapes.hl7", kind="hl7", contains=["0000101", "4.1"], values={"PID-5.1": "O&Brien"})
open(path("lf-endings.hl7"), "w", newline="").write(hl7.replace("\r", "\n"))
expect("lf-endings.hl7", kind="hl7", contains=["Potassium"])
open(path("crlf-endings.hl7"), "w", newline="").write(hl7.replace("\r", "\r\n"))
expect("crlf-endings.hl7", kind="hl7", contains=["Potassium"])
open(path("mllp.hl7"), "wb").write(b"\x0b" + hl7.encode() + b"\x1c\r")
expect("mllp.hl7", kind="hl7", contains=["Potassium"], note="MLLP framing bytes around the message")
open(path("two-messages.hl7"), "w", newline="").write(hl7 + hl7.replace("MSG0001", "MSG0002").replace("0000101", "0000102"))
expect("two-messages.hl7", kind="hl7", contains=["0000102"], note="two messages in one file")
open(path("custom-delims.hl7"), "w", newline="").write("MSH#*!$%#LAB#HOSP#EHR#HOSP#20261222##ADT*A01#1#P#2.5\rPID#1##0000101***HOSP##Example*Alice\r")
expect("custom-delims.hl7", kind="hl7", values={"PID-5.1": "Example"})

open(path("utf16.xml"), "wb").write('<?xml version="1.0" encoding="UTF-16"?><patients><patient><name>Exámple, Zoë</name></patient></patients>'.encode("utf-16"))
expect("utf16.xml", kind="xml", contains=["Exámple, Zoë"])
open(path("latin1.xml"), "wb").write('<?xml version="1.0" encoding="ISO-8859-1"?><patients><patient><name>José</name></patient></patients>'.encode("latin-1"))
expect("latin1.xml", kind="xml", contains=["José"])
open(path("doctype-system.xml"), "w").write('<?xml version="1.0"?>\n<!DOCTYPE note SYSTEM "note.dtd">\n<note><to>Ward</to><body>Check K+</body></note>')
expect("doctype-system.xml", kind="xml", contains=["Check K+"], note="a DOCTYPE that only names a DTD; never fetched")
open(path("xxe.xml"), "w").write('<?xml version="1.0"?>\n<!DOCTYPE r [<!ENTITY x SYSTEM "file:///etc/passwd">]>\n<r>&x;</r>')
expect("xxe.xml", kind="xml", error=True, absent=["root:"])
open(path("laughs.xml"), "w").write('<?xml version="1.0"?><!DOCTYPE l [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;"><!ENTITY c "&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;"><!ENTITY d "&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;"><!ENTITY e "&d;&d;&d;&d;&d;&d;&d;&d;&d;&d;"><!ENTITY f "&e;&e;&e;&e;&e;&e;&e;&e;&e;&e;"><!ENTITY g "&f;&f;&f;&f;&f;&f;&f;&f;&f;&f;"><!ENTITY h "&g;&g;&g;&g;&g;&g;&g;&g;&g;&g;">]><l>&h;</l>')
expect("laughs.xml", kind="xml", error=True)
open(path("deep.xml"), "w").write("<a>" * 100000 + "x" + "</a>" * 100000)
expect("deep.xml", kind="xml", error=True, note="100,000 levels deep")
open(path("namespaces.xml"), "w").write('<r xmlns="urn:a" xmlns:b="urn:b"><b:item id="1"><b:name>One</b:name></b:item><b:item id="2"><b:name>Two</b:name></b:item></r>')
expect("namespaces.xml", kind="xml", rows=2, contains=["One", "Two"])

open(path("messy.html"), "w").write(
    '<html><head><meta charset="windows-1252"><style>td{}</style><script>var t="<td>no</td>";</script></head><body>'
    "<!-- <table><tr><td>comment</td></tr></table> -->"
    "<table><thead><tr><th colspan=2>Name<th>MRN</thead><tbody><tr><td>Ex&aacute;mple<td>Zo&euml;<td>007"
    "<tr><td rowspan=2>Smith<td>Bob<td>008<tr><td>Ann<td>009</table>"
    "<table><tr><td>outer<table><tr><td>inner</td></tr></table></td><td>after</td></tr></table>"
    "<p>Patient:&nbsp;Ex&#225;mple&#x2C; Zo&#235;</p></body></html>"
)
expect("messy.html", kind="html", contains=["Exámple", "Zoë", "inner", "after"], absent=["comment", "var t"])
open(path("cp1252.html"), "wb").write('<html><head><meta charset="windows-1252"></head><body><p>Caf\xe9 \x93quoted\x94</p></body></html>'.encode("latin-1"))
expect("cp1252.html", kind="html", contains=["Café"], note="an old page saved as Windows-1252")

open(path("tricky.md"), "w", newline="").write(
    "---\ntitle: front matter\n---\r\n# Handoff {{ward}}\r\n\r\nName | MRN\r\n--- | ---\r\nExámple, Zoë | 007\r\nPipe \\| inside | `a|b`\r\n\r\n```\r\n| not | a table |\r\n|---|---|\r\n| x | y |\r\n```\r\n\r\n- **Allergies:** none\r\n"
)
expect("tricky.md", kind="md", rows=2, first_row=["Exámple, Zoë", "007"], placeholders=["ward"], absent_tables=["not"])

open(path("shift.txt"), "w").write("Patient: Exámple, Zoë\nMRN: 007\nTime: 07:30\nURL: https://example.test/a:b\n")
expect("shift.txt", kind="txt", values={"Patient": "Exámple, Zoë", "MRN": "007", "Time": "07:30"})

# ---------------------------------------------------------------- security
def zip_with(name, entries, method=zipfile.ZIP_DEFLATED):
    with zipfile.ZipFile(path(name), "w", method) as z:
        for n, data in entries:
            z.writestr(n, data)


base_ct = '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/></Types>'
rels = '<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>'
doc = '<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>hi</w:t></w:r></w:p></w:body></w:document>'
zip_with("bomb.docx", [("[Content_Types].xml", base_ct), ("_rels/.rels", rels), ("word/document.xml", doc), ("word/media/pad.bin", b"\0" * (600 * 1024 * 1024))])
expect("bomb.docx", kind="docx", error=True, note="600 MB of zeros packed into a few hundred KB")
zip_with("xxe.docx", [("[Content_Types].xml", base_ct), ("_rels/.rels", rels), ("word/document.xml", '<?xml version="1.0"?><!DOCTYPE w [<!ENTITY x SYSTEM "file:///etc/passwd">]>' + doc.split("?>", 1)[1].replace("hi", "&x;"))])
expect("xxe.docx", kind="docx", error=True, absent=["root:"])
zip_with("traversal.docx", [("[Content_Types].xml", base_ct), ("_rels/.rels", rels), ("word/document.xml", doc), ("../../evil.txt", "x"), ("/abs/evil.txt", "x")])
expect("traversal.docx", kind="docx", contains=["hi"], note="parts named ../ and /: never written out, read in memory only")
open(path("not-a-zip.docx"), "wb").write(b"%PDF-1.4 renamed")
expect("not-a-zip.docx", kind="docx", error=True)
open(path("old-word.doc.docx"), "wb").write(bytes([0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) + b"\0" * 504)
expect("old-word.doc.docx", kind="docx", error=True)
b = open(path("letter-template.docx"), "rb").read() if os.path.exists(path("letter-template.docx")) else b""
if b:
    open(path("truncated.docx"), "wb").write(b[: len(b) // 2])
    expect("truncated.docx", kind="docx", error=True)

# ---------------------------------------------------------------- LibreOffice
soffice = shutil.which("soffice") or shutil.which("libreoffice")
if soffice:
    lo = path("lo")
    os.makedirs(lo, exist_ok=True)
    src_html = os.path.join(lo, "lo-letter.html")
    open(src_html, "w").write("<html><body><h1>Letter</h1><p>Dear {{patient name}},</p><table border=1><tr><th>Test</th><th>Value</th></tr><tr><td>Potassium</td><td>4.1</td></tr></table></body></html>")
    src_csv = os.path.join(lo, "lo-sheet.csv")
    open(src_csv, "w").write("Name,MRN,Date\nExámple Zoë,007,2026-12-22\nSmith Bob,008,2026-12-23\n")
    env = dict(os.environ, HOME=lo)
    for src, fmt in [(src_html, "docx:MS Word 2007 XML"), (src_csv, "xlsx"), (src_html, "pdf")]:
        subprocess.run([soffice, "--headless", "--convert-to", fmt, "--outdir", out, src], env=env, capture_output=True, timeout=180)
    expect("lo-letter.docx", kind="docx", placeholders=["patient name"], contains=["Potassium"])
    # LibreOffice turns the CSV's 008 into the number 8, as Excel does
    expect("lo-sheet.xlsx", kind="xlsx", rows=2, contains=["Exámple Zoë", "8"])
    expect("lo-letter.pdf", kind="pdf", contains=["Potassium", "4.1"])
    shutil.rmtree(lo, ignore_errors=True)

json.dump(expected, open(path("expected.json"), "w"), indent=1, ensure_ascii=False, default=str)
print(f"{len(expected)} files in {out}")
