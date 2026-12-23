"""Make the sample files for test-scripts/office/ (made-up people and results only).

    pip install openpyxl python-docx reportlab
    python scripts/make-office-examples.py

The files are written by the same libraries many offices' own tools use, so the scripts read
files laid out the way Excel, Word and report tools lay them out, not files Pneumatic wrote.
"""
import datetime as dt
from pathlib import Path

import openpyxl
from openpyxl.styles import Alignment, Font
from docx import Document
from docx.shared import Pt
from reportlab.lib.pagesizes import letter
from reportlab.pdfgen import canvas

OUT = Path(__file__).resolve().parent.parent / "test-scripts" / "office"
OUT.mkdir(parents=True, exist_ok=True)

PATIENTS = [
    # name, mrn, birth, unit, room, admitted, discharge, diagnosis, follow-up, meds, attending
    ("Example, Alice", "MRN-000101", dt.date(1958, 3, 14), "4 West", "412", dt.date(2026, 12, 18),
     dt.date(2026, 12, 22), "Community-acquired pneumonia", "Primary care in 7 days",
     "Amoxicillin 875 mg twice daily for 5 days\nAcetaminophen 650 mg every 6 hours as needed",
     "Dr. Demo Provider"),
    ("Sample, Bruno", "MRN-000102", dt.date(1971, 11, 2), "4 West", "415", dt.date(2026, 12, 19),
     dt.date(2026, 12, 22), "Cellulitis, left leg", "Wound clinic in 3 days",
     "Cephalexin 500 mg four times daily for 7 days", "Dr. Demo Provider"),
    ("Demo, Chandra", "MRN-000103", dt.date(1990, 6, 30), "5 East", "503", dt.date(2026, 12, 20),
     dt.date(2026, 12, 22), "Dehydration", "Primary care in 14 days",
     "Oral rehydration as directed", "Dr. Sample Attending"),
    ("Test, Dana", "MRN-000104", dt.date(1949, 1, 9), "5 East", "507", dt.date(2026, 12, 16),
     dt.date(2026, 12, 22), "Heart failure, worsening", "Cardiology in 7 days",
     "Furosemide 40 mg daily\nLisinopril 10 mg daily\nWeigh yourself every morning",
     "Dr. Sample Attending"),
]

# ---------- Excel: today's discharges ----------
wb = openpyxl.Workbook()
ws = wb.active
ws.title = "Today"
heads = ["Name", "MRN", "Date of birth", "Unit", "Room", "Admitted", "Discharge date",
         "Diagnosis", "Follow-up", "Medications", "Attending"]
ws.append(heads)
for c in ws[1]:
    c.font = Font(bold=True)
for p in PATIENTS:
    ws.append(list(p))
for row in ws.iter_rows(min_row=2):
    for c in row:
        if isinstance(c.value, dt.date):
            c.number_format = "mm/dd/yyyy"
    row[9].alignment = Alignment(wrap_text=True)
ws["E2"].data_type = "s"  # rooms are text ("412"), as hospital sheets often hold them
for r in range(2, len(PATIENTS) + 2):
    ws.cell(r, 5).value = str(ws.cell(r, 5).value)
notes = wb.create_sheet("Notes")
notes["A1"] = "Prepared by"
notes["B1"] = "Unit clerk (made-up)"
notes["A2"] = "Patients"
notes["B2"] = "=COUNTA(Today!A2:A100)"
wb.save(OUT / "patients-today.xlsx")


# ---------- Word: one discharge summary per patient ----------
def para(doc, *runs, size=None):
    """A paragraph from (text, bold) runs: placeholders split over runs on purpose, the way
    Word stores text it spell-checked or formatted in the middle."""
    p = doc.add_paragraph()
    for text, bold in runs:
        r = p.add_run(text)
        r.bold = bold
        if size:
            r.font.size = Pt(size)
    return p


d = Document()
d.add_heading("Discharge summary", level=1)
para(d, ("Patient: ", True), ("{{patient.", False), ("name}}", False))
para(d, ("MRN: ", True), ("{{patient.mrn}}", False), ("    Date of birth: ", True),
     ("{{patient.date of birth}}", False))
para(d, ("Admitted: ", True), ("{{patient.admitted}}", False), ("    Discharged: ", True),
     ("{{patient.discharge", False), (" date}}", False))
para(d, ("Diagnosis: ", True), ("{{patient.diagnosis}}", False))
d.add_heading("Your medicines", level=2)
para(d, ("{{patient.medications}}", False))
d.add_heading("Follow-up", level=2)
para(d, ("{{patient.follow-up}}", False))
para(d, ("Attending: ", True), ("{{patient.attending}}", False))
d.sections[0].header.paragraphs[0].text = "{{patient.unit}}, room {{patient.room}}"
d.sections[0].footer.paragraphs[0].text = "Made-up example for Pneumatic. Not a real record."
d.save(OUT / "discharge-template.docx")

# ---------- Word: one census with a row per patient ----------
d = Document()
d.add_heading("Discharges today", level=1)
t = d.add_table(rows=2, cols=4)
t.style = "Table Grid"
for i, h in enumerate(["Name", "MRN", "Unit and room", "Follow-up"]):
    t.rows[0].cells[i].text = h
for i, h in enumerate(["{{row.name}}", "{{row.mrn}}", "{{row.unit}} {{row.room}}",
                       "{{row.follow-up}}"]):
    t.rows[1].cells[i].text = h
para(d, ("Made-up example for Pneumatic. Not a real record.", False), size=8)
d.save(OUT / "census-template.docx")

# ---------- PDF: a lab report (text, as report tools print them) ----------
c = canvas.Canvas(str(OUT / "lab-report.pdf"), pagesize=letter)
c.setTitle("Basic metabolic panel")
c.setAuthor("Demo Clinical Laboratory")
c.setFont("Helvetica-Bold", 15)
c.drawString(72, 740, "Demo Clinical Laboratory: Basic metabolic panel")
c.setFont("Helvetica", 10)
y = 710
for label, value in [("Patient", "Example, Alice"), ("MRN", "MRN-000101"),
                     ("Date of birth", "03/14/1958"), ("Collected", "12/21/2026 07:30"),
                     ("Ordering provider", "Dr. Demo Provider")]:
    c.drawString(72, y, f"{label}:")
    c.drawString(200, y, value)
    y -= 16
y -= 14
cols = [72, 200, 270, 350, 470]
c.setFont("Helvetica-Bold", 10)
for x, h in zip(cols, ["Test", "Result", "Units", "Reference range", "Flag"]):
    c.drawString(x, y, h)
c.setFont("Helvetica", 10)
RESULTS = [("Sodium", "139", "mmol/L", "135-145", ""), ("Potassium", "4.1", "mmol/L", "3.5-5.1", ""),
           ("Chloride", "101", "mmol/L", "98-107", ""), ("Glucose", "162", "mg/dL", "70-99", "H"),
           ("Creatinine", "0.9", "mg/dL", "0.6-1.2", "")]
for row in RESULTS:
    y -= 16
    for x, v in zip(cols, row):
        if v:
            c.drawString(x, y, v)
c.setFont("Helvetica-Oblique", 8)
c.drawString(72, 120, "Made-up example for Pneumatic. Not a real result.")
c.save()

# ---------- Word: a letter about the lab results ----------
d = Document()
para(d, ("Dear {{lab.patient}},", False))
para(d, ("Your blood test from {{lab.collected}} is back. ", False),
     ("{{lab.ordering provider}}", True), (" has looked at it. The results:", False))
t = d.add_table(rows=2, cols=4)
t.style = "Table Grid"
for i, h in enumerate(["Test", "Your result", "Usual range", "Note"]):
    t.rows[0].cells[i].text = h
for i, h in enumerate(["{{row.test}}", "{{row.result}} {{row.units}}", "{{row.reference range}}",
                       "{{row.flag}}"]):
    t.rows[1].cells[i].text = h
para(d, ("If you have questions, call the clinic. MRN for your records: {{lab.mrn}}.", False))
para(d, ("Made-up example for Pneumatic. Not a real letter.", False), size=8)
d.save(OUT / "lab-letter-template.docx")

# ---------- PDF: a fillable intake form ----------
c = canvas.Canvas(str(OUT / "intake-form.pdf"), pagesize=letter)
c.setFont("Helvetica-Bold", 14)
c.drawString(72, 740, "Follow-up visit intake (made-up example)")
c.setFont("Helvetica", 10)
form = c.acroForm
y = 700
for label, name in [("Name", "name"), ("MRN", "mrn"), ("Date of birth", "date of birth"),
                    ("Follow-up", "follow-up")]:
    c.drawString(72, y + 4, label)
    form.textfield(name=name, x=180, y=y, width=300, height=18, borderWidth=1)
    y -= 34
c.drawString(72, y + 4, "Medicines reviewed")
form.checkbox(name="medicines reviewed", x=180, y=y, size=14)
c.save()
print("wrote", sorted(p.name for p in OUT.iterdir()))
