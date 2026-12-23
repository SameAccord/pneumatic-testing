//! Installing pneumatic-monitor on a Windows server: the scheduled task, the account it runs as,
//! and getting secrets into that account's Windows Credential Manager.
//!
//! - [`TaskSpec::xml`] writes the Task Scheduler definition (every N minutes, never two at
//!   once, below-normal priority, a time limit, least privilege).
//! - [`Account`] is who the task runs as: a new local account made for it, a group managed
//!   service account (gMSA), a domain or local user, or a built-in service account.
//! - Credential Manager keeps each account's secrets apart, and an administrator cannot
//!   write into another account's vault. So `credential set --for-task` puts the secret,
//!   encrypted with machine DPAPI, into an inbox folder only SYSTEM, Administrators and the
//!   task's account can open, and starts the task; the run (as that account) stores it in its
//!   own vault, deletes the item and leaves a `.done` note ([`import_inbox`]).
//!
//! The XML and the inbox format are plain Rust and tested everywhere; registering the task
//! and changing accounts need Windows and an elevated prompt.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::winsec;

/// Default task name.
pub const TASK_NAME: &str = "pneumatic-monitor";
/// Default name of the local account `--create-account` makes.
pub const ACCOUNT_NAME: &str = "pneumatic-monitor";

/// Who the scheduled task runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Account {
    System,
    NetworkService,
    LocalService,
    /// A group managed service account, `DOMAIN\name$`: no password to store.
    Gmsa(String),
    /// A domain or local user; its password is needed to register the task.
    User(String),
}

impl Account {
    pub fn parse(s: &str) -> Account {
        let t = s.trim();
        let bare = t
            .rsplit_once('\\')
            .map(|(_, n)| n)
            .unwrap_or(t)
            .to_ascii_lowercase()
            .replace([' ', '_', '-'], "");
        match bare.as_str() {
            "system" | "localsystem" | "s-1-5-18" => Account::System,
            "networkservice" | "s1520" => Account::NetworkService,
            "localservice" | "s1519" => Account::LocalService,
            _ if t.ends_with('$') => Account::Gmsa(t.to_string()),
            _ => Account::User(t.to_string()),
        }
    }

    /// The name Task Scheduler and LookupAccountName understand.
    pub fn name(&self) -> String {
        match self {
            Account::System => "NT AUTHORITY\\SYSTEM".into(),
            Account::NetworkService => "NT AUTHORITY\\NETWORK SERVICE".into(),
            Account::LocalService => "NT AUTHORITY\\LOCAL SERVICE".into(),
            Account::Gmsa(n) | Account::User(n) => n.clone(),
        }
    }

    fn builtin_sid(&self) -> Option<&'static str> {
        match self {
            Account::System => Some("S-1-5-18"),
            Account::NetworkService => Some("S-1-5-20"),
            Account::LocalService => Some("S-1-5-19"),
            _ => None,
        }
    }

    pub fn needs_password(&self) -> bool {
        matches!(self, Account::User(_))
    }
}

/// The scheduled task.
#[derive(Debug, Clone)]
pub struct TaskSpec {
    pub name: String,
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub every: Duration,
    /// Task Scheduler stops a run still going after this (a backstop; pneumatic-monitor enforces
    /// `run.timeout` itself).
    pub limit: Duration,
    pub account: Account,
    pub description: String,
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Quote one command-line argument the way Windows programs parse it.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in a.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            c => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

fn iso_duration(d: Duration) -> String {
    format!("PT{}S", d.as_secs().max(1))
}

impl TaskSpec {
    /// The Task Scheduler definition. A gMSA is written as SYSTEM here and switched to the
    /// gMSA after registering (the documented way to give a task a gMSA); the task is disabled
    /// until then, so it never runs as SYSTEM.
    pub fn xml(&self) -> String {
        let principal = match &self.account {
            Account::User(n) => format!(
                "<UserId>{}</UserId>\n      <LogonType>Password</LogonType>",
                xml_escape(n)
            ),
            Account::Gmsa(_) => "<UserId>S-1-5-18</UserId>".into(),
            a => format!("<UserId>{}</UserId>", a.builtin_sid().expect("built-in")),
        };
        let enabled = !matches!(self.account, Account::Gmsa(_));
        let args = self
            .args
            .iter()
            .map(|a| quote_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>pneumatic-monitor install</Author>
    <Description>{desc}</Description>
  </RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <Repetition>
        <Interval>{every}</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      {principal}
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>{enabled}</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>{limit}</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{wd}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
            desc = xml_escape(&self.description),
            every = iso_duration(self.every),
            limit = iso_duration(self.limit),
            exe = xml_escape(&self.exe.display().to_string()),
            args = xml_escape(&args),
            wd = xml_escape(&self.working_dir.display().to_string()),
        )
    }
}

/// `C:\ProgramData\pneumatic-monitor`.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("pneumatic-monitor")
}

/// Where `credential set --for-task` leaves secrets for the task's account.
pub fn inbox_dir() -> PathBuf {
    data_dir().join("inbox")
}

/// Where the task writes its last report.
pub fn state_dir() -> PathBuf {
    data_dir().join("state")
}

// -------------------------------------------------------------------------------------------
// The credential inbox
// -------------------------------------------------------------------------------------------

/// One request in the inbox: store (or delete) a credential in the vault of the account
/// with `sid`. The secret is encrypted with machine DPAPI; the folder's permissions keep
/// other accounts out.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxItem {
    pub sid: String,
    pub op: InboxOp,
    pub target: String,
    #[serde(default)]
    pub user: String,
    /// base64 of the DPAPI-encrypted secret (empty for `delete`).
    #[serde(default)]
    pub secret: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InboxOp {
    Set,
    Delete,
}

/// What the task's run wrote back for one item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxResult {
    pub ok: bool,
    pub message: String,
}

/// Put a request in the inbox; returns its id (the file stem).
pub fn queue(
    dir: &Path,
    sid: &str,
    op: InboxOp,
    target: &str,
    user: &str,
    secret: &str,
) -> Result<String> {
    if !dir.is_dir() {
        bail!(
            "{} does not exist: run `pneumatic-monitor install` first (it creates the inbox with the right permissions)",
            dir.display()
        );
    }
    let secret = if op == InboxOp::Set {
        base64::engine::general_purpose::STANDARD
            .encode(winsec::protect_machine(secret.as_bytes())?)
    } else {
        String::new()
    };
    let item = InboxItem {
        sid: sid.into(),
        op,
        target: target.into(),
        user: user.into(),
        secret,
    };
    let id: String = winsec::random_bytes(8)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // Write under a temporary name, then rename, so a run never reads half an item.
    let tmp = dir.join(format!("{id}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(&item)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join(format!("{id}.cred")))?;
    Ok(id)
}

/// Store the inbox items meant for this account in its Credential Manager vault. Called at
/// the start of every `run`; returns one line per item handled. Items for other accounts
/// are left alone.
pub fn import_inbox(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let Ok(me) = winsec::current_sid() else {
        return Vec::new();
    };
    let mut done = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("cred") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let item: InboxItem = match serde_json::from_slice(&bytes) {
            Ok(i) => i,
            Err(_) => continue,
        };
        if !item.sid.eq_ignore_ascii_case(&me) {
            continue;
        }
        let r = apply(&item);
        let result = InboxResult {
            ok: r.is_ok(),
            message: match &r {
                Ok(m) => m.clone(),
                Err(e) => format!("{e:#}"),
            },
        };
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::write(
            path.with_extension("done"),
            serde_json::to_vec(&result).unwrap_or_default(),
        );
        done.push(format!("{}: {}", item.target, result.message));
    }
    done
}

fn apply(item: &InboxItem) -> Result<String> {
    match item.op {
        InboxOp::Set => {
            let enc = base64::engine::general_purpose::STANDARD
                .decode(&item.secret)
                .context("the item is damaged")?;
            let secret =
                String::from_utf8(winsec::unprotect(&enc)?).context("the secret is not text")?;
            winsec::cred_write(&item.target, &item.user, &secret)?;
            Ok("stored".into())
        }
        InboxOp::Delete => Ok(if winsec::cred_delete(&item.target)? {
            "deleted".into()
        } else {
            "was not stored".into()
        }),
    }
}

/// Wait for the task's run to handle an item; `None` when it has not yet.
pub fn wait_result(dir: &Path, id: &str, wait: Duration) -> Result<Option<InboxResult>> {
    let done = dir.join(format!("{id}.done"));
    let start = std::time::Instant::now();
    loop {
        if let Ok(b) = std::fs::read(&done) {
            let r: InboxResult = serde_json::from_slice(&b)?;
            let _ = std::fs::remove_file(&done);
            return Ok(Some(r));
        }
        if start.elapsed() >= wait {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// -------------------------------------------------------------------------------------------
// Windows: registering, querying and deleting the task, permissions
// -------------------------------------------------------------------------------------------

/// A command from System32, by its full path. By name alone Windows looks in this program's
/// own folder first, so a planted `icacls.exe` beside a downloaded pneumatic-monitor.exe would
/// run as administrator.
fn system_command(relative: &str) -> std::process::Command {
    std::process::Command::new(system_dir().join(relative))
}

#[cfg(windows)]
fn system_dir() -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    // declared here: windows-sys has it behind one more feature, for this one call
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buf = [0u16; 512];
    // SAFETY: the buffer and its length match; the result is checked against the length.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n > buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    std::ffi::OsString::from_wide(&buf[..n]).into()
}

#[cfg(not(windows))]
fn system_dir() -> PathBuf {
    PathBuf::new()
}

fn run_cmd(cmd: &mut std::process::Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("starting {:?}", cmd.get_program()))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "{} failed: {}",
            cmd.get_program().to_string_lossy(),
            if err.trim().is_empty() {
                text.trim().to_string()
            } else {
                err.trim().to_string()
            }
        );
    }
    Ok(text)
}

/// Run a PowerShell script given as text (base64, so no quoting problems). Values, the
/// password above all, go in through environment variables: they never appear on a command
/// line, where process auditing would record them, or in script-block logs.
fn powershell(script: &str, env: &[(&str, &str)]) -> Result<String> {
    let full = format!(
        "$ErrorActionPreference = 'Stop'\n$ProgressPreference = 'SilentlyContinue'\n{script}"
    );
    let utf16: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let enc = base64::engine::general_purpose::STANDARD.encode(utf16);
    let mut cmd = system_command(r"WindowsPowerShell\v1.0\powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-EncodedCommand",
        &enc,
    ]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    run_cmd(&mut cmd)
}

/// Register (or replace) the task. `password` only for [`Account::User`].
pub fn register(spec: &TaskSpec, password: Option<&str>) -> Result<()> {
    let user = spec.account.name();
    let gmsa = match &spec.account {
        Account::Gmsa(n) => n.clone(),
        _ => String::new(),
    };
    // The definition goes in through the environment, not a temp file that something else
    // could change before an elevated PowerShell reads it.
    let script = r#"
$xml = $env:PNEUMATIC_TASK_XML
if ($env:PNEUMATIC_TASK_PW) {
  Register-ScheduledTask -TaskName $env:PNEUMATIC_TASK_NAME -Xml $xml -User $env:PNEUMATIC_TASK_USER -Password $env:PNEUMATIC_TASK_PW -Force | Out-Null
} else {
  Register-ScheduledTask -TaskName $env:PNEUMATIC_TASK_NAME -Xml $xml -Force | Out-Null
}
if ($env:PNEUMATIC_TASK_GMSA) {
  try {
    $p = New-ScheduledTaskPrincipal -UserId $env:PNEUMATIC_TASK_GMSA -LogonType Password -RunLevel Limited
    Set-ScheduledTask -TaskName $env:PNEUMATIC_TASK_NAME -Principal $p | Out-Null
    $now = (Get-ScheduledTask -TaskName $env:PNEUMATIC_TASK_NAME).Principal.UserId
    if ($now -in 'SYSTEM', 'S-1-5-18', 'NT AUTHORITY\SYSTEM') { throw 'the task still runs as SYSTEM' }
    Enable-ScheduledTask -TaskName $env:PNEUMATIC_TASK_NAME | Out-Null
  } catch {
    # never leave a task behind that runs as SYSTEM
    Unregister-ScheduledTask -TaskName $env:PNEUMATIC_TASK_NAME -Confirm:$false -ErrorAction SilentlyContinue
    throw
  }
}
"#;
    let r = powershell(
        script,
        &[
            ("PNEUMATIC_TASK_XML", &spec.xml()),
            ("PNEUMATIC_TASK_NAME", &spec.name),
            ("PNEUMATIC_TASK_USER", &user),
            ("PNEUMATIC_TASK_PW", password.unwrap_or("")),
            ("PNEUMATIC_TASK_GMSA", &gmsa),
        ],
    );
    r.map(|_| ()).map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("password") || msg.contains("2147943726") {
            anyhow!("registering the task as {user}: {msg} (the user name or password is wrong)")
        } else {
            anyhow!("registering the task as {user}: {msg}")
        }
    })
}

/// Who, besides administrators and Windows itself, may change `path` or the folder it is in:
/// one line each. The task runs this program and obeys this checks file, so anybody listed
/// here can act as the task's account.
pub fn writable_by_others(path: &Path) -> Result<Vec<String>> {
    let script = r#"
$trusted = 'S-1-5-18', 'S-1-5-32-544', 'S-1-3-0', 'S-1-3-4',
  'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
$sid = [Security.Principal.SecurityIdentifier]
# write, append, delete, delete children, change permissions, take ownership; and the generic
# write and all bits, which inherited entries can still carry
$write = 0x2 -bor 0x4 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x40000000 -bor 0x10000000
function Get-Label($s) { try { $s.Translate([Security.Principal.NTAccount]).Value } catch { $s.Value } }
foreach ($p in $env:PNEUMATIC_PATH, (Split-Path -Parent $env:PNEUMATIC_PATH)) {
  $acl = Get-Acl -LiteralPath $p
  $owner = $acl.GetOwner($sid)
  if ($owner.Value -notin $trusted) { "$(Get-Label $owner) owns $p" }
  foreach ($r in $acl.GetAccessRules($true, $true, $sid)) {
    if ($r.AccessControlType -ne 'Allow' -or $r.IdentityReference.Value -in $trusted) { continue }
    if ($r.PropagationFlags -band 2) { continue }
    if ([long]$r.FileSystemRights -band $write) { "$(Get-Label $r.IdentityReference) may change $p" }
  }
}
"#;
    let out = powershell(script, &[("PNEUMATIC_PATH", &path.display().to_string())])?;
    let mut lines: Vec<String> = out
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    lines.sort();
    lines.dedup();
    Ok(lines)
}

/// The account a registered task runs as (its `UserId`), or `None` when there is no task.
pub fn task_user(name: &str) -> Result<Option<String>> {
    let out = system_command("schtasks.exe")
        .args(["/Query", "/TN", name, "/XML"])
        .output()
        .context("starting schtasks.exe")?;
    if !out.status.success() {
        return Ok(None);
    }
    // schtasks prints the XML in the console code page or UTF-16; either way the tag is ASCII.
    let text = if out.stdout.len() > 1 && out.stdout[1] == 0 {
        winsec::decode_blob(&out.stdout)
    } else {
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    Ok(text
        .split_once("<UserId>")
        .and_then(|(_, r)| r.split_once("</UserId>"))
        .map(|(u, _)| u.trim().to_string()))
}

/// Start the task now (it runs as its own account).
pub fn start_task(name: &str) -> Result<()> {
    run_cmd(system_command("schtasks.exe").args(["/Run", "/TN", name])).map(|_| ())
}

/// Delete the task; `false` when there was none.
pub fn delete_task(name: &str) -> Result<bool> {
    if task_user(name)?.is_none() {
        return Ok(false);
    }
    run_cmd(system_command("schtasks.exe").args(["/Delete", "/TN", name, "/F"]))?;
    Ok(true)
}

/// The task's state, last run and last result, as `schtasks /Query /V` prints them.
pub fn task_status(name: &str) -> Result<Option<Vec<(String, String)>>> {
    let out = system_command("schtasks.exe")
        .args(["/Query", "/TN", name, "/V", "/FO", "LIST"])
        .output()
        .context("starting schtasks.exe")?;
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let wanted = [
        "Status",
        "Last Run Time",
        "Last Result",
        "Next Run Time",
        "Run As User",
        "Task To Run",
    ];
    Ok(Some(
        text.lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .filter(|(k, _)| wanted.contains(&k.as_str()))
            .collect(),
    ))
}

const ADMINISTRATORS: &str = "*S-1-5-32-544";

/// Create a folder only SYSTEM, Administrators and `sid` can open (`sid` may change files
/// in it, not its permissions).
pub fn private_dir(dir: &Path, sid: &str) -> Result<()> {
    secure_dir(dir, sid, "M")
}

/// Take over the data folder and the checks file in it: SYSTEM and Administrators may change
/// them, `sid` may read them, nobody else gets in. The checks file decides what the task runs
/// (a browser check names a program), and by default any user of the server may create files
/// under ProgramData.
pub fn secure_data(dir: &Path, checks: &Path, sid: &str) -> Result<()> {
    secure_dir(dir, sid, "RX")?;
    if checks.parent() == Some(dir) {
        refuse_link(checks)?;
        icacls(checks, &["/setowner", ADMINISTRATORS])?;
        // only what the folder hands down
        icacls(checks, &["/reset"])?;
    }
    Ok(())
}

fn secure_dir(dir: &Path, sid: &str, access: &str) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    refuse_link(dir)?;
    // An owner can always change permissions, so a folder somebody made here before the
    // installation has to change hands first.
    icacls(dir, &["/setowner", ADMINISTRATORS])
        .with_context(|| format!("taking ownership of {}", dir.display()))?;
    restrict(dir, sid, access)
}

/// Replace every permission on `dir`, explicit ones included.
fn restrict(dir: &Path, sid: &str, access: &str) -> Result<()> {
    icacls(dir, &["/reset"])?;
    icacls(
        dir,
        &[
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "/grant:r",
            &format!("{ADMINISTRATORS}:(OI)(CI)F"),
            "/grant:r",
            &format!("*{sid}:(OI)(CI){access}"),
        ],
    )
}

/// A link or junction would send the permission changes to whatever it points at.
fn refuse_link(path: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("looking at {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!(
            "{} is a link to somewhere else; remove it and install again",
            path.display()
        );
    }
    Ok(())
}

fn icacls(path: &Path, args: &[&str]) -> Result<()> {
    run_cmd(system_command("icacls.exe").arg(path).args(args).arg("/Q")).map(|_| ())
}

/// Whether this process runs elevated (as an administrator with UAC approved).
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: token query on this process with a correctly sized buffer.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut e as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && e.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// The account SID, for built-in accounts without a lookup.
pub fn sid_of(account: &Account) -> Result<String> {
    match account.builtin_sid() {
        Some(s) => Ok(s.into()),
        None => winsec::account_sid(&account.name()),
    }
}

/// Create the dedicated local account: random password (returned, to register the task,
/// then forgotten), may log on as a batch job, may not log on at the console or over Remote
/// Desktop.
pub fn create_account(name: &str) -> Result<String> {
    if winsec::local_user_exists(name)? {
        bail!(
            "a local account named {name} already exists, and pneumatic-monitor does not keep the \
             passwords it generates. Use --account {name} --password-stdin with its password, \
             or remove it first with `pneumatic-monitor uninstall --delete-account {name}` (secrets \
             stored for it must then be stored again)"
        );
    }
    let pw = winsec::random_password()?;
    winsec::create_local_user(
        name,
        &pw,
        "Runs pneumatic-monitor checks (created by pneumatic-monitor install)",
    )?;
    let rights = winsec::account_sid(name).and_then(|sid| {
        winsec::add_rights(
            &sid,
            &[
                "SeBatchLogonRight",
                "SeDenyInteractiveLogonRight",
                "SeDenyRemoteInteractiveLogonRight",
                "SeDenyNetworkLogonRight",
            ],
        )
    });
    if let Err(e) = rights {
        // nobody knows its password, and without the denied logons it is not the account
        // the documentation describes
        let _ = winsec::delete_local_user(name);
        return Err(e);
    }
    Ok(pw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(account: Account) -> TaskSpec {
        TaskSpec {
            name: TASK_NAME.into(),
            exe: r"C:\Program Files\pneumatic-monitor\pneumatic-monitor.exe".into(),
            args: vec![
                "run".into(),
                r"C:\ProgramData\pneumatic-monitor\checks.yaml".into(),
                "--zabbix-server".into(),
                "zabbix.example.test".into(),
            ],
            working_dir: r"C:\ProgramData\pneumatic-monitor".into(),
            every: Duration::from_secs(300),
            limit: Duration::from_secs(420),
            account,
            description: "pneumatic-monitor <site> & checks".into(),
        }
    }

    #[test]
    fn accounts_parse() {
        assert_eq!(Account::parse("SYSTEM"), Account::System);
        assert_eq!(
            Account::parse(r"NT AUTHORITY\NETWORK SERVICE"),
            Account::NetworkService
        );
        assert_eq!(Account::parse("network-service"), Account::NetworkService);
        assert_eq!(Account::parse("LocalService"), Account::LocalService);
        assert_eq!(
            Account::parse(r"CORP\svc-mon$"),
            Account::Gmsa(r"CORP\svc-mon$".into())
        );
        assert_eq!(
            Account::parse(r"CORP\svc-mon"),
            Account::User(r"CORP\svc-mon".into())
        );
        assert!(Account::parse(r"CORP\svc-mon").needs_password());
        assert!(!Account::parse(r"CORP\svc-mon$").needs_password());
    }

    #[test]
    fn task_xml() {
        let x = spec(Account::NetworkService).xml();
        assert!(x.contains("<UserId>S-1-5-20</UserId>"));
        assert!(!x.contains("LogonType"));
        assert!(x.contains("<Interval>PT300S</Interval>"));
        assert!(x.contains("<ExecutionTimeLimit>PT420S</ExecutionTimeLimit>"));
        assert!(x.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(x.contains(
            "<Arguments>run C:\\ProgramData\\pneumatic-monitor\\checks.yaml --zabbix-server zabbix.example.test</Arguments>"
        ));
        assert!(x.contains("pneumatic-monitor &lt;site&gt; &amp; checks"));

        let x = spec(Account::User(r"CORP\svc".into())).xml();
        assert!(x.contains("<UserId>CORP\\svc</UserId>\n      <LogonType>Password</LogonType>"));
        // a gMSA is registered as SYSTEM, then switched
        let x = spec(Account::Gmsa(r"CORP\gmsa$".into())).xml();
        assert!(x.contains("<UserId>S-1-5-18</UserId>"));
    }

    #[test]
    fn arguments_are_quoted() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg(r"C:\Program Files\x"), r#""C:\Program Files\x""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(""), r#""""#);
    }

    #[cfg(windows)]
    #[test]
    fn restricting_a_folder_removes_permissions_planted_before() {
        let dir =
            std::env::temp_dir().join(format!("pneumatic-monitor-acl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Everyone: what a user who made the folder first could leave behind
        icacls(&dir, &["/grant", "*S-1-1-0:(OI)(CI)F"]).unwrap();
        // the permissions as text (SDDL, UTF-16), which does not depend on Windows' language
        let sddl = || {
            let file = dir.with_extension("sddl");
            icacls(&dir, &["/save", &file.to_string_lossy()]).unwrap();
            let text = std::fs::read(&file).unwrap();
            std::fs::remove_file(&file).unwrap();
            String::from_utf8_lossy(&text).replace('\0', "")
        };
        let me = winsec::current_sid().unwrap();
        let before = sddl();
        restrict(&dir, &me, "M").unwrap();
        let after = sddl();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(before.contains(";;;WD)"), "Everyone was granted: {before}");
        assert!(
            !after.contains(";;;WD)"),
            "Everyone is still there: {after}"
        );
        assert!(after.contains(&me) && after.contains(";;;BA)"), "{after}");
    }

    #[cfg(windows)]
    #[test]
    fn a_program_everyone_may_replace_is_noticed() {
        let dir = std::env::temp_dir().join(format!(
            "pneumatic-monitor-writable-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("tool.exe");
        std::fs::write(&exe, b"x").unwrap();
        icacls(&exe, &["/grant", "*S-1-1-0:M"]).unwrap();
        let who = writable_by_others(&exe);
        std::fs::remove_dir_all(&dir).unwrap();
        let who = who.unwrap();
        assert!(
            who.iter()
                .any(|l| l.contains("may change") && l.ends_with("tool.exe")),
            "{who:?}"
        );
        // Windows' own files are not writable by anyone else
        let cmd = writable_by_others(&system_dir().join("cmd.exe")).unwrap();
        assert!(cmd.is_empty(), "{cmd:?}");
    }

    #[test]
    fn a_gmsa_task_is_disabled_until_it_no_longer_runs_as_system() {
        let settings = |a| {
            let xml = spec(a).xml();
            xml.split_once("<Settings>").unwrap().1.to_string()
        };
        let gmsa = Account::parse(r"CORP\svc-pneumatic$");
        assert!(matches!(gmsa, Account::Gmsa(_)));
        assert!(settings(gmsa).contains("<Enabled>false</Enabled>"));
        assert!(settings(Account::System).contains("<Enabled>true</Enabled>"));
    }

    #[cfg(windows)]
    #[test]
    fn system_tools_have_full_paths() {
        assert!(system_dir().join("icacls.exe").is_file());
        assert!(
            system_dir()
                .join(r"WindowsPowerShell\v1.0\powershell.exe")
                .is_file()
        );
    }

    #[cfg(windows)]
    #[test]
    fn inbox_round_trip_for_this_account() {
        let dir = std::env::temp_dir().join(format!(
            "pneumatic-monitor-inbox-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let me = winsec::current_sid().unwrap();
        let target = format!("pneumatic-monitor-test/inbox-{}", std::process::id());
        let id = queue(&dir, &me, InboxOp::Set, &target, "reader", "pa55-word").unwrap();
        // the item on disk does not contain the secret in clear
        let raw = std::fs::read_to_string(dir.join(format!("{id}.cred"))).unwrap();
        assert!(!raw.contains("pa55-word"));
        // an item for another account is left alone
        let other = queue(&dir, "S-1-5-21-1-2-3-4", InboxOp::Set, &target, "x", "y").unwrap();

        let done = import_inbox(&dir);
        assert_eq!(done.len(), 1, "{done:?}");
        let r = wait_result(&dir, &id, Duration::ZERO).unwrap().unwrap();
        assert!(r.ok, "{}", r.message);
        let c = winsec::cred_read(&target).unwrap().unwrap();
        assert_eq!(
            (c.user.as_str(), c.secret.as_str()),
            ("reader", "pa55-word")
        );
        assert!(dir.join(format!("{other}.cred")).exists());

        let id = queue(&dir, &me, InboxOp::Delete, &target, "", "").unwrap();
        import_inbox(&dir);
        assert!(wait_result(&dir, &id, Duration::ZERO).unwrap().unwrap().ok);
        assert!(winsec::cred_read(&target).unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
