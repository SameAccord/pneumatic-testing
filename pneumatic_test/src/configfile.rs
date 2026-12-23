//! `pneumatic.toml`: runner options in a file instead of a long command line, and projects.
//!
//! Every top-level key is a runner option without its `--` (`workers = 4`, `base-url = "..."`;
//! `base_url` works too). `true` turns a switch on, a list repeats the option (`tag = ["smoke",
//! "ward"]`) or, for `scans`, joins it. Each `[[project]]` runs the whole suite once more with its
//! own options on top (another browser, another role, another base URL):
//!
//! ```toml
//! base-url = "http://127.0.0.1:8099"
//! workers = 4
//! retries = 1
//! trace = "retain-on-failure"
//!
//! [[project]]
//! name = "edge-nurse"
//! browser = "msedge"
//! role = "nurse"          # signs in once with Runner::role("nurse", ...), reused by every test
//!
//! [[project]]
//! name = "firefox"
//! browser = "firefox"
//! grep = "@smoke"
//! ```
//!
//! Order of precedence: the file, then the project, then the command line. Found at
//! `--config PATH`, `PNEUMATIC_CONFIG`, or `pneumatic.toml` in the current folder or the
//! package folder (`CARGO_MANIFEST_DIR`); `--config none` ignores it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

/// What a config file holds, as runner arguments.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileConfig {
    pub path: Option<PathBuf>,
    /// top-level options as `--flag value` arguments
    pub args: Vec<String>,
    pub projects: Vec<ProjectSpec>,
}

/// One `[[project]]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectSpec {
    pub name: String,
    /// the sign-in role its tests use unless a test names its own
    pub role: Option<String>,
    pub args: Vec<String>,
}

/// Options that take no value: `true` adds the flag, `false` leaves it out.
const SWITCHES: &[&str] = &[
    "headed",
    "update-snapshots",
    "no-sandbox",
    "quiet",
    "exact",
    "list",
    "sql-allow-writes",
    "smtp-allow-remote",
];

/// The `--config` value on the command line, if any.
pub fn config_arg(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--config" {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix("--config=") {
            return Some(v.to_string());
        }
    }
    None
}

/// Find the config file: `--config`, `PNEUMATIC_CONFIG`, then `pneumatic.toml` here or in the
/// package folder. `None` when there is none (or `--config none`).
pub fn locate(cli: &[String]) -> Result<Option<PathBuf>> {
    let explicit = config_arg(cli).or_else(|| {
        std::env::var("PNEUMATIC_CONFIG")
            .ok()
            .filter(|s| !s.is_empty())
    });
    if let Some(p) = explicit {
        if matches!(p.as_str(), "none" | "off") {
            return Ok(None);
        }
        let p = PathBuf::from(p);
        if !p.is_file() {
            bail!("config file {} not found", p.display());
        }
        return Ok(Some(p));
    }
    let mut places = vec![PathBuf::from("pneumatic.toml")];
    if let Ok(d) = std::env::var("CARGO_MANIFEST_DIR") {
        places.push(Path::new(&d).join("pneumatic.toml"));
    }
    Ok(places.into_iter().find(|p| p.is_file()))
}

/// Read and translate a config file.
pub fn load(path: &Path) -> Result<FileConfig> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut c = parse(&text).with_context(|| format!("in {}", path.display()))?;
    c.path = Some(path.to_path_buf());
    Ok(c)
}

/// Translate config text (TOML) into runner arguments.
pub fn parse(text: &str) -> Result<FileConfig> {
    let table: toml::Table = text.parse().map_err(|e| anyhow!("{e}"))?;
    let mut out = FileConfig::default();
    for (key, value) in &table {
        match key.as_str() {
            "project" | "projects" => {
                let list = value
                    .as_array()
                    .ok_or_else(|| anyhow!("`{key}` must be a list of tables: [[project]]"))?;
                for (i, p) in list.iter().enumerate() {
                    let t = p
                        .as_table()
                        .ok_or_else(|| anyhow!("project {} is not a table", i + 1))?;
                    out.projects.push(project(t, i)?);
                }
            }
            "config" => bail!("`config` cannot be set inside a config file"),
            _ => push_option(&mut out.args, key, value)?,
        }
    }
    let mut seen = std::collections::HashSet::new();
    for p in &out.projects {
        if !seen.insert(p.name.as_str()) {
            bail!("two projects are named {:?}", p.name);
        }
    }
    Ok(out)
}

fn project(t: &toml::Table, i: usize) -> Result<ProjectSpec> {
    let mut p = ProjectSpec::default();
    for (key, value) in t {
        match key.as_str() {
            "name" => {
                p.name = value
                    .as_str()
                    .ok_or_else(|| anyhow!("project name must be text"))?
                    .trim()
                    .to_string()
            }
            "role" => {
                p.role = Some(
                    value
                        .as_str()
                        .ok_or_else(|| anyhow!("project role must be text"))?
                        .to_string(),
                )
            }
            "project" | "projects" | "config" => {
                bail!("`{key}` cannot be set inside a project")
            }
            _ => push_option(&mut p.args, key, value)
                .with_context(|| format!("in project {}", i + 1))?,
        }
    }
    if p.name.is_empty() {
        bail!("project {} has no name", i + 1);
    }
    Ok(p)
}

fn push_option(args: &mut Vec<String>, key: &str, value: &toml::Value) -> Result<()> {
    let flag = format!("--{}", key.replace('_', "-"));
    let bare = flag.trim_start_matches('-');
    match value {
        toml::Value::Boolean(b) => {
            if SWITCHES.contains(&bare) {
                if *b {
                    args.push(flag);
                }
            } else {
                args.push(flag);
                args.push(if *b { "on" } else { "off" }.into());
            }
        }
        toml::Value::Array(items) => {
            let texts: Vec<String> = items.iter().map(scalar).collect::<Result<_>>()?;
            if bare == "scans" {
                args.push(flag);
                args.push(texts.join(","));
            } else {
                for t in texts {
                    args.push(flag.clone());
                    args.push(t);
                }
            }
        }
        toml::Value::Table(_) => bail!("`{key}` must be a value, not a table"),
        v => {
            args.push(flag);
            args.push(scalar(v)?);
        }
    }
    Ok(())
}

fn scalar(v: &toml::Value) -> Result<String> {
    Ok(match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        other => bail!("unsupported value {}", other.type_str()),
    })
}

/// Drop `--config X` from command-line arguments (the parser has no use for it).
pub fn strip_config_arg(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a == "--config" {
            skip = true;
            continue;
        }
        if a.starts_with("--config=") {
            continue;
        }
        out.push(a.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_options_from_the_file() {
        let c = parse(
            r#"
sql-allow-writes = true
smtp-allow-remote = false
sql-write-server = ["testsql01", "testsql02"]
mail-url = "http://testsql01:8025"
"#,
        )
        .unwrap();
        let cfg = crate::Config::parse_args(&c.args).unwrap();
        assert!(cfg.sql_write.allow_writes);
        assert!(!cfg.smtp_allow_remote);
        assert_eq!(cfg.sql_write.servers, vec!["testsql01", "testsql02"]);
        assert_eq!(cfg.mail_url.as_deref(), Some("http://testsql01:8025"));
        assert_eq!(cfg.sql_env, "PNEUMATIC_MSSQL");
    }

    #[test]
    fn options_become_arguments() {
        let c = parse(
            r#"
workers = 4
base_url = "http://127.0.0.1:8099"
headed = true
quiet = false
memory-aware = false
tag = ["smoke", "ward"]
scans = ["security", "a11y"]
timeout = 12.5
"#,
        )
        .unwrap();
        let a = c.args.join(" ");
        assert!(a.contains("--workers 4"), "{a}");
        assert!(a.contains("--base-url http://127.0.0.1:8099"), "{a}");
        assert!(a.contains("--headed"), "{a}");
        assert!(!a.contains("--quiet"), "{a}");
        assert!(a.contains("--memory-aware off"), "{a}");
        assert!(a.contains("--tag smoke --tag ward"), "{a}");
        assert!(a.contains("--scans security,a11y"), "{a}");
        assert!(a.contains("--timeout 12.5"), "{a}");
    }

    #[test]
    fn projects_are_read() {
        let c = parse(
            r#"
retries = 1
[[project]]
name = "edge-nurse"
browser = "msedge"
role = "nurse"
[[project]]
name = "firefox"
browser = "firefox"
"#,
        )
        .unwrap();
        assert_eq!(c.projects.len(), 2);
        assert_eq!(c.projects[0].role.as_deref(), Some("nurse"));
        assert_eq!(c.projects[0].args, vec!["--browser", "msedge"]);
        assert_eq!(c.projects[1].name, "firefox");
    }

    #[test]
    fn bad_files_say_why() {
        assert!(parse("[[project]]\nbrowser = \"msedge\"").is_err());
        assert!(parse("[[project]]\nname='a'\n[[project]]\nname='a'").is_err());
        assert!(parse("workers = [").is_err());
        assert!(parse("[x]\ny=1").is_err());
    }

    #[test]
    fn config_flag_is_found_and_stripped() {
        let a: Vec<String> = ["--config", "x.toml", "--workers", "2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(config_arg(&a).as_deref(), Some("x.toml"));
        assert_eq!(strip_config_arg(&a), vec!["--workers", "2"]);
        let b = vec!["--config=y.toml".to_string()];
        assert_eq!(config_arg(&b).as_deref(), Some("y.toml"));
        assert!(strip_config_arg(&b).is_empty());
    }
}
