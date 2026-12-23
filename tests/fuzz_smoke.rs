//! Runs every fuzz target (`pneumatic::fuzzing`) on stable, as part of `cargo test`: first the
//! seed inputs, then mutations of them from a fixed random seed. Much shorter than a real
//! cargo-fuzz run (see `fuzz/README.md`), but it catches a panic a change brings in, on every
//! build, without nightly.
//!
//! `PNEUMATIC_FUZZ_ITERS=200000 cargo test --release --features monitor --test fuzz_smoke` runs
//! longer; `PNEUMATIC_FUZZ_TARGET=har` runs one target, and `PNEUMATIC_FUZZ_KEEP=1` writes each
//! input to `target/fuzz-smoke/<target>-current.bin` first (for a crash that aborts, like a
//! stack overflow). A failing input is written to `target/fuzz-smoke/<target>-<n>.bin`, ready to replay
//! with `cargo fuzz run <target> <file>`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use pneumatic::fuzzing::TARGETS;

/// Seeds per target: hand-written edge cases, plus the repository's own sample files.
fn seeds(target: &str) -> Vec<Vec<u8>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let file = |p: &str| std::fs::read(root.join(p)).unwrap_or_default();
    let mut v: Vec<Vec<u8>> = match target {
        "webdriver_request" => vec![
            b"POST /session HTTP/1.1\r\nHost: 127.0.0.1:4444\r\nContent-Type: application/json\r\nContent-Length: 47\r\n\r\n{\"capabilities\":{\"alwaysMatch\":{\"browserName\":\"chrome\"}}}".to_vec(),
            b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec(),
            b"POST /session/abc/url HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"url\r\n0\r\n\r\n".to_vec(),
            b"DELETE /session/abc HTTP/1.1\r\nHost: evil.example\r\nConnection: keep-alive\r\n\r\n".to_vec(),
            b"POST / HTTP/1.1\r\nContent-Length: 18446744073709551616\r\n\r\n".to_vec(),
        ],
        "webdriver_route" => vec![
            b"POST\x01/session/1/element/2/click".to_vec(),
            b"GET\x01/session/%41%zz%/element/%E2%82%AC/attribute/a%2Fb".to_vec(),
            b"POST\x01/session/1/execute/sync".to_vec(),
        ],
        "webdriver_capabilities" => vec![
            br#"{"capabilities":{"alwaysMatch":{"browserName":"MicrosoftEdge","goog:chromeOptions":{"args":["--headless"]}},"firstMatch":[{},{"browserName":"chrome"}]}}"#.to_vec(),
            br#"{"capabilities":{"alwaysMatch":{"pneumatic:options":{"actionTimeout":-1,"channel":"msedge-canary"},"timeouts":{"implicit":1e300}}}}"#.to_vec(),
            br#"{"desiredCapabilities":{"browserName":null},"capabilities":[]}"#.to_vec(),
        ],
        "har" => vec![
            br#"{"log":{"version":"1.2","pages":[{"id":"p1","startedDateTime":"2026-12-16T10:00:00.000Z","title":"Home"}],"entries":[{"pageref":"p1","startedDateTime":"2026-12-16T10:00:00.100+01:00","time":12.5,"request":{"method":"GET","url":"https://app.test/?mrn=123","headers":[{"name":"Cookie","value":"a=b"}]},"response":{"status":200,"headers":[{"name":"Set-Cookie","value":"sid=x; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=-1"}],"content":{"mimeType":"text/html","text":"<html></html>"}},"_resourceType":"document"}]}}"#.to_vec(),
            b"sid=1; Domain=.app.test; Expires=Wed, 21 Oct 2015 07:28:00 GMT".to_vec(),
            b"2026-13-45T99:99:99.999999999Z".to_vec(),
        ],
        "codegen_convert" => vec![
            file("tests/fixtures/convert/fixture_search.side"),
            file("tests/fixtures/convert/fixture_search.spec.ts"),
            file("tests/fixtures/convert/test_fixture_search_codegen.py"),
            br#"{"url":"http://a.test","tests":[{"name":"t","commands":[{"command":"open","target":"/\"};panic!();//","value":""},{"command":"type","target":"id=pw","value":"${PASSWORD}"}]},{"name":"t","commands":[]}]}"#.to_vec(),
        ],
        "selector" => vec![
            b"iframe#editor >> enter-frame >> role=button[name=\"Save\"]\x01https://app.test/x".to_vec(),
            b"ocr=\"Total\" >> nth=-1\x01http://127.0.0.1:8099/".to_vec(),
            b"re:^https://[a-z]+\\.test/(\x01https://a.test/".to_vec(),
            b"**/api/{a,b}/*.json\x01http://x.test/api/a/1.json".to_vec(),
            b"https://*.app.test:8443, localhost, [::1]:*\x01*.test".to_vec(),
            b"text=\"a >> b\" >> xpath=//div[contains(., '>>')]\x01".to_vec(),
        ],
        "data_formats" => vec![
            b"date:MM/DD/YYYY\x0102/30/2026".to_vec(),
            b"currency:$:2\x01-$1,234.567".to_vec(),
            b"phone:(###) ###-####\x01(555) 0100-1234".to_vec(),
            b"regex:^(a+)+$\x01aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!".to_vec(),
            b"decimal:99999999999\x011e400".to_vec(),
            b"mask:AA-####\x01P1d 10m 3s".to_vec(),
            file("tests/fixtures/data/rules.json"),
        ],
        "monitor_config" => vec![
            file("examples/monitor/checks.yaml"),
            b"checks:\n  - name: a\n    http: {url: \"https://${env:HOST}/\", timeout: 99999999999s}\n  - &x {name: b}\n  - *x\n".to_vec(),
        ],
        "office_text" => {
            let mut v = Vec::new();
            // the first byte picks the kind: csv, text, md, json, hl7, xml, html
            let files: &[(u8, &str)] = &[
                (2, "test-scripts/office/handoff-template.md"),
                (2, "test-scripts/office/results-note-template.md"),
                (1, "test-scripts/office/shift-notes.txt"),
                (3, "test-scripts/office/patient-bundle.json"),
                (3, "test-scripts/office/referral-template.json"),
                (4, "test-scripts/office/lab-result.hl7"),
                (5, "test-scripts/office/discharge-summary.xml"),
                (5, "test-scripts/office/unit-orders.xml"),
                (6, "test-scripts/office/census.html"),
            ];
            for (k, f) in files {
                let mut b = vec![*k];
                b.extend(file(f));
                v.push(b);
            }
            for (k, t) in [
                (0u8, &b"Name,MRN,\"Dose, mg\"\r\n\"Ex\"\"a\",007,1.5\r\n,,\n"[..]),
                (0, b"a;b;c\n1;2\n\"open"),
                (1, b"Patient: {{name}}\nMRN:\t{{mrn}}\n{{ }} {{a{{b}}"),
                (2, b"| a | b |\n|---|:-:|\n| {{row.a}} | `x|y` \\| z |\n# {{name}}\n> q"),
                (3, br#"{"resourceType":"Patient","name":[{"family":"{{name}}","given":["A"]}],"birthDate":"{{date}}","x":[[[{}]]]}"#),
                (3, br#"{"a":"\u00e9{{name}}\\","b":{{mrn}}}"#),
                (4, b"MSH|^~\\&|A|B|||20261222||ORU^R01|1|P|2.5\rPID|1||{{mrn}}^^^H||{{name}}^Z\rOBX|1|NM|K^Potassium||4.1|mmol/L\r"),
                (4, b"MSH|\rPID"),
                (5, b"<?xml version=\"1.0\"?><ClinicalDocument xmlns=\"urn:hl7-org:v3\"><recordTarget><patientRole><patient><name><given>{{name}}</given></name></patient></patientRole></recordTarget></ClinicalDocument>"),
                (5, b"<a><b x=\"{{name}}\">{{mrn}}</b><b>2</b><![CDATA[{{date}}]]></a>"),
                (6, b"<table><tr><th>A<td>1<tr><td>{{name}}</table><dl><dt>K<dd>4</dl><script>{{x}}</script>"),
            ] {
                let mut b = vec![k];
                b.extend_from_slice(t);
                v.push(b);
            }
            v
        }
        "office_docx" => [
            "test-scripts/office/discharge-template.docx",
            "test-scripts/office/census-template.docx",
            "test-scripts/office/lab-letter-template.docx",
        ]
        .iter()
        .filter_map(|f| zip_part(&file(f), "word/document.xml"))
        .chain([
            br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{{na</w:t></w:r><w:r><w:t xml:space="preserve">me}} a</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>{{row.a}}</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{row.b}}</w:t><w:br/><w:tab/></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#.to_vec(),
        ])
        .collect(),
        "office_xlsx" => {
            let mut v: Vec<Vec<u8>> = ["test-scripts/office/patients-today.xlsx"]
                .iter()
                .map(|f| {
                    let b = file(f);
                    let mut out = zip_part(&b, "xl/worksheets/sheet1.xml").unwrap_or_default();
                    out.push(1);
                    out.extend(zip_part(&b, "xl/sharedStrings.xml").unwrap_or_default());
                    out.push(1);
                    out.extend(zip_part(&b, "xl/styles.xml").unwrap_or_default());
                    out
                })
                .collect();
            v.push(
                [
                    &br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>{{name}}</t></is></c></row><row r="3"><c r="C3" s="1"><v>46000.5</v></c><c r="D3" t="b"><v>1</v></c><c r="E3" t="e"><v>#DIV/0!</v></c><c r="F3"><f>A1+1</f><v>2</v></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B2"/></mergeCells></worksheet>"#[..],
                    b"\x01",
                    br#"<sst><si><t>Name</t></si><si><r><t>Ri</t></r><r><t>ch</t></r></si></sst>"#,
                    b"\x01",
                    br#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="[$-409]mmm d, yyyy h:mm AM/PM;@"/></numFmts><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellXfs></styleSheet>"#,
                ]
                .concat(),
            );
            v
        }
        "office_number_format" => [
            "0.00\x011234.5",
            "#,##0.00_);[Red](#,##0.00)\x01-5",
            "yyyy-mm-dd hh:mm:ss.000\x0146000.123456",
            "[h]:mm:ss\x0136.5",
            "# ?/?\x010.3333",
            "0.00E+00\x011e-10",
            "\"$\"#,##0;\"neg\";\"zero\";@\x010",
            "[$\u{20ac}-x-sysdate]dddd, mmmm d, yyyy\x012958465",
            "mm/dd/yy;@\x01-1",
            "General\x0199999999999999999999",
        ]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect(),
        "office_pdf" => vec![
            file("test-scripts/office/lab-report.pdf"),
            file("test-scripts/office/intake-form.pdf"),
        ],
        "office_package" => vec![
            file("test-scripts/office/patients-today.xlsx"),
            file("test-scripts/office/discharge-template.docx"),
        ],
        _ => Vec::new(),
    };
    v.retain(|s| !s.is_empty());
    v.push(Vec::new());
    v
}

/// One part of a .docx or .xlsx, for seeds.
fn zip_part(zip_bytes: &[u8], name: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).ok()?;
    let mut f = z.by_name(name).ok()?;
    let mut out = Vec::new();
    f.read_to_end(&mut out).ok()?;
    Some(out)
}

/// xorshift64*: fixed seed, so a failure repeats.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

const TOKENS: &[&[u8]] = &[
    b"\x01",
    b"{{",
    b"}}",
    b"<",
    b"</",
    b"/>",
    b"&amp;",
    b"&#0;",
    b"&#x1F600;",
    b"]]>",
    b"<!DOCTYPE a [<!ENTITY e \"x\">]>",
    b"|",
    b"^",
    b"~",
    b"\r",
    b"MSH|^~\\&|",
    b"\"resourceType\":",
    b"<td>",
    b"<tr>",
    b"|---|",
    b"<c r=\"A1\" t=\"s\"><v>99</v></c>",
    b"<w:p><w:r><w:t>",
    b">>",
    b"%",
    b"%00",
    b"%ff",
    b"\"",
    b"\\",
    b"{",
    b"}",
    b"[",
    b"]",
    b"\r\n",
    b"\r\n\r\n",
    b"-1",
    b"0",
    b"18446744073709551615",
    b"NaN",
    b"1e308",
    b"null",
    b"\xe2\x82\xac",
    b"\xf0\x9f\x98\x80",
    b"\xff",
    b"Content-Length: ",
    b"Transfer-Encoding: chunked\r\n",
    b"ocr=",
    b"enter-frame",
    b"re:",
    b"*",
    b"**",
    b"?",
    b"(",
    b"$",
    b":",
    b"//",
    b"${env:X}",
];

fn mutate(rng: &mut Rng, input: &[u8], pool: &[Vec<u8>]) -> Vec<u8> {
    let mut v = input.to_vec();
    for _ in 0..=rng.below(4) {
        let len = v.len();
        match rng.below(7) {
            0 if len > 0 => {
                let i = rng.below(len);
                v[i] ^= 1 << rng.below(8);
            }
            1 => {
                let i = rng.below(len + 1);
                v.insert(i, rng.next() as u8);
            }
            2 if len > 0 => {
                let a = rng.below(len);
                let b = (a + 1 + rng.below(16)).min(len);
                v.drain(a..b);
            }
            3 if len > 0 => {
                let a = rng.below(len);
                let b = (a + 1 + rng.below(64)).min(len);
                let chunk = v[a..b].to_vec();
                let at = rng.below(v.len() + 1);
                v.splice(at..at, chunk);
            }
            4 => {
                let t = TOKENS[rng.below(TOKENS.len())];
                let at = rng.below(len + 1);
                v.splice(at..at, t.iter().copied());
            }
            5 if !pool.is_empty() => {
                let other = &pool[rng.below(pool.len())];
                let cut = rng.below(len + 1);
                let from = rng.below(other.len() + 1);
                v.truncate(cut);
                v.extend_from_slice(&other[from..]);
            }
            _ => v.truncate(rng.below(len + 1)),
        }
    }
    v.truncate(1 << 16);
    v
}

fn save(target: &str, n: usize, input: &[u8]) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/fuzz-smoke");
    let _ = std::fs::create_dir_all(&dir);
    let p = if n == usize::MAX {
        dir.join(format!("{target}-current.bin"))
    } else {
        dir.join(format!("{target}-{n}.bin"))
    };
    let _ = std::fs::write(&p, input);
    p
}

/// `PNEUMATIC_FUZZ_SEED_DIR=fuzz/corpus cargo test --features monitor --test fuzz_smoke
/// write_seed_corpus`: write the seeds as cargo-fuzz's starting corpus, one folder per target.
#[test]
fn write_seed_corpus() {
    let Some(dir) = std::env::var_os("PNEUMATIC_FUZZ_SEED_DIR") else {
        return;
    };
    for (name, _) in TARGETS {
        let d = Path::new(&dir).join(name);
        std::fs::create_dir_all(&d).unwrap();
        for (i, s) in seeds(name).iter().enumerate() {
            std::fs::write(d.join(format!("seed-{i}")), s).unwrap();
        }
    }
}

#[test]
fn fuzz_targets_survive_seeds_and_mutations() {
    let iters: usize = std::env::var("PNEUMATIC_FUZZ_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3000);
    // panics are caught and reported below; keep their messages out of the test output
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let only = std::env::var("PNEUMATIC_FUZZ_TARGET").ok();
    // PNEUMATIC_FUZZ_KEEP=1: write each input to `<target>-current.bin` before running it
    let keep_current = std::env::var_os("PNEUMATIC_FUZZ_KEEP").is_some();
    let mut failures = Vec::new();
    for (name, run) in TARGETS {
        if only.as_deref().is_some_and(|o| o != *name) {
            continue;
        }
        let seeds = seeds(name);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ name.len() as u64);
        let mut inputs: Vec<Vec<u8>> = seeds.clone();
        for _ in 0..iters {
            let base = &seeds[rng.below(seeds.len())];
            inputs.push(mutate(&mut rng, base, &seeds));
        }
        for (n, input) in inputs.iter().enumerate() {
            if keep_current {
                // a stack overflow aborts the process: this file is then the culprit
                save(name, usize::MAX, input);
            }
            if let Err(p) = catch_unwind(AssertUnwindSafe(|| run(input))) {
                let msg = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                let file = save(name, n, input);
                failures.push(format!(
                    "{name}: panicked on {} ({}): {msg}",
                    file.display(),
                    String::from_utf8_lossy(&input[..input.len().min(200)]).escape_debug()
                ));
                break;
            }
        }
        println!("{name}: {} inputs", inputs.len());
    }
    std::panic::set_hook(hook);
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
