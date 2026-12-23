//! Windows Event Log output for pneumatic-monitor (`run --event-log`).
//!
//! Many hospital IT and security teams watch the Windows Event Log, or a SIEM that collects
//! it, rather than Zabbix. Each run can write to the Application log under the source
//! `pneumatic-monitor`:
//!
//! | event ID | when | level |
//! |---|---|---|
//! | 100 / 101 / 102 / 103 | the whole run is OK / WARNING / CRITICAL / UNKNOWN | information / warning / error / error |
//! | 200 / 201 / 202 / 203 | one check became OK / WARNING / CRITICAL / UNKNOWN | the same |
//!
//! In the default `changes` mode only changes are written: a run event when the overall
//! status differs from the previous run's, and a check event for each check whose status
//! changed (a recovery to OK included). The first run writes its run event and an event for
//! each check that is not OK. `all` writes the run event on every run too, as a heartbeat.
//! Messages are the report's own text, already masked: no patient data and no secrets.
//!
//! The source is registered by `pneumatic-monitor install` (and the MSI), pointing at the
//! message file the .NET Framework installs on every supported Windows Server, which shows
//! each event's text as written. Without the registration Windows still records the events,
//! with a note that the description could not be found.

use anyhow::Result;

use super::{CheckResult, RunReport, Status};

/// The event source name.
pub const SOURCE: &str = "pneumatic-monitor";

/// The registry key of the source under the Application log.
pub const SOURCE_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\EventLog\Application\pneumatic-monitor";

/// The .NET Framework's message file: one `%1` message for every event ID.
pub const MESSAGE_FILE: &str =
    r"%SystemRoot%\Microsoft.NET\Framework64\v4.0.30319\EventLogMessages.dll";

/// Windows refuses strings longer than this in one event.
const MAX_CHARS: usize = 31_000;

/// Which runs write events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Changes only (and the first run).
    #[default]
    Changes,
    /// A run event every run, plus check changes.
    All,
}

impl Mode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "changes" | "" => Ok(Mode::Changes),
            "all" => Ok(Mode::All),
            o => anyhow::bail!("--event-log {o}: use changes or all"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Information,
    Warning,
    Error,
}

impl Level {
    fn of(s: Status) -> Self {
        match s {
            Status::Ok => Level::Information,
            Status::Warning => Level::Warning,
            Status::Critical | Status::Unknown => Level::Error,
        }
    }
}

/// One event to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: u32,
    pub level: Level,
    pub message: String,
}

fn code(s: Status) -> u32 {
    s.code() as u32
}

fn check_event(c: &CheckResult, was: Option<Status>, report: &RunReport) -> Event {
    let was = match was {
        Some(w) => format!(", was {}", w.label()),
        None => String::new(),
    };
    Event {
        id: 200 + code(c.status_text),
        level: Level::of(c.status_text),
        message: format!(
            "pneumatic-monitor{} on {}: check `{}` ({}) is {}{was}: {}",
            report
                .name
                .as_deref()
                .map(|n| format!(" [{n}]"))
                .unwrap_or_default(),
            report.host,
            c.name,
            c.kind,
            c.status_text.label(),
            c.message
        ),
    }
}

/// The events one run writes, given the previous run's report (if any).
pub fn events(prev: Option<&RunReport>, now: &RunReport, mode: Mode) -> Vec<Event> {
    let mut out = Vec::new();
    let run_changed = prev.is_none_or(|p| p.status_text != now.status_text);
    if run_changed || mode == Mode::All {
        let was = match prev {
            Some(p) if p.status_text != now.status_text => {
                format!(" (was {})", p.status_text.label())
            }
            _ => String::new(),
        };
        let mut text = now.to_text();
        if let Some(first) = text.lines().next().map(str::to_string) {
            text = text.replacen(&first, &format!("{first}{was}"), 1);
        }
        out.push(Event {
            id: 100 + code(now.status_text),
            level: Level::of(now.status_text),
            message: text,
        });
    }
    for c in &now.checks {
        let before = prev.and_then(|p| p.checks.iter().find(|x| x.name == c.name));
        match before {
            Some(b) if b.status_text != c.status_text => {
                out.push(check_event(c, Some(b.status_text), now))
            }
            Some(_) => {}
            // a check that is new, or the first run: only worth an event when not OK
            None if c.status_text != Status::Ok => out.push(check_event(c, None, now)),
            None => {}
        }
    }
    for e in &mut out {
        if e.message.chars().count() > MAX_CHARS {
            e.message = e.message.chars().take(MAX_CHARS).collect::<String>() + " [cut]";
        }
    }
    out
}

/// Write events to the Application log.
#[cfg(windows)]
pub fn write(events: &[Event]) -> Result<()> {
    use windows_sys::Win32::System::EventLog::{
        DeregisterEventSource, EVENTLOG_ERROR_TYPE, EVENTLOG_INFORMATION_TYPE,
        EVENTLOG_WARNING_TYPE, RegisterEventSourceW, ReportEventW,
    };
    if events.is_empty() {
        return Ok(());
    }
    let source = wide(SOURCE);
    let h = unsafe { RegisterEventSourceW(std::ptr::null(), source.as_ptr()) };
    if h.is_null() {
        anyhow::bail!(
            "opening the Event Log source {SOURCE}: {}",
            std::io::Error::last_os_error()
        );
    }
    let mut failed = None;
    for e in events {
        let msg = wide(&e.message);
        let strings = [msg.as_ptr()];
        let ty = match e.level {
            Level::Information => EVENTLOG_INFORMATION_TYPE,
            Level::Warning => EVENTLOG_WARNING_TYPE,
            Level::Error => EVENTLOG_ERROR_TYPE,
        };
        let ok = unsafe {
            ReportEventW(
                h,
                ty,
                0,
                e.id,
                std::ptr::null_mut(),
                1,
                0,
                strings.as_ptr(),
                std::ptr::null(),
            )
        };
        if ok == 0 && failed.is_none() {
            failed = Some(std::io::Error::last_os_error());
        }
    }
    unsafe { DeregisterEventSource(h) };
    match failed {
        Some(e) => anyhow::bail!("writing to the Event Log: {e}"),
        None => Ok(()),
    }
}

#[cfg(not(windows))]
pub fn write(_events: &[Event]) -> Result<()> {
    anyhow::bail!("--event-log is Windows only; on Linux use the JSON report or syslog")
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Register the source with the message file (needs an elevated prompt). Safe to repeat.
#[cfg(windows)]
pub fn register_source() -> Result<()> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
        RegCloseKey, RegCreateKeyExW, RegSetValueExW,
    };
    let key = wide(SOURCE_KEY);
    let mut h: HKEY = std::ptr::null_mut();
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        )
    };
    if r != 0 {
        anyhow::bail!(
            "registering the Event Log source (HKLM\\{SOURCE_KEY}): {}",
            std::io::Error::from_raw_os_error(r as i32)
        );
    }
    let file = wide(MESSAGE_FILE);
    let name = wide("EventMessageFile");
    let types = wide("TypesSupported");
    let seven: u32 = 7;
    let r1 = unsafe {
        RegSetValueExW(
            h,
            name.as_ptr(),
            0,
            REG_EXPAND_SZ,
            file.as_ptr().cast(),
            (file.len() * 2) as u32,
        )
    };
    let r2 = unsafe {
        RegSetValueExW(
            h,
            types.as_ptr(),
            0,
            REG_DWORD,
            (&seven as *const u32).cast(),
            4,
        )
    };
    unsafe { RegCloseKey(h) };
    if r1 != 0 || r2 != 0 {
        anyhow::bail!(
            "writing the Event Log source's values: {}",
            std::io::Error::from_raw_os_error(if r1 != 0 { r1 } else { r2 } as i32)
        );
    }
    Ok(())
}

/// Remove the source's registration (needs an elevated prompt). Returns whether it was there.
#[cfg(windows)]
pub fn unregister_source() -> Result<bool> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RegDeleteKeyW};
    let key = wide(SOURCE_KEY);
    let r = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, key.as_ptr()) };
    match r {
        0 => Ok(true),
        2 => Ok(false), // ERROR_FILE_NOT_FOUND
        e => anyhow::bail!(
            "removing the Event Log source: {}",
            std::io::Error::from_raw_os_error(e as i32)
        ),
    }
}

#[cfg(not(windows))]
pub fn register_source() -> Result<()> {
    anyhow::bail!("the Event Log is Windows only")
}

#[cfg(not(windows))]
pub fn unregister_source() -> Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn check(name: &str, s: Status, msg: &str) -> CheckResult {
        CheckResult {
            name: name.into(),
            kind: "http".into(),
            status: s.code(),
            status_text: s,
            message: msg.into(),
            duration_ms: 5,
            details: Value::Null,
        }
    }

    fn report(checks: Vec<CheckResult>) -> RunReport {
        let worst = checks
            .iter()
            .fold(Status::Ok, |w, c| w.worst(c.status_text));
        let mut r = RunReport::failed(Some("ward-a".into()), "x");
        r.checks = checks;
        r.status_text = worst;
        r.status = worst.code();
        r
    }

    #[test]
    fn first_run_writes_the_run_and_what_is_not_ok() {
        let now = report(vec![
            check("home", Status::Ok, "200 in 40 ms"),
            check("signin", Status::Critical, "step 2 failed"),
        ]);
        let ev = events(None, &now, Mode::Changes);
        assert_eq!(ev.len(), 2);
        assert_eq!((ev[0].id, ev[0].level), (102, Level::Error));
        assert!(ev[0].message.contains("CRITICAL"));
        assert_eq!((ev[1].id, ev[1].level), (202, Level::Error));
        assert!(
            ev[1]
                .message
                .contains("check `signin` (http) is CRITICAL: step 2 failed")
        );
        assert!(ev[1].message.contains("[ward-a]"));
    }

    #[test]
    fn a_quiet_run_writes_nothing_in_changes_mode() {
        let a = report(vec![check("home", Status::Ok, "fine")]);
        let b = report(vec![check("home", Status::Ok, "still fine")]);
        assert!(events(Some(&a), &b, Mode::Changes).is_empty());
        // all: a heartbeat every run
        let ev = events(Some(&a), &b, Mode::All);
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].id, ev[0].level), (100, Level::Information));
        assert!(!ev[0].message.contains("(was"));
    }

    #[test]
    fn changes_and_recoveries_are_written() {
        let a = report(vec![
            check("home", Status::Ok, "fine"),
            check("db", Status::Warning, "slow"),
        ]);
        let b = report(vec![
            check("home", Status::Critical, "status 500"),
            check("db", Status::Ok, "fine"),
        ]);
        let ev = events(Some(&a), &b, Mode::Changes);
        let ids: Vec<u32> = ev.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![102, 202, 200]);
        assert!(
            ev[0]
                .message
                .lines()
                .next()
                .unwrap()
                .ends_with("(was WARNING)")
        );
        assert!(ev[1].message.contains("is CRITICAL, was OK: status 500"));
        assert_eq!(ev[2].level, Level::Information);
        assert!(ev[2].message.contains("is OK, was WARNING"));
    }

    #[test]
    fn long_messages_are_cut() {
        let now = report(vec![check("x", Status::Critical, &"a".repeat(40_000))]);
        for e in events(None, &now, Mode::Changes) {
            assert!(e.message.chars().count() <= MAX_CHARS + 6);
        }
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("changes").unwrap(), Mode::Changes);
        assert_eq!(Mode::parse("ALL").unwrap(), Mode::All);
        assert!(Mode::parse("some").is_err());
    }
}
