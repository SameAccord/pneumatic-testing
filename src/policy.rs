//! Enterprise browser policies that stop or change automation.
//!
//! Hospitals and other managed sites set Chrome and Edge policies through Group Policy, Intune
//! or `/etc/opt/*/policies`. A few of them stop Pneumatic outright (it drives the browser over
//! the DevTools protocol), and some change what a test sees. [`check`] reads them and says, for
//! each one, what it does to a test run and what an administrator should set instead.
//! [`crate::Driver::launch`] calls [`explain_launch_failure`] when a browser does not come up,
//! so the error names the policy instead of only "timed out".
//!
//! Where policies are read from:
//!
//! - **Windows:** `HKEY_LOCAL_MACHINE` and `HKEY_CURRENT_USER`, under
//!   `SOFTWARE\Policies\Google\Chrome`, `SOFTWARE\Policies\Microsoft\Edge` and
//!   `SOFTWARE\Policies\Chromium` (and their `Recommended` subkeys). List policies are subkeys
//!   with values `1`, `2`, ... A machine (HKLM) policy wins over a user (HKCU) policy of the same
//!   name, and a mandatory one over a recommended one.
//! - **Linux:** the JSON files in `/etc/opt/chrome/policies/{managed,recommended}`,
//!   `/etc/opt/edge/policies/{managed,recommended}` and `/etc/chromium/policies/...`.
//! - **macOS:** not read (managed preferences are binary plists); open `chrome://policy`.
//!
//! Policies pushed from the cloud (Chrome Browser Cloud Management, Edge management service)
//! are not in the registry or those folders. `chrome://policy` and `edge://policy` show every
//! policy the browser applies and where it came from; they are the final word.
//!
//! Policy references (checked Dec 17, 2026):
//! - Chrome: <https://chromeenterprise.google/policies/> and the policy definitions in Chromium,
//!   `components/policy/resources/templates/policy_definitions/` (for example
//!   `Miscellaneous/RemoteDebuggingAllowed.yaml`, `DeveloperToolsAvailability.yaml`,
//!   `HeadlessMode.yaml`).
//! - Edge: <https://learn.microsoft.com/deployedge/microsoft-edge-browser-policies/remotedebuggingallowed>,
//!   `.../developertoolsavailability`, `.../headlessmodeenabled`, `.../authserverallowlist`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::channel::Channel;

/// Whose policies: each browser reads its own registry key or folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Vendor {
    Chrome,
    Edge,
    Chromium,
}

impl Vendor {
    pub const ALL: [Vendor; 3] = [Vendor::Chrome, Vendor::Edge, Vendor::Chromium];

    pub fn name(self) -> &'static str {
        match self {
            Vendor::Chrome => "Google Chrome",
            Vendor::Edge => "Microsoft Edge",
            Vendor::Chromium => "Chromium",
        }
    }

    /// The registry key under HKLM and HKCU.
    pub fn registry_key(self) -> &'static str {
        match self {
            Vendor::Chrome => r"SOFTWARE\Policies\Google\Chrome",
            Vendor::Edge => r"SOFTWARE\Policies\Microsoft\Edge",
            Vendor::Chromium => r"SOFTWARE\Policies\Chromium",
        }
    }

    /// The Linux policy folder (with `managed/` and `recommended/` inside).
    pub fn linux_dir(self) -> &'static str {
        match self {
            Vendor::Chrome => "/etc/opt/chrome/policies",
            Vendor::Edge => "/etc/opt/edge/policies",
            Vendor::Chromium => "/etc/chromium/policies",
        }
    }

    /// The page that lists the policies the browser applies.
    pub fn policy_page(self) -> &'static str {
        match self {
            Vendor::Edge => "edge://policy",
            _ => "chrome://policy",
        }
    }

    /// Where the setting is in the Group Policy editor.
    fn gpo_path(self) -> &'static str {
        match self {
            Vendor::Chrome => "Administrative Templates > Google > Google Chrome",
            Vendor::Edge => "Administrative Templates > Microsoft Edge",
            Vendor::Chromium => "Administrative Templates > Chromium",
        }
    }

    /// Whose policies a channel reads. Playwright's Chromium and the headless shell are
    /// Chromium builds; which key a given build reads depends on its branding, so both the
    /// Chromium and the Chrome keys are checked for them.
    pub fn for_channel(c: Channel) -> Vec<Vendor> {
        match c {
            Channel::Chrome | Channel::ChromeBeta | Channel::ChromeDev | Channel::ChromeCanary => {
                vec![Vendor::Chrome]
            }
            Channel::Msedge | Channel::MsedgeBeta | Channel::MsedgeDev | Channel::MsedgeCanary => {
                vec![Vendor::Edge]
            }
            Channel::Chromium | Channel::HeadlessShell => vec![Vendor::Chromium, Vendor::Chrome],
            // not a Chromium build: no browser policies apply
            Channel::Lightpanda => Vec::new(),
        }
    }

    /// Whose policies a browser binary reads, guessed from its path.
    pub fn for_executable(exe: &Path) -> Vec<Vendor> {
        if let Some(c) = crate::channel::guess_channel(exe) {
            return Vendor::for_channel(c);
        }
        let p = exe.to_string_lossy().to_lowercase();
        if p.contains("msedge") || p.contains("microsoft-edge") || p.contains("\\edge\\") {
            vec![Vendor::Edge]
        } else if p.contains("google") || p.contains("chrome.exe") || p.ends_with("google-chrome") {
            vec![Vendor::Chrome]
        } else {
            vec![Vendor::Chromium, Vendor::Chrome]
        }
    }
}

/// A policy value as the registry or a JSON file holds it. Booleans are DWORD 0/1 in the
/// registry; [`PolicyValue::as_bool`] reads both.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PolicyValue {
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<String>),
}

impl PolicyValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            PolicyValue::Bool(b) => Some(*b),
            PolicyValue::Int(n) => Some(*n != 0),
            PolicyValue::Str(s) => match s.trim() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            },
            PolicyValue::List(_) => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            PolicyValue::Int(n) => Some(*n),
            PolicyValue::Bool(b) => Some(i64::from(*b)),
            PolicyValue::Str(s) => s.trim().parse().ok(),
            PolicyValue::List(_) => None,
        }
    }

    /// Entries of a list policy. A string is split on commas (the auth allowlists are
    /// comma-separated strings).
    pub fn as_list(&self) -> Vec<String> {
        match self {
            PolicyValue::List(v) => v.clone(),
            PolicyValue::Str(s) => s
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn display(&self) -> String {
        match self {
            PolicyValue::Bool(b) => b.to_string(),
            PolicyValue::Int(n) => n.to_string(),
            PolicyValue::Str(s) => format!("\"{s}\""),
            PolicyValue::List(v) => format!("[{}]", v.join(", ")),
        }
    }
}

/// Machine-wide (HKLM, `/etc`) or for the signed-in user (HKCU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Machine,
    User,
}

/// Mandatory policies are enforced; recommended ones are defaults the user may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Mandatory,
    Recommended,
}

/// One policy as found in one place.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RawPolicy {
    pub vendor: Vendor,
    pub name: String,
    pub value: PolicyValue,
    pub scope: Scope,
    pub level: Level,
    /// `HKLM\SOFTWARE\Policies\Google\Chrome`, or a JSON file's path
    pub source: String,
}

impl RawPolicy {
    fn where_(&self) -> String {
        let level = match self.level {
            Level::Mandatory => "mandatory",
            Level::Recommended => "recommended",
        };
        format!("{}, {level}", self.source)
    }
}

/// How much a policy matters to a test run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Impact {
    /// Worth knowing; tests still run.
    Info,
    /// Some tests or features fail (downloads, contexts, proxy mode...).
    MayBreak,
    /// Pneumatic cannot drive the browser at all (or not headless).
    Blocks,
}

impl Impact {
    pub fn label(self) -> &'static str {
        match self {
            Impact::Info => "info",
            Impact::MayBreak => "may break",
            Impact::Blocks => "BLOCKS",
        }
    }
}

/// What one policy (its winning value) does to automation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub vendor: Vendor,
    pub policy: String,
    pub value: String,
    /// where the winning value is set (`HKLM\...`, mandatory)
    pub source: String,
    pub scope: Scope,
    pub impact: Impact,
    /// only matters for headless runs
    pub headless_only: bool,
    pub effect: String,
    pub fix: String,
    /// the same policy set elsewhere with a value that loses (HKCU under HKLM, recommended
    /// under mandatory)
    pub overridden: Vec<String>,
}

impl Finding {
    /// Whether this stops a run of the given kind.
    pub fn blocks(&self, headless: bool) -> bool {
        self.impact == Impact::Blocks && (headless || !self.headless_only)
    }

    fn render(&self, out: &mut String) {
        out.push_str(&format!(
            "  [{}] {} = {}  ({})\n      {}\n      Fix: {}\n",
            self.impact.label(),
            self.policy,
            self.value,
            self.source,
            self.effect,
            self.fix
        ));
        for o in &self.overridden {
            out.push_str(&format!("      (also set, but loses: {o})\n"));
        }
    }
}

/// Everything [`check`] found for one or more browsers.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PolicyReport {
    pub vendors: Vec<Vendor>,
    /// registry keys and folders that were read (whether or not they exist)
    pub sources: Vec<String>,
    /// the winning value of every policy found, including ones that do not matter here
    pub policies: Vec<RawPolicy>,
    pub findings: Vec<Finding>,
    /// read errors and platform notes
    pub notes: Vec<String>,
}

impl PolicyReport {
    /// Findings that stop a run (headless or headed).
    pub fn blocking(&self, headless: bool) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|f| f.blocks(headless))
            .collect()
    }

    /// No policy blocks or may break anything.
    pub fn is_clear(&self) -> bool {
        self.findings.iter().all(|f| f.impact == Impact::Info)
    }

    /// Would the URL policies (URLBlocklist / URLAllowlist) let the browser open `url`?
    /// `Some(finding)` when it is blocked.
    pub fn url_blocked(&self, url: &str) -> Option<Finding> {
        for v in &self.vendors {
            let get = |names: &[&str]| -> (Vec<String>, Option<&RawPolicy>) {
                for n in names {
                    if let Some(p) = self
                        .policies
                        .iter()
                        .find(|p| p.vendor == *v && p.name.eq_ignore_ascii_case(n))
                    {
                        return (p.value.as_list(), Some(p));
                    }
                }
                (Vec::new(), None)
            };
            let (block, bp) = get(&["URLBlocklist", "URLBlacklist"]);
            let (allow, _) = get(&["URLAllowlist", "URLWhitelist"]);
            if let (Some(bp), false) = (bp, url_allowed(&block, &allow, url)) {
                return Some(Finding {
                    vendor: *v,
                    policy: bp.name.clone(),
                    value: bp.value.display(),
                    source: bp.where_(),
                    scope: bp.scope,
                    impact: Impact::Blocks,
                    headless_only: false,
                    effect: format!(
                        "{} refuses to open {url}: it matches the URL blocklist and no more \
                         specific URLAllowlist entry",
                        v.name()
                    ),
                    fix: format!(
                        "add the application's address (for example `{}`) to URLAllowlist, or \
                         take it out of URLBlocklist",
                        url_origin_pattern(url)
                    ),
                    overridden: Vec::new(),
                });
            }
        }
        None
    }

    /// Plain-text report, one block per browser.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for v in &self.vendors {
            let mine: Vec<&Finding> = self.findings.iter().filter(|f| f.vendor == *v).collect();
            let set = self.policies.iter().filter(|p| p.vendor == *v).count();
            out.push_str(&format!(
                "{} ({}): {set} polic{} set",
                v.name(),
                if cfg!(windows) {
                    v.registry_key()
                } else {
                    v.linux_dir()
                },
                if set == 1 { "y" } else { "ies" }
            ));
            if mine.is_empty() {
                out.push_str(", none that affect automation\n");
                continue;
            }
            out.push('\n');
            let mut mine = mine;
            mine.sort_by(|a, b| b.impact.cmp(&a.impact).then(a.policy.cmp(&b.policy)));
            for f in mine {
                f.render(&mut out);
            }
        }
        for n in &self.notes {
            out.push_str(&format!("note: {n}\n"));
        }
        out
    }
}

/// Read and judge the policies of the browser `channel` uses (all three vendors for `None`).
/// Never fails: unreadable places become [`PolicyReport::notes`].
pub fn check(channel: Option<Channel>) -> PolicyReport {
    let vendors = match channel {
        Some(c) => Vendor::for_channel(c),
        None => Vendor::ALL.to_vec(),
    };
    check_vendors(&vendors)
}

/// [`check`] for a browser binary.
pub fn check_executable(exe: &Path) -> PolicyReport {
    check_vendors(&Vendor::for_executable(exe))
}

/// [`check`] for the given vendors.
pub fn check_vendors(vendors: &[Vendor]) -> PolicyReport {
    let mut sources = Vec::new();
    let mut raw = Vec::new();
    let mut notes = Vec::new();
    for v in vendors {
        let r = read(*v);
        sources.extend(r.sources);
        raw.extend(r.policies);
        notes.extend(r.notes);
    }
    let mut report = evaluate(vendors, &raw);
    report.sources = sources;
    report.notes.extend(notes);
    report
}

/// What [`read`] found for one vendor.
#[derive(Debug, Default)]
pub struct ReadResult {
    pub sources: Vec<String>,
    pub policies: Vec<RawPolicy>,
    pub notes: Vec<String>,
}

/// Read one vendor's policies from this machine (registry, or JSON files on Linux).
pub fn read(vendor: Vendor) -> ReadResult {
    #[cfg(windows)]
    {
        let mut r = ReadResult::default();
        for (scope, hive) in [(Scope::Machine, "HKLM"), (Scope::User, "HKCU")] {
            r.sources.push(format!(r"{hive}\{}", vendor.registry_key()));
            match winreg::read_policy_key(scope, vendor.registry_key()) {
                Ok(entries) => {
                    for (level, name, value) in entries {
                        let source = match level {
                            Level::Mandatory => format!(r"{hive}\{}", vendor.registry_key()),
                            Level::Recommended => {
                                format!(r"{hive}\{}\Recommended", vendor.registry_key())
                            }
                        };
                        r.policies.push(RawPolicy {
                            vendor,
                            name,
                            value,
                            scope,
                            level,
                            source,
                        });
                    }
                }
                Err(e) => r.notes.push(format!(
                    r"could not read {hive}\{}: {e}",
                    vendor.registry_key()
                )),
            }
        }
        r
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        read_json_dir(vendor, Path::new(vendor.linux_dir()))
    }
    #[cfg(target_os = "macos")]
    {
        ReadResult {
            notes: vec![format!(
                "macOS: {} policies (managed preferences) are not read; open {} to see them",
                vendor.name(),
                vendor.policy_page()
            )],
            ..Default::default()
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = vendor;
        ReadResult::default()
    }
}

/// Read `<dir>/managed/*.json` and `<dir>/recommended/*.json` (the Linux layout). Files are
/// read in name order; a later file does not override an earlier one (Chromium treats
/// conflicting files as an error, so the first one is kept and the clash is noted).
pub fn read_json_dir(vendor: Vendor, dir: &Path) -> ReadResult {
    let mut r = ReadResult::default();
    for (sub, level) in [
        ("managed", Level::Mandatory),
        ("recommended", Level::Recommended),
    ] {
        let d = dir.join(sub);
        r.sources.push(d.display().to_string());
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for f in files {
            match std::fs::read_to_string(&f) {
                Ok(text) => match parse_policy_json(vendor, &text, &f.display().to_string(), level)
                {
                    Ok(ps) => {
                        for p in ps {
                            if let Some(prev) = r
                                .policies
                                .iter()
                                .find(|q| q.level == level && q.name == p.name)
                            {
                                if prev.value != p.value {
                                    r.notes.push(format!(
                                        "{} is set in both {} and {} with different values",
                                        p.name, prev.source, p.source
                                    ));
                                }
                                continue;
                            }
                            r.policies.push(p);
                        }
                    }
                    Err(e) => r.notes.push(format!("{}: {e}", f.display())),
                },
                Err(e) => r.notes.push(format!("could not read {}: {e}", f.display())),
            }
        }
    }
    r
}

/// Parse one Linux policy file (a JSON object of policy name to value).
pub fn parse_policy_json(
    vendor: Vendor,
    text: &str,
    source: &str,
    level: Level,
) -> anyhow::Result<Vec<RawPolicy>> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow::anyhow!("not a JSON policy file: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("a policy file must be a JSON object"))?;
    let mut out = Vec::new();
    for (name, val) in obj {
        let value = match val {
            serde_json::Value::Bool(b) => PolicyValue::Bool(*b),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => PolicyValue::Int(i),
                None => PolicyValue::Str(n.to_string()),
            },
            serde_json::Value::String(s) => PolicyValue::Str(s.clone()),
            serde_json::Value::Array(a) => PolicyValue::List(
                a.iter()
                    .map(|x| match x {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect(),
            ),
            // dictionary policies (ProxySettings...) keep their JSON text, as in the registry
            other => PolicyValue::Str(other.to_string()),
        };
        out.push(RawPolicy {
            vendor,
            name: name.clone(),
            value,
            scope: Scope::Machine,
            level,
            source: source.to_string(),
        });
    }
    Ok(out)
}

/// The winning value of each policy, and the values it beats. Mandatory beats recommended,
/// then machine (HKLM) beats user (HKCU), as Chrome and Edge apply them on Windows.
pub fn effective(raw: &[RawPolicy]) -> Vec<(RawPolicy, Vec<RawPolicy>)> {
    let mut by: BTreeMap<(Vendor, String), Vec<&RawPolicy>> = BTreeMap::new();
    for p in raw {
        by.entry((p.vendor, p.name.to_ascii_lowercase()))
            .or_default()
            .push(p);
    }
    by.into_values()
        .map(|mut v| {
            v.sort_by_key(|p| (p.level, p.scope));
            let win = v[0].clone();
            let lose = v[1..].iter().map(|p| (*p).clone()).collect();
            (win, lose)
        })
        .collect()
}

/// Judge a set of policies (pure: no registry). [`check`] is this plus [`read`].
pub fn evaluate(vendors: &[Vendor], raw: &[RawPolicy]) -> PolicyReport {
    let mut report = PolicyReport {
        vendors: vendors.to_vec(),
        ..Default::default()
    };
    for (win, lose) in effective(raw) {
        if !vendors.contains(&win.vendor) {
            continue;
        }
        if let Some(mut f) = judge(&win) {
            f.overridden = lose
                .iter()
                .map(|p| format!("{} = {} ({})", p.name, p.value.display(), p.where_()))
                .collect();
            report.findings.push(f);
        }
        report.policies.push(win);
    }
    report
}

/// The rules: what each policy value does to a Pneumatic run.
fn judge(p: &RawPolicy) -> Option<Finding> {
    let v = p.vendor;
    let page = v.policy_page();
    let gpo = v.gpo_path();
    let hkcu_note = if p.scope == Scope::User {
        " It is set for this user (HKCU): change it in the User Configuration part of the GPO \
         (or Intune user policy); a machine (HKLM) policy of the same name would win over it."
    } else {
        ""
    };
    let name = p.name.as_str();
    let b = p.value.as_bool();
    let i = p.value.as_int();
    let (impact, headless_only, effect, fix): (Impact, bool, String, String) = match name {
        // Chrome and Edge: "If you disable this policy, users aren't allowed to use remote
        // debugging" (--remote-debugging-port and --remote-debugging-pipe stop working).
        "RemoteDebuggingAllowed" if b == Some(false) => (
            Impact::Blocks,
            false,
            format!(
                "{} ignores --remote-debugging-pipe/--remote-debugging-port, so Pneumatic (and \
                 Playwright, Puppeteer, Selenium 4) cannot connect. Launches fail with \"DevTools \
                 remote debugging is disallowed by the system admin\" or time out.",
                v.name()
            ),
            format!(
                "set RemoteDebuggingAllowed to Enabled (1) or Not configured for the test \
                 machines or the test account ({gpo} > Allow remote debugging), run \
                 `gpupdate /force` and check {page}.{hkcu_note}"
            ),
        ),
        // Both vendors' docs (Chrome since its CDP change, Edge's page) say this policy also
        // applies to direct CDP connections; 2 = DeveloperToolsDisallowed.
        "DeveloperToolsAvailability" if i == Some(2) => (
            Impact::Blocks,
            false,
            format!(
                "DeveloperToolsDisallowed (2): {} also applies this to DevTools protocol \
                 connections, so pages cannot be inspected or driven even when the browser \
                 starts. Expect the first new tab or navigation to fail.",
                v.name()
            ),
            format!(
                "set DeveloperToolsAvailability to 1 (allowed) or 0 (blocked only for \
                 force-installed extensions) for the test machines or account ({gpo} > Control \
                 where developer tools can be used), or allow the application's URLs with \
                 DeveloperToolsAvailabilityAllowlist.{hkcu_note}"
            ),
        ),
        "DeveloperToolsAvailabilityBlocklist" if !p.value.as_list().is_empty() => (
            Impact::MayBreak,
            false,
            "pages matching these patterns cannot be inspected over DevTools; tests of those \
             pages fail"
                .to_string(),
            "make sure the application under test matches none of the patterns, or add it to \
             DeveloperToolsAvailabilityAllowlist"
                .to_string(),
        ),
        "DeveloperToolsAvailabilityAllowlist" if !p.value.as_list().is_empty() => (
            Impact::MayBreak,
            false,
            "when this list is set and the blocklist is not, DevTools (and Pneumatic) can only \
             reach pages that match it; new tabs start at about:blank (not tested under this \
             policy)"
                .to_string(),
            "add the application's origins (and about:blank if new tabs fail) to the list"
                .to_string(),
        ),
        // Chrome HeadlessMode: 1 allow, 2 block. Edge HeadlessModeEnabled: boolean.
        "HeadlessMode" if i == Some(2) => (
            Impact::Blocks,
            true,
            "headless runs are refused; headed runs (a visible window) still work".to_string(),
            format!(
                "set HeadlessMode to 1 (allow) for the test machines ({gpo} > Allow the use of \
                 headless mode), or run headed (`--headed`, LaunchOptions::headless = false) on \
                 a signed-in desktop session.{hkcu_note}"
            ),
        ),
        "HeadlessModeEnabled" if b == Some(false) => (
            Impact::Blocks,
            true,
            "headless runs are refused; headed runs (a visible window) still work".to_string(),
            format!(
                "set HeadlessModeEnabled to Enabled (1) for the test machines ({gpo} > Control \
                 use of the Headless Mode), or run headed.{hkcu_note}"
            ),
        ),
        // Pneumatic always passes --user-data-dir with a fresh folder; this policy wins over it.
        "UserDataDir" => (
            Impact::MayBreak,
            false,
            format!(
                "every launch uses {} instead of a fresh profile: a second browser at the same \
                 time hands over to the first and exits (code 21), cookies and storage leak \
                 between runs, and since Chrome 136 remote debugging is refused if that folder \
                 is the browser's default profile folder",
                p.value.display()
            ),
            "leave UserDataDir unset for the test account or machines, or run one worker at a \
             time (--workers 1)"
                .to_string(),
        ),
        "BrowserSignin" if i == Some(2) => (
            Impact::MayBreak,
            false,
            "sign-in to the browser is forced: a fresh profile may stop at the browser's own \
             sign-in screen instead of opening pages (not tested under this policy)"
                .to_string(),
            "set BrowserSignin to 0 or 1 for the test account".to_string(),
        ),
        "IncognitoModeAvailability" | "InPrivateModeAvailability" if i == Some(1) => (
            Impact::MayBreak,
            false,
            "private windows are turned off. Pneumatic's isolated contexts (new_context, one \
             per test in the runner) are off-the-record profiles like private windows, so \
             creating them may fail (not tested under this policy)"
                .to_string(),
            format!(
                "set {name} to 0 (available) for the test account; or run without new \
                 contexts (one browser per test)"
            ),
        ),
        "DownloadRestrictions" if i == Some(3) => (
            Impact::MayBreak,
            false,
            "all downloads are blocked: download and PDF-capture checks fail".to_string(),
            "set DownloadRestrictions to 0, 1, 2 or 4 for the test account".to_string(),
        ),
        "DownloadRestrictions" if matches!(i, Some(1 | 2 | 4)) => (
            Impact::Info,
            false,
            "downloads judged dangerous are blocked; test files with executable extensions \
             may not download"
                .to_string(),
            "nothing for ordinary documents and PDFs".to_string(),
        ),
        "URLBlocklist" | "URLBlacklist" if !p.value.as_list().is_empty() => {
            let all = p.value.as_list().iter().any(|e| e.trim() == "*");
            (
                if all { Impact::MayBreak } else { Impact::Info },
                false,
                if all {
                    "every URL not in URLAllowlist is blocked; pages of the application under \
                     test must be on the allowlist"
                        .to_string()
                } else {
                    format!("{} URL pattern(s) are blocked", p.value.as_list().len())
                },
                "run `pneumatic-doctor --url <app>` to check the application's address".to_string(),
            )
        }
        "AutoplayAllowed" if b == Some(false) => (
            Impact::Info,
            false,
            "media does not play by itself; tests of auto-playing audio or video see it paused"
                .to_string(),
            "nothing, unless you test autoplay".to_string(),
        ),
        // Policies beat command-line flags: LaunchOptions::auth_server_allowlist is ignored.
        "AuthServerAllowlist" | "AuthServerWhitelist" => (
            Impact::Info,
            false,
            format!(
                "integrated Windows sign-in (Kerberos/NTLM) is answered only for {}; this \
                 policy wins over LaunchOptions::auth_server_allowlist \
                 (--auth-server-allowlist)",
                p.value.display()
            ),
            "add the test application's host here if it should sign the test account in \
             silently"
                .to_string(),
        ),
        "AuthNegotiateDelegateAllowlist" | "AuthNegotiateDelegateWhitelist" => (
            Impact::Info,
            false,
            format!(
                "Kerberos credentials may be delegated to {} (needed when the application \
                 calls SQL Server or another service as the signed-in user)",
                p.value.display()
            ),
            "nothing; Chrome and Edge have no command-line flag for delegation, so this \
             policy is the only way to turn it on"
                .to_string(),
        ),
        "AuthSchemes" => {
            let s = p.value.as_list().join(",").to_ascii_lowercase();
            let integrated = s.contains("negotiate") || s.contains("ntlm");
            (
                if integrated {
                    Impact::Info
                } else {
                    Impact::MayBreak
                },
                false,
                format!(
                    "only these HTTP sign-in schemes are allowed: {}",
                    p.value.display()
                ),
                if integrated {
                    "nothing".to_string()
                } else {
                    "add negotiate (and ntlm) if the application uses Windows sign-in".to_string()
                },
            )
        }
        "ProxyMode" | "ProxyServer" | "ProxyPacUrl" | "ProxySettings" | "ProxyServerMode"
        | "ProxyBypassList" => (
            Impact::MayBreak,
            false,
            "a proxy policy wins over --proxy-server: Pneumatic's proxy mode (PNEUMATIC_PROXY, \
             LaunchOptions::proxy, used to send tests through OWASP ZAP or Burp) has no effect"
                .to_string(),
            "for proxy mode, run on a machine or account without proxy policies; ordinary \
             tests are not affected"
                .to_string(),
        ),
        // Edge IE mode: 1 = Internet Explorer mode. Pages on the site list open in an IE mode
        // tab, which is Trident, not Chromium, and has no DevTools protocol.
        "InternetExplorerIntegrationLevel" if i == Some(1) => (
            Impact::MayBreak,
            false,
            "sites on the Enterprise Mode site list open in Internet Explorer mode tabs, which \
             DevTools cannot drive; a test that opens such a site cannot see or click anything"
                .to_string(),
            "test the Chromium version of the site, or take the test host off the site list \
             (InternetExplorerIntegrationSiteList) for the test machines"
                .to_string(),
        ),
        "BrowserSwitcherEnabled" if b == Some(true) => (
            Impact::MayBreak,
            false,
            "Legacy Browser Support sends some URLs to another browser; a test that opens one \
             of them sees the tab close"
                .to_string(),
            "keep the application under test off the browser-switcher URL list".to_string(),
        ),
        "DisableScreenshots" if b == Some(true) => (
            Impact::MayBreak,
            false,
            "screenshots are disabled by policy; DevTools screenshots, traces, visual \
             comparisons and OCR may fail (not tested under this policy)"
                .to_string(),
            "set DisableScreenshots to false for the test account".to_string(),
        ),
        _ => return None,
    };
    Some(Finding {
        vendor: v,
        policy: p.name.clone(),
        value: p.value.display(),
        source: p.where_(),
        scope: p.scope,
        impact,
        headless_only,
        effect,
        fix,
        overridden: Vec::new(),
    })
}

/// Turn a failed launch into a message that names the policy, when policy explains it.
/// `error` is the launch error's text (it holds the browser's stderr). `None` when nothing
/// points at policy.
pub fn explain_launch_failure(exe: &Path, headless: bool, error: &str) -> Option<String> {
    let vendors = Vendor::for_executable(exe);
    let report = check_vendors(&vendors);
    explain_with(&report, exe, headless, error)
}

/// [`explain_launch_failure`] on a report already read.
pub fn explain_with(
    report: &PolicyReport,
    exe: &Path,
    headless: bool,
    error: &str,
) -> Option<String> {
    let lower = error.to_ascii_lowercase();
    // Chromium's message when RemoteDebuggingAllowed is false ("DevTools remote debugging is
    // disallowed by the system admin."), and its wording for other admin blocks.
    let says_policy = lower.contains("remote debugging is disallowed")
        || lower.contains("by the system admin")
        || lower.contains("by your administrator")
        || lower.contains("by the administrator");
    let blocking = report.blocking(headless);
    if blocking.is_empty() && !says_policy {
        return None;
    }
    // the file name, also for a Windows path read on another system (`\` is not a separator
    // there, so `Path::file_name` would give the whole path)
    let shown = exe.display().to_string();
    let browser = shown
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(&shown)
        .to_string();
    let mut msg = format!(
        "{browser} did not start for automation, and enterprise policy on this machine \
         explains it:\n"
    );
    if blocking.is_empty() {
        let mut pages: Vec<&str> = report.vendors.iter().map(|v| v.policy_page()).collect();
        pages.dedup();
        msg.push_str(&format!(
            "  the browser says an administrator disallowed it, but no matching policy is in \
             the registry or policy folders. It may come from cloud management (Chrome Browser \
             Cloud Management, the Edge management service). Open {} in that browser on this \
             machine and look for RemoteDebuggingAllowed, DeveloperToolsAvailability and \
             HeadlessMode.\n",
            pages.join(" or ")
        ));
    }
    for f in blocking {
        msg.push_str(&format!(
            "  - {} = {} ({}): {}\n    Fix: {}\n",
            f.policy, f.value, f.source, f.effect, f.fix
        ));
    }
    msg.push_str("Run `pneumatic-doctor` for the full report.\nThe browser said: ");
    msg.push_str(error.trim());
    Some(msg)
}

/// Log the blocking policies once per process and vendor (cheap: a few registry reads), so a
/// policy that lets the browser start but stops pages (DeveloperToolsAvailability = 2) still
/// shows up next to the error that follows.
pub fn warn_once(exe: &Path, headless: bool) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<Vendor>> = Mutex::new(Vec::new());
    let vendors = Vendor::for_executable(exe);
    {
        let Ok(mut seen) = SEEN.lock() else {
            return;
        };
        if vendors.iter().all(|v| seen.contains(v)) {
            return;
        }
        seen.extend(vendors.iter().copied());
    }
    let report = check_vendors(&vendors);
    for f in report.blocking(headless) {
        tracing::warn!(
            "enterprise policy {} = {} ({}) blocks automation: {} Fix: {}",
            f.policy,
            f.value,
            f.source,
            f.effect,
            f.fix
        );
    }
}

/// Whether the URL policies let `url` open, approximately as Chromium decides: the most
/// specific matching pattern wins (longer host, then longer path), and an allowlist entry wins
/// a tie. Patterns: `*`, `[scheme://][.]host[:port][/path]`; a leading `.` matches that host
/// only, otherwise subdomains match too. `chrome://policy` and a real navigation are the final
/// word.
pub fn url_allowed(blocklist: &[String], allowlist: &[String], url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return true;
    };
    let best = |list: &[String]| list.iter().filter_map(|p| url_match(p, &u)).max();
    match (best(blocklist), best(allowlist)) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(b), Some(a)) => a >= b,
    }
}

/// How specifically `pattern` matches `u` (`None`: no match).
fn url_match(pattern: &str, u: &url::Url) -> Option<(usize, usize, usize)> {
    let p = pattern.trim();
    if p.is_empty() {
        return None;
    }
    if p == "*" {
        return Some((0, 0, 0));
    }
    let (scheme, rest) = match p.split_once("://") {
        Some((s, r)) => (Some(s.to_ascii_lowercase()), r),
        None => (None, p),
    };
    if let Some(s) = &scheme
        && s != "*"
        && *s != u.scheme()
    {
        return None;
    }
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            (h, port.parse::<u16>().ok())
        }
        _ => (hostport, None),
    };
    if let Some(port) = port
        && u.port_or_known_default() != Some(port)
    {
        return None;
    }
    let uhost = u.host_str().unwrap_or("").to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    let (exact_only, host) = match host.strip_prefix('.') {
        Some(h) => (true, h.to_string()),
        None => (false, host),
    };
    let host_score = if host == "*" || host.is_empty() {
        0
    } else if uhost == host {
        host.len() + usize::from(exact_only)
    } else if !exact_only && uhost.ends_with(&format!(".{host}")) {
        host.len()
    } else {
        return None;
    };
    if !path.is_empty() && path != "/" && !u.path().starts_with(path) {
        return None;
    }
    Some((
        host_score,
        path.len(),
        usize::from(scheme.is_some()) + usize::from(port.is_some()),
    ))
}

/// `https://host` for an allowlist suggestion.
fn url_origin_pattern(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| format!("{}://{h}", u.scheme())))
        .unwrap_or_else(|| url.to_string())
}

/// Reading policy keys from the registry (Windows only).
#[cfg(windows)]
pub(crate) mod winreg {
    use super::{Level, PolicyValue, Scope};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_DWORD,
        REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ, RegCloseKey, RegEnumKeyExW, RegEnumValueW,
        RegOpenKeyExW,
    };

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the handle came from RegOpenKeyExW and is closed once
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn root(scope: Scope) -> HKEY {
        match scope {
            Scope::Machine => HKEY_LOCAL_MACHINE,
            Scope::User => HKEY_CURRENT_USER,
        }
    }

    /// Open `path` under `parent`; `Ok(None)` when it does not exist.
    fn open(parent: HKEY, path: &str) -> std::io::Result<Option<Key>> {
        let p = wide(path);
        let mut h: HKEY = std::ptr::null_mut();
        // SAFETY: p is NUL-terminated and outlives the call; h is written on success
        let rc =
            unsafe { RegOpenKeyExW(parent, p.as_ptr(), 0, KEY_READ | KEY_WOW64_64KEY, &mut h) };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc as i32));
        }
        Ok(Some(Key(h)))
    }

    /// Every value of a key: (name, value). Unknown types are skipped.
    fn values(k: &Key) -> Vec<(String, PolicyValue)> {
        let mut out = Vec::new();
        let mut i = 0u32;
        loop {
            let mut name = vec![0u16; 16384];
            let mut name_len = name.len() as u32;
            let mut ty = 0u32;
            let mut data = vec![0u8; 64 * 1024];
            let mut data_len = data.len() as u32;
            // SAFETY: the buffers and their lengths match; the key is open
            let rc = unsafe {
                RegEnumValueW(
                    k.0,
                    i,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    &mut ty,
                    data.as_mut_ptr(),
                    &mut data_len,
                )
            };
            i += 1;
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != 0 {
                // a value larger than 64 KB, or one that vanished: skip it
                if i > 100_000 {
                    break;
                }
                continue;
            }
            let name = String::from_utf16_lossy(&name[..name_len as usize]);
            let data = &data[..data_len as usize];
            if let Some(v) = decode(ty, data) {
                out.push((name, v));
            }
        }
        out
    }

    fn utf16(data: &[u8]) -> Vec<u16> {
        data.as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect()
    }

    pub(crate) fn decode(ty: u32, data: &[u8]) -> Option<PolicyValue> {
        match ty {
            REG_DWORD if data.len() >= 4 => {
                Some(PolicyValue::Int(i64::from(u32::from_le_bytes([
                    data[0], data[1], data[2], data[3],
                ]))))
            }
            REG_QWORD if data.len() >= 8 => {
                let mut b = [0u8; 8];
                b.copy_from_slice(&data[..8]);
                Some(PolicyValue::Int(u64::from_le_bytes(b) as i64))
            }
            REG_SZ | REG_EXPAND_SZ => {
                let w = utf16(data);
                let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                Some(PolicyValue::Str(String::from_utf16_lossy(&w[..end])))
            }
            REG_MULTI_SZ => {
                let w = utf16(data);
                Some(PolicyValue::List(
                    w.split(|&c| c == 0)
                        .filter(|s| !s.is_empty())
                        .map(String::from_utf16_lossy)
                        .collect(),
                ))
            }
            _ => None,
        }
    }

    fn subkeys(k: &Key) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0u32;
        loop {
            let mut name = vec![0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: buffer and length match; the key is open
            let rc = unsafe {
                RegEnumKeyExW(
                    k.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            i += 1;
            if rc != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        out
    }

    /// The values of one policy level: plain values, and list policies (subkeys whose values
    /// are `1`, `2`, ...).
    fn level_values(k: &Key) -> Vec<(String, PolicyValue)> {
        let mut out = values(k);
        for sub in subkeys(k) {
            // extension policies and the Recommended level are not list policies
            if sub.eq_ignore_ascii_case("3rdparty") || sub.eq_ignore_ascii_case("Recommended") {
                continue;
            }
            let Ok(Some(sk)) = open(k.0, &sub) else {
                continue;
            };
            let mut items: Vec<(u64, String)> = values(&sk)
                .into_iter()
                .filter_map(|(n, v)| match v {
                    PolicyValue::Str(s) => Some((n.parse().unwrap_or(u64::MAX), s)),
                    _ => None,
                })
                .collect();
            items.sort();
            out.push((
                sub,
                PolicyValue::List(items.into_iter().map(|(_, s)| s).collect()),
            ));
        }
        out
    }

    /// A vendor's policy key in one hive: (level, name, value). Missing key: empty.
    pub(crate) fn read_policy_key(
        scope: Scope,
        path: &str,
    ) -> std::io::Result<Vec<(Level, String, PolicyValue)>> {
        let Some(k) = open(root(scope), path)? else {
            return Ok(Vec::new());
        };
        let mut out: Vec<(Level, String, PolicyValue)> = level_values(&k)
            .into_iter()
            .map(|(n, v)| (Level::Mandatory, n, v))
            .collect();
        if let Ok(Some(rk)) = open(k.0, "Recommended") {
            out.extend(
                level_values(&rk)
                    .into_iter()
                    .map(|(n, v)| (Level::Recommended, n, v)),
            );
        }
        Ok(out)
    }

    /// Plain values of any key (for the proxy settings in pneumatic-doctor).
    pub(crate) fn read_values(scope: Scope, path: &str) -> Vec<(String, PolicyValue)> {
        match open(root(scope), path) {
            Ok(Some(k)) => values(&k),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pol(vendor: Vendor, name: &str, value: PolicyValue, scope: Scope) -> RawPolicy {
        let hive = if scope == Scope::Machine {
            "HKLM"
        } else {
            "HKCU"
        };
        RawPolicy {
            vendor,
            name: name.into(),
            value,
            scope,
            level: Level::Mandatory,
            source: format!(r"{hive}\{}", vendor.registry_key()),
        }
    }

    #[test]
    fn remote_debugging_off_blocks_and_says_what_to_set() {
        let raw = [pol(
            Vendor::Edge,
            "RemoteDebuggingAllowed",
            PolicyValue::Int(0),
            Scope::Machine,
        )];
        let r = evaluate(&[Vendor::Edge], &raw);
        let b = r.blocking(true);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].policy, "RemoteDebuggingAllowed");
        assert!(
            b[0].source
                .starts_with(r"HKLM\SOFTWARE\Policies\Microsoft\Edge")
        );
        assert!(b[0].fix.contains("Enabled (1)"));
        assert!(b[0].fix.contains("edge://policy"));
        assert!(!r.is_clear());
        assert!(r.render().contains("[BLOCKS] RemoteDebuggingAllowed = 0"));
        // enabled is fine
        let ok = evaluate(
            &[Vendor::Edge],
            &[pol(
                Vendor::Edge,
                "RemoteDebuggingAllowed",
                PolicyValue::Int(1),
                Scope::Machine,
            )],
        );
        assert!(ok.findings.is_empty());
        assert!(ok.is_clear());
        assert_eq!(ok.policies.len(), 1);
    }

    #[test]
    fn devtools_disallowed_blocks_but_other_values_do_not() {
        for (v, blocks) in [(0, false), (1, false), (2, true)] {
            let r = evaluate(
                &[Vendor::Chrome],
                &[pol(
                    Vendor::Chrome,
                    "DeveloperToolsAvailability",
                    PolicyValue::Int(v),
                    Scope::Machine,
                )],
            );
            assert_eq!(!r.blocking(false).is_empty(), blocks, "value {v}");
        }
    }

    #[test]
    fn headless_policies_block_headless_only() {
        let chrome = evaluate(
            &[Vendor::Chrome],
            &[pol(
                Vendor::Chrome,
                "HeadlessMode",
                PolicyValue::Int(2),
                Scope::Machine,
            )],
        );
        assert_eq!(chrome.blocking(true).len(), 1);
        assert!(chrome.blocking(false).is_empty());
        let edge = evaluate(
            &[Vendor::Edge],
            &[pol(
                Vendor::Edge,
                "HeadlessModeEnabled",
                PolicyValue::Bool(false),
                Scope::Machine,
            )],
        );
        assert_eq!(edge.blocking(true).len(), 1);
        // HeadlessMode = 1 allows
        let allow = evaluate(
            &[Vendor::Chrome],
            &[pol(
                Vendor::Chrome,
                "HeadlessMode",
                PolicyValue::Int(1),
                Scope::Machine,
            )],
        );
        assert!(allow.findings.is_empty());
    }

    #[test]
    fn machine_beats_user_and_mandatory_beats_recommended() {
        let mut rec = pol(
            Vendor::Chrome,
            "RemoteDebuggingAllowed",
            PolicyValue::Int(1),
            Scope::Machine,
        );
        rec.level = Level::Recommended;
        let raw = [
            pol(
                Vendor::Chrome,
                "RemoteDebuggingAllowed",
                PolicyValue::Int(1),
                Scope::User,
            ),
            pol(
                Vendor::Chrome,
                "RemoteDebuggingAllowed",
                PolicyValue::Int(0),
                Scope::Machine,
            ),
            rec,
        ];
        let r = evaluate(&[Vendor::Chrome], &raw);
        let f = &r.findings[0];
        assert_eq!(f.value, "0");
        assert_eq!(f.scope, Scope::Machine);
        assert_eq!(f.overridden.len(), 2);
        assert!(f.overridden[0].contains("HKCU") || f.overridden[1].contains("HKCU"));

        // set for the user only: still blocks, and the fix says where to change it
        let r = evaluate(
            &[Vendor::Chrome],
            &[pol(
                Vendor::Chrome,
                "RemoteDebuggingAllowed",
                PolicyValue::Int(0),
                Scope::User,
            )],
        );
        assert_eq!(r.blocking(true).len(), 1);
        assert!(r.findings[0].fix.contains("User Configuration"));
    }

    #[test]
    fn other_vendors_policies_are_ignored() {
        let r = evaluate(
            &[Vendor::Edge],
            &[pol(
                Vendor::Chrome,
                "RemoteDebuggingAllowed",
                PolicyValue::Int(0),
                Scope::Machine,
            )],
        );
        assert!(r.findings.is_empty());
        assert!(r.policies.is_empty());
    }

    #[test]
    fn may_break_and_info_rules() {
        let raw = [
            pol(
                Vendor::Edge,
                "InPrivateModeAvailability",
                PolicyValue::Int(1),
                Scope::Machine,
            ),
            pol(
                Vendor::Edge,
                "DownloadRestrictions",
                PolicyValue::Int(3),
                Scope::Machine,
            ),
            pol(
                Vendor::Edge,
                "ProxyMode",
                PolicyValue::Str("fixed_servers".into()),
                Scope::Machine,
            ),
            pol(
                Vendor::Edge,
                "InternetExplorerIntegrationLevel",
                PolicyValue::Int(1),
                Scope::Machine,
            ),
            pol(
                Vendor::Edge,
                "AuthServerAllowlist",
                PolicyValue::Str("*.corp.example".into()),
                Scope::Machine,
            ),
            pol(
                Vendor::Edge,
                "UserDataDir",
                PolicyValue::Str(r"${roaming_app_data}\Edge".into()),
                Scope::Machine,
            ),
            pol(
                Vendor::Edge,
                "ExtensionInstallBlocklist",
                PolicyValue::List(vec!["*".into()]),
                Scope::Machine,
            ),
        ];
        let r = evaluate(&[Vendor::Edge], &raw);
        let by = |n: &str| r.findings.iter().find(|f| f.policy == n).unwrap();
        assert_eq!(by("InPrivateModeAvailability").impact, Impact::MayBreak);
        assert_eq!(by("DownloadRestrictions").impact, Impact::MayBreak);
        assert_eq!(by("ProxyMode").impact, Impact::MayBreak);
        assert_eq!(
            by("InternetExplorerIntegrationLevel").impact,
            Impact::MayBreak
        );
        assert_eq!(by("UserDataDir").impact, Impact::MayBreak);
        let auth = by("AuthServerAllowlist");
        assert_eq!(auth.impact, Impact::Info);
        assert!(auth.effect.contains("--auth-server-allowlist"));
        // irrelevant policies are kept as "set" but not reported
        assert!(
            r.findings
                .iter()
                .all(|f| f.policy != "ExtensionInstallBlocklist")
        );
        assert_eq!(r.policies.len(), 7);
        assert!(r.blocking(true).is_empty());
        assert!(!r.is_clear());
    }

    #[test]
    fn linux_json_files() {
        let text = r#"{"RemoteDebuggingAllowed": false, "URLBlocklist": ["*"],
                       "URLAllowlist": ["ehr.test", "https://app.corp.example/portal"],
                       "ProxySettings": {"ProxyMode": "direct"}, "DownloadRestrictions": 1}"#;
        let ps = parse_policy_json(
            Vendor::Chrome,
            text,
            "/etc/opt/chrome/policies/managed/a.json",
            Level::Mandatory,
        )
        .unwrap();
        assert_eq!(ps.len(), 5);
        let r = evaluate(&[Vendor::Chrome], &ps);
        assert_eq!(r.blocking(true).len(), 1);
        assert!(r.url_blocked("https://ehr.test/patients").is_none());
        assert!(r.url_blocked("https://app.corp.example/portal/x").is_none());
        let f = r.url_blocked("https://app.corp.example/admin").unwrap();
        assert!(f.fix.contains("https://app.corp.example"));
        assert!(r.url_blocked("http://localhost:5000/").is_some());
        assert!(parse_policy_json(Vendor::Chrome, "[1]", "x", Level::Mandatory).is_err());
        assert!(parse_policy_json(Vendor::Chrome, "{", "x", Level::Mandatory).is_err());
    }

    #[test]
    fn json_dir_layout_and_clashes() {
        let dir = std::env::temp_dir().join(format!("pneumatic-policy-{}", std::process::id()));
        let managed = dir.join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::create_dir_all(dir.join("recommended")).unwrap();
        std::fs::write(managed.join("a.json"), r#"{"HeadlessMode": 2}"#).unwrap();
        std::fs::write(managed.join("b.json"), r#"{"HeadlessMode": 1}"#).unwrap();
        std::fs::write(managed.join("c.txt"), "ignored").unwrap();
        std::fs::write(
            dir.join("recommended").join("r.json"),
            r#"{"AutoplayAllowed": false}"#,
        )
        .unwrap();
        let r = read_json_dir(Vendor::Chrome, &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(r.policies.len(), 2);
        assert_eq!(r.notes.len(), 1, "{:?}", r.notes);
        let rep = evaluate(&[Vendor::Chrome], &r.policies);
        assert_eq!(rep.blocking(true).len(), 1, "the first file wins");
        let auto = rep
            .policies
            .iter()
            .find(|p| p.name == "AutoplayAllowed")
            .unwrap();
        assert_eq!(auto.level, Level::Recommended);
    }

    #[test]
    fn url_filters() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(url_allowed(&[], &[], "https://a.test/"));
        assert!(!url_allowed(&s(&["*"]), &[], "https://a.test/"));
        assert!(url_allowed(
            &s(&["*"]),
            &s(&["a.test"]),
            "https://www.a.test/x"
        ));
        assert!(!url_allowed(
            &s(&["*"]),
            &s(&[".a.test"]),
            "https://www.a.test/x"
        ));
        assert!(url_allowed(
            &s(&["*"]),
            &s(&[".a.test"]),
            "https://a.test/x"
        ));
        // the more specific block wins over a broad allow
        assert!(!url_allowed(
            &s(&["a.test/admin"]),
            &s(&["a.test"]),
            "https://a.test/admin/users"
        ));
        assert!(url_allowed(
            &s(&["a.test/admin"]),
            &s(&["a.test"]),
            "https://a.test/home"
        ));
        // scheme and port must match when given
        assert!(url_allowed(&s(&["http://a.test"]), &[], "https://a.test/"));
        assert!(!url_allowed(
            &s(&["a.test:8443"]),
            &[],
            "https://a.test:8443/"
        ));
        assert!(url_allowed(&s(&["a.test:8443"]), &[], "https://a.test/"));
        // a tie goes to the allowlist
        assert!(url_allowed(
            &s(&["a.test"]),
            &s(&["a.test"]),
            "https://a.test/"
        ));
        assert!(url_allowed(&s(&["b.test"]), &[], "https://notb.test/"));
    }

    #[test]
    fn launch_failure_messages() {
        let exe = Path::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe");
        let r = evaluate(
            &[Vendor::Edge],
            &[pol(
                Vendor::Edge,
                "RemoteDebuggingAllowed",
                PolicyValue::Int(0),
                Scope::Machine,
            )],
        );
        let m = explain_with(
            &r,
            exe,
            true,
            "Timeout while resolving websocket URL from browser process",
        )
        .unwrap();
        assert!(m.starts_with("msedge.exe did not start for automation"));
        assert!(m.contains("RemoteDebuggingAllowed = 0"));
        assert!(m.contains(r"HKLM\SOFTWARE\Policies\Microsoft\Edge"));
        assert!(m.contains("pneumatic-doctor"));
        assert!(m.ends_with("Timeout while resolving websocket URL from browser process"));

        // the browser says so, but nothing local: cloud policy
        let empty = evaluate(&[Vendor::Edge], &[]);
        let m = explain_with(
            &empty,
            exe,
            true,
            "stderr: \"DevTools remote debugging is disallowed by the system admin.\"",
        )
        .unwrap();
        assert!(m.contains("cloud management"));
        assert!(m.contains("edge://policy"));

        // nothing points at policy: the original error stays as it is
        assert!(explain_with(&empty, exe, true, "Browser process exited with status 1").is_none());

        // headless-only policy, headed launch: not the cause
        let h = evaluate(
            &[Vendor::Edge],
            &[pol(
                Vendor::Edge,
                "HeadlessModeEnabled",
                PolicyValue::Int(0),
                Scope::Machine,
            )],
        );
        assert!(explain_with(&h, exe, false, "timeout").is_none());
        assert!(explain_with(&h, exe, true, "timeout").is_some());
    }

    #[test]
    fn vendors_from_channels_and_paths() {
        assert_eq!(Vendor::for_channel(Channel::Msedge), vec![Vendor::Edge]);
        assert_eq!(
            Vendor::for_channel(Channel::ChromeBeta),
            vec![Vendor::Chrome]
        );
        assert_eq!(
            Vendor::for_channel(Channel::HeadlessShell),
            vec![Vendor::Chromium, Vendor::Chrome]
        );
        assert_eq!(
            Vendor::for_executable(Path::new("/usr/bin/microsoft-edge-stable")),
            vec![Vendor::Edge]
        );
        assert_eq!(
            Vendor::for_executable(Path::new(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe"
            )),
            vec![Vendor::Chrome]
        );
    }

    #[test]
    fn values_read_both_ways() {
        assert_eq!(PolicyValue::Int(0).as_bool(), Some(false));
        assert_eq!(PolicyValue::Bool(true).as_int(), Some(1));
        assert_eq!(
            PolicyValue::Str("a.test, *.b.test".into()).as_list(),
            vec!["a.test", "*.b.test"]
        );
        assert_eq!(PolicyValue::List(vec!["x".into()]).display(), "[x]");
    }

    #[cfg(windows)]
    #[test]
    fn registry_values_decode() {
        use windows_sys::Win32::System::Registry::{REG_DWORD, REG_MULTI_SZ, REG_SZ};
        assert_eq!(
            winreg::decode(REG_DWORD, &2u32.to_le_bytes()),
            Some(PolicyValue::Int(2))
        );
        let sz: Vec<u8> = "a.test\0"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        assert_eq!(
            winreg::decode(REG_SZ, &sz),
            Some(PolicyValue::Str("a.test".into()))
        );
        let multi: Vec<u8> = "a\0b\0\0"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        assert_eq!(
            winreg::decode(REG_MULTI_SZ, &multi),
            Some(PolicyValue::List(vec!["a".into(), "b".into()]))
        );
        assert_eq!(winreg::decode(REG_DWORD, &[1]), None);
    }

    #[test]
    fn reading_this_machine_never_fails() {
        // whatever policies this machine has, reading them must not panic or error out
        let r = check(None);
        assert_eq!(r.vendors.len(), 3);
        assert!(!r.render().is_empty());
    }
}
