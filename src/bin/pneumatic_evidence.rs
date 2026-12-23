//! pneumatic-evidence: validation evidence from test runs.
//!
//! ```text
//! pneumatic-evidence matrix  --requirements reqs.csv --run test-results/results.json
//! pneumatic-evidence package --results test-results --requirements reqs.csv --out evidence
//! pneumatic-evidence verify  evidence --trusted-keys approvers.txt
//! pneumatic-evidence keygen  --name "Dana Reviewer" --out dana.key.json
//! pneumatic-evidence approve evidence/0003-20261217T093000Z --key dana.key.json --role "QA lead" --meaning approved
//! pneumatic-evidence publish ado --run test-results/results.json --org-url https://dev.azure.com/org --project P --plan 7
//! ```
//!
//! See docs/validation-evidence.md.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use pneumatic::evidence::approve::{self, ApproveOptions, TrustedKeys};
use pneumatic::evidence::matrix::{Matrix, Risk, RunInput, load_requirements};
use pneumatic::evidence::package::{self, Level, PackageOptions, VerifyOptions};

const HELP: &str = "pneumatic-evidence: traceability, tamper-evident evidence packages, approvals and publishing.

Usage:
  pneumatic-evidence matrix  --requirements FILE --run FILE [--run FILE...] [options]
      Traceability matrix (traceability.html, .csv, .json).
      --out DIR            where to write (default traceability)
      --fail-on LEVEL      exit 1 when a requirement of this risk or higher has no passing
                           test: high (default), medium, low or none
      --title TEXT         page title

  pneumatic-evidence package --results DIR [options]
      Copy a run's results into a new package in the evidence folder, hash every file,
      link it to the previous package, and zip it.
      --run FILE           run results JSON (default DIR/results.json); repeatable
      --file FILE          another file to include (JUnit, report, SBOM...); repeatable
      --requirements FILE  add a traceability matrix
      --fail-on LEVEL      gate recorded in the manifest (high default; packaging never fails on it)
      --out DIR            the evidence folder (default evidence)
      --name TEXT          a name for the package (release, change number)
      --repo DIR           git checkout whose commit is recorded (default .)
      --finished-at TIME   end time (RFC 3339) when the run file does not have one
      --no-zip             do not write the .zip

  pneumatic-evidence verify PATH [--trusted-keys FILE] [--expect-head SHA256] [--json FILE]
      Re-hash an evidence folder (the whole chain), one package folder, or a package .zip and
      report every changed, missing or added file, broken chain link and bad approval.

  pneumatic-evidence keygen --name NAME --out FILE [--no-protect]
      Make an approver's Ed25519 key. On Windows the private key is encrypted for the current
      Windows account (DPAPI) unless --no-protect. Prints the line for the trusted-keys file.

  pneumatic-evidence approve PACKAGE_DIR --key FILE --role ROLE --meaning MEANING [--comment TEXT]
      Add a signed approval (meaning: reviewed, approved, rejected...) bound to the package's
      manifest hash. The package must verify first.

  pneumatic-evidence publish ado|xray|testrail --run FILE [--run FILE...] [--map FILE] [--dry-run] [options]
      Send results to a test-management system. Case IDs come from requirements such as
      ado:1234, xray:PROJ-12, testrail:C345, and from --map (CSV test,case or JSON/YAML).
      Tokens are read from environment variables only:
        ado       AZURE_DEVOPS_EXT_PAT (or SYSTEM_ACCESSTOKEN in a pipeline)
                  --org-url URL --project NAME --plan ID [--suite ID] [--run-name TEXT] [--build-id ID]
        xray      Cloud: XRAY_CLIENT_ID, XRAY_CLIENT_SECRET  [--xray-url URL]
                  Server/DC: JIRA_TOKEN with --jira-url URL
                  --project KEY or --test-execution KEY [--test-plan KEY] [--summary TEXT]
        testrail  TESTRAIL_USER, TESTRAIL_API_KEY
                  --url URL (--run-id N | --project-id N [--suite-id N]) [--run-name TEXT]
      --dry-run prints the requests (tokens redacted) and sends nothing.

Exit codes: 0 done, 1 a gate or verification failed, 2 could not run.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return;
    }
    match run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("pneumatic-evidence: {e:#}");
            std::process::exit(2);
        }
    }
}

/// Simple option reader: `--flag value`, repeatable flags, switches, positionals.
struct Args {
    items: Vec<String>,
    used: Vec<bool>,
}

impl Args {
    fn new(items: &[String]) -> Self {
        Self {
            items: items.to_vec(),
            used: vec![false; items.len()],
        }
    }
    fn all(&mut self, flag: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.items.len() {
            if self.items[i] == flag {
                let v = self
                    .items
                    .get(i + 1)
                    .filter(|v| !v.starts_with("--"))
                    .ok_or_else(|| anyhow!("{flag} needs a value"))?
                    .clone();
                self.used[i] = true;
                self.used[i + 1] = true;
                out.push(v);
                i += 2;
            } else {
                i += 1;
            }
        }
        Ok(out)
    }
    fn one(&mut self, flag: &str) -> Result<Option<String>> {
        let mut v = self.all(flag)?;
        if v.len() > 1 {
            bail!("{flag} given more than once");
        }
        Ok(v.pop())
    }
    fn req(&mut self, flag: &str) -> Result<String> {
        self.one(flag)?.ok_or_else(|| anyhow!("{flag} is required"))
    }
    #[cfg_attr(not(feature = "publish"), allow(dead_code))]
    fn num(&mut self, flag: &str) -> Result<Option<u64>> {
        self.one(flag)?
            .map(|v| {
                v.parse()
                    .with_context(|| format!("{flag} {v}: not a number"))
            })
            .transpose()
    }
    fn switch(&mut self, flag: &str) -> bool {
        let mut found = false;
        for (i, a) in self.items.iter().enumerate() {
            if a == flag {
                self.used[i] = true;
                found = true;
            }
        }
        found
    }
    /// Unused arguments not starting with `--`.
    fn positionals(&mut self) -> Vec<String> {
        let mut v = Vec::new();
        for (i, a) in self.items.iter().enumerate() {
            if !self.used[i] && !a.starts_with("--") {
                self.used[i] = true;
                v.push(a.clone());
            }
        }
        v
    }
    fn done(&self) -> Result<()> {
        if let Some((a, _)) = self.items.iter().zip(&self.used).find(|(_, u)| !**u) {
            bail!("unknown or misplaced argument {a} (see --help)");
        }
        Ok(())
    }
}

fn gate(v: Option<String>) -> Result<Option<Risk>> {
    match v.as_deref() {
        None => Ok(Some(Risk::High)),
        Some("none" | "off") => Ok(None),
        Some(s) => Risk::parse(s)
            .map(Some)
            .ok_or_else(|| anyhow!("--fail-on {s}: use high, medium, low or none")),
    }
}

fn run(all: &[String]) -> Result<i32> {
    let cmd = all[0].as_str();
    let mut a = Args::new(&all[1..]);
    match cmd {
        "matrix" => {
            let reqs = PathBuf::from(a.req("--requirements")?);
            let runs = a.all("--run")?;
            let out = PathBuf::from(a.one("--out")?.unwrap_or_else(|| "traceability".into()));
            let level = gate(a.one("--fail-on")?)?;
            let title = a.one("--title")?;
            a.done()?;
            if runs.is_empty() {
                bail!("--run FILE is required (the test runner's --json output)");
            }
            let reqs = load_requirements(&reqs)?;
            let inputs = runs
                .iter()
                .map(|r| RunInput::load(&PathBuf::from(r)))
                .collect::<Result<Vec<_>>>()?;
            let m = Matrix::build(&reqs, &inputs, &out);
            let title = title.unwrap_or_else(|| "Traceability matrix".into());
            let files = m.write(&out, &title, level)?;
            println!("{}", m.summary());
            for f in files {
                println!("wrote {}", f.display());
            }
            let failing = m.gate(level);
            if failing.is_empty() {
                return Ok(0);
            }
            eprintln!(
                "gate: {} requirement(s) of {} risk or higher have no passing test:",
                failing.len(),
                level.map(|l| l.label()).unwrap_or("")
            );
            for r in failing {
                eprintln!(
                    "  {} ({}): {}",
                    r.requirement.id,
                    r.status.label(),
                    r.requirement.title
                );
            }
            Ok(1)
        }
        "package" => {
            let opts = PackageOptions {
                results_dir: a.one("--results")?.map(PathBuf::from),
                runs: a.all("--run")?.into_iter().map(PathBuf::from).collect(),
                files: a.all("--file")?.into_iter().map(PathBuf::from).collect(),
                requirements: a.one("--requirements")?.map(PathBuf::from),
                gate: gate(a.one("--fail-on")?)?,
                out: PathBuf::from(a.one("--out")?.unwrap_or_else(|| "evidence".into())),
                name: a.one("--name")?,
                repo: a.one("--repo")?.map(PathBuf::from),
                finished_at: a.one("--finished-at")?,
                zip: !a.switch("--no-zip"),
            };
            a.done()?;
            let c = package::create(&opts)?;
            for w in &c.warnings {
                eprintln!("warning: {w}");
            }
            println!(
                "package {} (sequence {}): {} file(s)",
                c.manifest.package_id,
                c.manifest.sequence,
                c.manifest.files.len()
            );
            println!("folder   {}", c.dir.display());
            if let Some(z) = &c.zip {
                println!("zip      {}", z.display());
            }
            println!("manifest SHA-256 {}", c.manifest_sha256);
            println!(
                "record this hash outside the evidence folder (CI log, change record) as the chain head"
            );
            if let Some(m) = &c.matrix {
                println!("{}", m.summary());
                let f = m.gate(opts.gate);
                if !f.is_empty() {
                    let ids: Vec<&str> = f.iter().map(|r| r.requirement.id.as_str()).collect();
                    println!("gate: no passing test for {}", ids.join(", "));
                }
            }
            Ok(0)
        }
        "verify" => {
            let trusted = a
                .one("--trusted-keys")?
                .map(|p| TrustedKeys::load(&PathBuf::from(p)))
                .transpose()?;
            let expect_head = a.one("--expect-head")?;
            let json = a.one("--json")?;
            let pos = a.positionals();
            a.done()?;
            let [path] = pos.as_slice() else {
                bail!("verify takes one path: an evidence folder, a package folder or a .zip");
            };
            let r = package::verify(
                &PathBuf::from(path),
                &VerifyOptions {
                    trusted,
                    expect_head,
                },
            )?;
            for p in &r.packages {
                let signed: Vec<String> = p
                    .approvals
                    .iter()
                    .map(|x| {
                        format!(
                            "{} by {} ({}) {}{}",
                            x.meaning,
                            x.name,
                            x.role,
                            x.timestamp,
                            if x.signature_valid { "" } else { " INVALID" }
                        )
                    })
                    .collect();
                println!(
                    "{} (sequence {}): {} file(s){}",
                    p.package_id,
                    p.sequence,
                    p.files,
                    if signed.is_empty() {
                        String::new()
                    } else {
                        format!("; {}", signed.join("; "))
                    }
                );
            }
            for f in &r.findings {
                if f.level == Level::Error {
                    eprintln!("{f}");
                } else {
                    println!("{f}");
                }
            }
            if let Some((id, h)) = &r.head {
                println!("head {id} manifest SHA-256 {h}");
            }
            if let Some(j) = json {
                std::fs::write(&j, serde_json::to_string_pretty(&r)?)
                    .with_context(|| format!("writing {j}"))?;
            }
            if r.ok() {
                println!("verified: no problems");
                Ok(0)
            } else {
                eprintln!("{} problem(s)", r.errors());
                Ok(1)
            }
        }
        "keygen" => {
            let name = a.req("--name")?;
            let out = PathBuf::from(a.req("--out")?);
            let no_protect = a.switch("--no-protect");
            a.done()?;
            let (k, sk) = approve::generate(&name)?;
            let protect = cfg!(windows) && !no_protect;
            if !cfg!(windows) && !no_protect {
                bail!(
                    "key encryption (DPAPI) needs Windows: pass --no-protect and keep the file readable only by its owner"
                );
            }
            k.save(&sk, &out, protect)?;
            println!("wrote {} (key id {})", out.display(), k.key_id);
            println!(
                "{}",
                if protect {
                    "the private key is encrypted for this Windows account on this machine"
                } else {
                    "the private key is NOT encrypted: keep the file where only its owner can read it"
                }
            );
            println!("add this line to the trusted-keys file (under change control):");
            println!("{}", k.trusted_line());
            Ok(0)
        }
        "approve" => {
            let opts = ApproveOptions {
                key: PathBuf::from(a.req("--key")?),
                role: a.req("--role")?,
                meaning: a.req("--meaning")?,
                comment: a.one("--comment")?.unwrap_or_default(),
                name: a.one("--name")?,
            };
            let pos = a.positionals();
            a.done()?;
            let [dir] = pos.as_slice() else {
                bail!("approve takes one package folder");
            };
            let r = approve::approve(&PathBuf::from(dir), &opts)?;
            println!(
                "{} by {} ({}) at {} for package {} (manifest SHA-256 {})",
                r.meaning, r.name, r.role, r.timestamp, r.package_id, r.manifest_sha256
            );
            Ok(0)
        }
        "publish" => {
            let sys = all.get(1).filter(|s| !s.starts_with("--")).ok_or_else(|| {
                anyhow!("publish needs a system first: publish ado|xray|testrail ...")
            })?;
            publish(sys, &mut Args::new(&all[2..]))
        }
        other => bail!("unknown command {other} (see --help)"),
    }
}

#[cfg(not(feature = "publish"))]
fn publish(_: &str, _: &mut Args) -> Result<i32> {
    bail!("this build has no publishers: build with --features publish")
}

#[cfg(feature = "publish")]
fn publish(sys: &str, a: &mut Args) -> Result<i32> {
    use pneumatic::evidence::System;
    use pneumatic::evidence::publish::{
        CaseMap, Client, Credentials, RunInfo, Summary, ado, collect, testrail, xray,
    };

    let system = System::parse(sys).ok_or_else(|| anyhow!("unknown system {sys}"))?;
    let runs = a.all("--run")?;
    if runs.is_empty() {
        bail!("--run FILE is required");
    }
    let map = a
        .one("--map")?
        .map(|p| CaseMap::load(&PathBuf::from(p)))
        .transpose()?
        .unwrap_or_default();
    let dry = a.switch("--dry-run");
    let runs = runs
        .iter()
        .map(|r| pneumatic::evidence::load_run(&PathBuf::from(r)))
        .collect::<Result<Vec<_>>>()?;
    let (cases, unmapped) = collect(&runs, &map, system);
    let info = RunInfo::of(&runs);
    let mut client = if dry {
        Client::dry_run()
    } else {
        Client::real()?
    };
    let missing = |what: &str| -> anyhow::Error {
        anyhow!("not set: {what} (tokens are read from environment variables only)")
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let placeholder = || pneumatic::evidence::publish::Auth::Bearer("(not set)".into());
    let summary: Summary = match system {
        System::Ado => {
            let opts = ado::AdoOptions {
                org_url: a.req("--org-url")?,
                project: a.req("--project")?,
                plan_id: a
                    .num("--plan")?
                    .ok_or_else(|| anyhow!("--plan is required"))?,
                suite_id: a.num("--suite")?,
                run_name: a.one("--run-name")?,
                build_id: a
                    .one("--build-id")?
                    .or_else(|| std::env::var("BUILD_BUILDID").ok()),
            };
            a.done()?;
            let auth = match Credentials::ado() {
                Some(x) => x,
                None if dry => placeholder(),
                None => return Err(missing("AZURE_DEVOPS_EXT_PAT (or SYSTEM_ACCESSTOKEN)")),
            };
            rt.block_on(ado::publish(&mut client, &auth, &opts, &cases, &info))?
        }
        System::Xray => {
            let jira = a.one("--jira-url")?;
            let xurl = a.one("--xray-url")?;
            let opts = xray::XrayOptions {
                project: a.one("--project")?,
                test_plan: a.one("--test-plan")?,
                test_execution: a.one("--test-execution")?,
                summary: a.one("--summary")?,
            };
            a.done()?;
            let target = match jira {
                Some(j) => xray::Target::Server {
                    jira_url: j,
                    auth: match Credentials::xray_server() {
                        Some(x) => x,
                        None if dry => placeholder(),
                        None => return Err(missing("JIRA_TOKEN")),
                    },
                },
                None => {
                    let (id, secret) = match Credentials::xray_cloud() {
                        Some(x) => x,
                        None if dry => ("(not set)".into(), "(not set)".into()),
                        None => return Err(missing("XRAY_CLIENT_ID and XRAY_CLIENT_SECRET")),
                    };
                    xray::Target::Cloud {
                        base_url: xurl.unwrap_or_else(|| xray::CLOUD_URL.into()),
                        client_id: id,
                        client_secret: secret,
                    }
                }
            };
            rt.block_on(xray::publish(&mut client, &target, &opts, &cases, &info))?
        }
        System::Testrail => {
            let opts = testrail::TestRailOptions {
                url: a.req("--url")?,
                run_id: a.num("--run-id")?,
                project_id: a.num("--project-id")?,
                suite_id: a.num("--suite-id")?,
                run_name: a.one("--run-name")?,
            };
            a.done()?;
            let auth = match Credentials::testrail() {
                Some(x) => x,
                None if dry => placeholder(),
                None => return Err(missing("TESTRAIL_USER and TESTRAIL_API_KEY")),
            };
            rt.block_on(testrail::publish(&mut client, &auth, &opts, &cases, &info))?
        }
    };
    if dry {
        print!("{}", client.log);
        println!("(dry run: nothing was sent)");
    }
    for l in &summary.lines {
        println!("{l}");
    }
    for l in &summary.not_published {
        eprintln!("not published: {l}");
    }
    if !unmapped.is_empty() {
        eprintln!(
            "{} test(s) have no {} case ID: {}",
            unmapped.len(),
            system.prefix(),
            unmapped.join(", ")
        );
    }
    Ok(0)
}
