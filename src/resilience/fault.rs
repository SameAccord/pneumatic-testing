//! The faults a drill can inject, and how each is undone.
//!
//! | `kind` | What breaks | Needs |
//! |---|---|---|
//! | `proxy` | the link through a [`FaultProxy`]: `cut`, `refuse`, `blackhole`, `latency`, `loss` | the app (or browser) connecting through the proxy |
//! | `offline` | the test browser's network, for `for` | nothing |
//! | `network` | the test browser's network is slowed ([`crate::emulation::network`] presets or custom) | nothing |
//! | `drop_live_connection` | the page's Blazor / SignalR WebSocket is closed under it | the circuit hook (on by default) |
//! | `sql_kill` | SQL Server ends the app's sessions (`KILL`), as a restart or a DBA would | feature `mssql`, `ALTER ANY CONNECTION` |
//! | `sql_failover` | a planned Always On failover to the replica `connection` points at | feature `mssql`, `ALTER AVAILABILITY GROUP` |
//! | `iis_recycle` | the IIS application pool recycles (PowerShell, optionally on another machine) | Windows, WebAdministration, rights on the web server |
//! | `command` | anything else: `run` a command, and `restore` with another one | |
//!
//! Faults that act on shared servers (`sql_kill`, `sql_failover`, `iis_recycle`, `command`)
//! are *disruptive*: a drill runs them only when allowed to (`pneumatic-drill --allow-disruptive`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::proxy::{FaultProxy, FaultRequest, ProxyFault, ProxyStatus};
#[cfg(feature = "mssql")]
use super::sqlops;
use super::sqlops::SessionFilter;
use crate::dbcheck::{Dur, fmt_duration};
use crate::emulation::NetworkConditions;
use crate::tab::Tab;

/// One fault. See the module docs.
///
/// Unknown keys are refused: a misspelled `database` would end sessions in every database, a
/// misspelled `restore` would leave the fault in place. serde cannot do that for a tagged enum
/// with flattened parts, so [`check_keys`] does it first (`remote = "Self"` makes the derived
/// code callable from the hand-written impls below).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self", tag = "kind", rename_all = "snake_case")]
pub enum Fault {
    Proxy {
        /// a name from the drill's `proxies`
        proxy: String,
        #[serde(flatten)]
        fault: ProxyFault,
        #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
        duration: Option<Dur>,
    },
    Offline {
        #[serde(rename = "for")]
        duration: Dur,
    },
    Network {
        network: NetworkConditions,
        #[serde(rename = "for")]
        duration: Dur,
    },
    DropLiveConnection,
    SqlKill {
        /// connection name (default `default`); the login needs ALTER ANY CONNECTION
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(flatten)]
        filter: SessionFilter,
    },
    SqlFailover {
        /// connection to the secondary replica that is to become primary
        connection: String,
        availability_group: String,
        /// connection to the current primary, to fail back to it after the scenario
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fail_back: Option<String>,
    },
    IisRecycle {
        app_pool: String,
        /// the web server, when it is not this machine (PowerShell remoting)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        computer: Option<String>,
    },
    Command {
        run: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        restore: Vec<String>,
        #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
        duration: Option<Dur>,
        /// how long each command may take (default 2m)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<Dur>,
    },
}

impl Serialize for Fault {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}

impl<'de> Deserialize<'de> for Fault {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error;
        let v = serde_json::Value::deserialize(d)?;
        check_keys(&v).map_err(D::Error::custom)?;
        Self::deserialize(v).map_err(D::Error::custom)
    }
}

/// Refuse a key the fault's `kind` does not have. An unknown kind is left to serde, which
/// lists the ones there are.
fn check_keys(v: &serde_json::Value) -> Result<()> {
    let kind = v["kind"].as_str().unwrap_or("");
    let known: &[&str] = match kind {
        "proxy" => &["proxy", "action", "latency", "jitter", "percent", "for"],
        "offline" => &["for"],
        "network" => &["network", "for"],
        "drop_live_connection" => &[],
        "sql_kill" => &[
            "connection",
            "program_name",
            "login",
            "database",
            "host_name",
        ],
        "sql_failover" => &["connection", "availability_group", "fail_back"],
        "iis_recycle" => &["app_pool", "computer"],
        "command" => &["run", "restore", "for", "timeout"],
        _ => return Ok(()),
    };
    let unknown = v
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .find(|k| *k != "kind" && !known.contains(&k.as_str()));
    match unknown {
        Some(k) => bail!("fault `{kind}` has no `{k}` (it has: {})", known.join(", ")),
        None => Ok(()),
    }
}

impl Fault {
    /// Acts on shared servers rather than only on the test's own browser or proxy.
    pub fn is_disruptive(&self) -> bool {
        matches!(
            self,
            Self::SqlKill { .. }
                | Self::SqlFailover { .. }
                | Self::IisRecycle { .. }
                | Self::Command { .. }
        )
    }

    /// Acts once (nothing to undo after a while), rather than lasting.
    pub fn is_one_shot(&self) -> bool {
        match self {
            Self::Proxy { fault, .. } => fault.is_one_shot(),
            Self::DropLiveConnection
            | Self::SqlKill { .. }
            | Self::SqlFailover { .. }
            | Self::IisRecycle { .. } => true,
            Self::Command {
                restore, duration, ..
            } => restore.is_empty() && duration.is_none(),
            Self::Offline { .. } | Self::Network { .. } => false,
        }
    }

    /// How long it lasts, when it says.
    pub fn lasts(&self) -> Option<Duration> {
        match self {
            Self::Proxy { duration, .. } | Self::Command { duration, .. } => duration.map(|d| d.0),
            Self::Offline { duration } | Self::Network { duration, .. } => Some(duration.0),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        let lasting = |d: Option<Duration>| {
            d.map(|d| format!(" for {}", fmt_duration(d)))
                .unwrap_or_default()
        };
        match self {
            Self::Proxy { proxy, fault, .. } => {
                format!(
                    "proxy `{proxy}`: {}{}",
                    fault.describe(),
                    lasting(self.lasts())
                )
            }
            Self::Offline { duration } => {
                format!("browser offline for {}", fmt_duration(duration.0))
            }
            Self::Network { network, duration } => format!(
                "browser network {} for {}",
                network.describe(),
                fmt_duration(duration.0)
            ),
            Self::DropLiveConnection => "live connection (WebSocket) dropped".into(),
            Self::SqlKill { filter, .. } => format!("SQL sessions ended ({})", filter.describe()),
            Self::SqlFailover {
                availability_group, ..
            } => format!("Always On failover of {availability_group}"),
            Self::IisRecycle { app_pool, computer } => format!(
                "IIS app pool {app_pool} recycled{}",
                computer
                    .as_ref()
                    .map(|c| format!(" on {c}"))
                    .unwrap_or_default()
            ),
            Self::Command { run, .. } => format!(
                "command `{}`{}",
                run.first().map(String::as_str).unwrap_or(""),
                lasting(self.lasts())
            ),
        }
    }

    pub fn validate(&self, proxies: &HashMap<String, ProxyHandle>) -> Result<()> {
        match self {
            Self::Proxy { proxy, .. } if !proxies.contains_key(proxy) => {
                bail!("no proxy named {proxy:?} in `proxies`")
            }
            Self::SqlKill { filter, .. } => filter.query().map(|_| ()),
            Self::SqlFailover {
                availability_group, ..
            } => super::sqlops::quote_name(availability_group).map(|_| ()),
            Self::IisRecycle { app_pool, computer } => {
                plain_name(app_pool, "app_pool")?;
                if let Some(c) = computer {
                    plain_name(c, "computer")?;
                }
                Ok(())
            }
            Self::Command { run, .. } if run.is_empty() => bail!("command: `run` is empty"),
            _ => Ok(()),
        }
    }
}

/// Names that go into a PowerShell command line: letters, digits, space, `.`, `_`, `-`.
fn plain_name(s: &str, what: &str) -> Result<()> {
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
    {
        bail!("{what} {s:?}: only letters, digits, spaces, `.`, `_` and `-` are allowed");
    }
    Ok(())
}

/// The PowerShell command that recycles an app pool, here or on `computer`.
pub fn iis_recycle_command(app_pool: &str, computer: Option<&str>) -> Result<Vec<String>> {
    plain_name(app_pool, "app_pool")?;
    let inner = format!("Import-Module WebAdministration; Restart-WebAppPool -Name '{app_pool}'");
    let script = match computer {
        Some(c) => {
            plain_name(c, "computer")?;
            format!(
                "Invoke-Command -ComputerName '{c}' -ErrorAction Stop -ScriptBlock {{ {inner} }}"
            )
        }
        None => inner,
    };
    Ok(vec![
        "powershell".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        format!("$ErrorActionPreference = 'Stop'; {script}"),
    ])
}

/// A proxy started by the drill, or one running elsewhere with a control port.
#[derive(Clone)]
pub enum ProxyHandle {
    Local(Arc<FaultProxy>),
    Remote {
        control: String,
        token: Option<String>,
    },
}

impl ProxyHandle {
    pub async fn set(&self, req: &FaultRequest) -> Result<ProxyStatus> {
        match self {
            Self::Local(p) => {
                p.set(req)?;
                Ok(p.status())
            }
            Self::Remote { control, token } => {
                let body = serde_json::to_string(req)?;
                super::proxy::control(control, "POST", "/fault", Some(&body), token.as_deref())
                    .await
            }
        }
    }

    pub async fn clear(&self) -> Result<ProxyStatus> {
        match self {
            Self::Local(p) => {
                p.clear();
                Ok(p.status())
            }
            Self::Remote { control, token } => {
                super::proxy::control(control, "POST", "/clear", None, token.as_deref()).await
            }
        }
    }

    pub async fn status(&self) -> Result<ProxyStatus> {
        match self {
            Self::Local(p) => Ok(p.status()),
            Self::Remote { control, token } => {
                super::proxy::control(control, "GET", "/status", None, token.as_deref()).await
            }
        }
    }
}

/// What a fault needs from the drill.
pub struct Env<'a> {
    pub tab: &'a Tab,
    pub proxies: &'a HashMap<String, ProxyHandle>,
    /// connection name → connection string
    pub connection: &'a (dyn Fn(&str) -> Result<String> + Send + Sync),
    /// how long a fault stays that does not say so itself
    pub lasts: Duration,
}

/// How much longer than the drill needs a fault on a remote proxy may stay.
const REMOTE_GRACE: Duration = Duration::from_secs(60);

/// An injected fault: what happened, and how to put things back.
pub struct Injected {
    pub note: String,
    undo: Undo,
}

/// A fault that failed half-way and could not be put back: whatever it broke is still broken.
#[derive(Debug)]
pub struct NotPutBack(pub String);

impl std::fmt::Display for NotPutBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotPutBack {}

#[derive(Clone)]
enum Undo {
    Nothing,
    Proxy(String),
    Online,
    Network(NetworkConditions),
    Command(Vec<String>, Duration),
    #[allow(dead_code)] // built only with mssql
    FailBack {
        connection: String,
        group: String,
    },
}

impl Injected {
    /// Whether [`Injected::undo`] has anything to do before the scenario ends (a fail-back
    /// waits for the end instead).
    pub fn restores_early(&self) -> bool {
        !matches!(self.undo, Undo::Nothing | Undo::FailBack { .. })
    }
}

/// Break it. When a fault fails after it may have changed something, what the drill file gives
/// to put it back is run before this returns; [`NotPutBack`] when that fails too.
pub async fn inject(f: &Fault, env: &Env<'_>) -> Result<Injected> {
    match f {
        Fault::Proxy {
            proxy,
            fault,
            duration,
        } => {
            let h = env
                .proxies
                .get(proxy)
                .ok_or_else(|| anyhow!("no proxy named {proxy:?}"))?;
            let before = h.status().await.ok();
            // a proxy elsewhere outlives this process: it must heal even if the drill cannot
            // tell it to
            let limit = match h {
                ProxyHandle::Remote { .. } if !fault.is_one_shot() => {
                    Some(Dur(duration.map_or(env.lasts, |d| d.0) + REMOTE_GRACE))
                }
                _ => *duration,
            };
            let st = h
                .set(&FaultRequest {
                    fault: fault.clone(),
                    duration: limit,
                })
                .await?;
            let note = match fault {
                ProxyFault::Cut | ProxyFault::Refuse => format!(
                    "{} open connection(s) reset",
                    before.map(|b| b.active).unwrap_or(st.active)
                ),
                _ => format!("{} connection(s) open through the proxy", st.active),
            };
            Ok(Injected {
                note,
                undo: if fault.is_one_shot() {
                    Undo::Nothing
                } else {
                    Undo::Proxy(proxy.clone())
                },
            })
        }
        Fault::Offline { .. } => {
            env.tab.set_offline(true).await?;
            Ok(Injected {
                note: "browser offline".into(),
                undo: Undo::Online,
            })
        }
        Fault::Network { network, .. } => {
            let prev = env.tab.network();
            env.tab.set_network(network).await?;
            Ok(Injected {
                note: format!("browser network {}", network.describe()),
                undo: Undo::Network(prev),
            })
        }
        Fault::DropLiveConnection => {
            let n = env.tab.eval(DROP_JS).await?.as_i64().unwrap_or(0);
            if n == 0 {
                bail!(
                    "the page has no open Blazor/SignalR WebSocket to drop (is the circuit hook on, and does the app use WebSockets?)"
                );
            }
            Ok(Injected {
                note: format!("{n} WebSocket(s) closed"),
                undo: Undo::Nothing,
            })
        }
        Fault::IisRecycle { app_pool, computer } => {
            let cmd = iis_recycle_command(app_pool, computer.as_deref())?;
            run_command(&cmd, Duration::from_secs(120)).await?;
            Ok(Injected {
                note: format!("app pool {app_pool} recycled"),
                undo: Undo::Nothing,
            })
        }
        Fault::Command {
            run,
            restore,
            timeout,
            ..
        } => {
            let limit = timeout.map_or(Duration::from_secs(120), |d| d.0);
            if let Err(e) = run_command(run, limit).await {
                // it may have done half its work, or all of it and then failed
                if restore.is_empty() {
                    return Err(e);
                }
                return Err(match run_command(restore, limit).await {
                    Ok(()) => e.context("the command failed and was undone with `restore`"),
                    Err(r) => NotPutBack(format!("{e:#}; `restore` failed too: {r:#}")).into(),
                });
            }
            Ok(Injected {
                note: format!("ran `{}`", program(run)),
                undo: if restore.is_empty() {
                    Undo::Nothing
                } else {
                    Undo::Command(restore.clone(), limit)
                },
            })
        }
        Fault::SqlKill { connection, filter } => {
            #[cfg(feature = "mssql")]
            {
                let conn = (env.connection)(connection.as_deref().unwrap_or("default"))?;
                let mut sql = crate::sql::Sql::connect(&conn).await?;
                sqlops::refuse_production(&mut sql).await?;
                let n = sqlops::kill_sessions(&mut sql, filter).await?;
                Ok(Injected {
                    note: if n == 0 {
                        format!(
                            "no session matched ({}): the fault did nothing",
                            filter.describe()
                        )
                    } else {
                        format!("{n} session(s) ended")
                    },
                    undo: Undo::Nothing,
                })
            }
            #[cfg(not(feature = "mssql"))]
            {
                let _ = (connection, filter);
                no_mssql()
            }
        }
        Fault::SqlFailover {
            connection,
            availability_group,
            fail_back,
        } => {
            #[cfg(feature = "mssql")]
            {
                let conn = (env.connection)(connection)?;
                let mut sql = crate::sql::Sql::connect(&conn).await?;
                sqlops::refuse_production(&mut sql).await?;
                let before = sqlops::primary_replica(&mut sql, availability_group).await?;
                let now =
                    match sqlops::failover(&mut sql, availability_group, Duration::from_secs(300))
                        .await
                    {
                        Ok(now) => now,
                        // the server may have failed over although the client saw an error
                        Err(e) => {
                            let Some(c) = fail_back else { return Err(e) };
                            return Err(match go_back(env, c, availability_group).await {
                                Ok(n) => e.context(format!("the failover failed; {n}")),
                                Err(r) => {
                                    NotPutBack(format!("{e:#}; failing back failed too: {r:#}"))
                                        .into()
                                }
                            });
                        }
                    };
                Ok(Injected {
                    note: format!("primary moved from {before} to {now}"),
                    undo: match fail_back {
                        Some(c) => Undo::FailBack {
                            connection: c.clone(),
                            group: availability_group.clone(),
                        },
                        None => Undo::Nothing,
                    },
                })
            }
            #[cfg(not(feature = "mssql"))]
            {
                let _ = (connection, availability_group, fail_back);
                no_mssql()
            }
        }
    }
}

#[cfg(not(feature = "mssql"))]
fn no_mssql() -> Result<Injected> {
    bail!("this build has no SQL Server support: build with `--features mssql`")
}

/// Put it back. Safe to call more than once: nothing is done twice, and what failed is tried
/// again.
pub async fn undo(inj: &mut Injected, env: &Env<'_>) -> Result<Option<String>> {
    let note = put_back(inj.undo.clone(), env).await?;
    inj.undo = Undo::Nothing;
    Ok(note)
}

async fn put_back(u: Undo, env: &Env<'_>) -> Result<Option<String>> {
    match u {
        Undo::Nothing => Ok(None),
        Undo::Proxy(name) => {
            if let Some(h) = env.proxies.get(&name) {
                h.clear().await?;
            }
            Ok(None)
        }
        Undo::Online => {
            env.tab.set_offline(false).await?;
            Ok(None)
        }
        Undo::Network(prev) => {
            env.tab.set_network(&prev).await?;
            Ok(None)
        }
        Undo::Command(cmd, limit) => {
            run_command(&cmd, limit).await?;
            Ok(Some(format!("restored with `{}`", program(&cmd))))
        }
        Undo::FailBack { connection, group } => {
            #[cfg(feature = "mssql")]
            {
                go_back(env, &connection, &group).await.map(Some)
            }
            #[cfg(not(feature = "mssql"))]
            {
                let _ = (connection, group);
                Ok(None)
            }
        }
    }
}

/// Make the replica `connection` points at the primary again.
#[cfg(feature = "mssql")]
async fn go_back(env: &Env<'_>, connection: &str, group: &str) -> Result<String> {
    // the old primary needs a moment to catch up as a secondary
    let conn = (env.connection)(connection)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    loop {
        let mut sql = crate::sql::Sql::connect(&conn).await?;
        let pf = sqlops::preflight(&mut sql, group).await?;
        if pf.is_primary() {
            return Ok(format!("{} is the primary", pf.server));
        }
        match pf.refusal(group) {
            None => {
                let now = sqlops::failover(&mut sql, group, Duration::from_secs(300)).await?;
                return Ok(format!("failed back to {now}"));
            }
            Some(why) if tokio::time::Instant::now() >= deadline => {
                bail!("could not fail back: {why}")
            }
            Some(_) => tokio::time::sleep(Duration::from_secs(5)).await,
        }
    }
}

/// A command as reports show it: the program only, since its arguments can hold a password.
fn program(cmd: &[String]) -> &str {
    cmd.first().map(String::as_str).unwrap_or("")
}

/// Run a command and wait for it; a non-zero exit is an error with the end of its output
/// (masked).
pub async fn run_command(cmd: &[String], limit: Duration) -> Result<()> {
    let (prog, args) = cmd.split_first().ok_or_else(|| anyhow!("empty command"))?;
    let child = tokio::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(limit, child)
        .await
        .map_err(|_| anyhow!("`{prog}` did not finish within {}", fmt_duration(limit)))?
        .with_context(|| format!("starting `{prog}`"))?;
    if !out.status.success() {
        let mut text = String::from_utf8_lossy(&out.stderr).to_string();
        if text.trim().is_empty() {
            text = String::from_utf8_lossy(&out.stdout).to_string();
        }
        let tail: String = text
            .trim()
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        bail!(
            "`{prog}` failed ({}): {}",
            out.status,
            crate::leaks::mask_secrets(&tail)
        );
    }
    Ok(())
}

/// Close the page's live Blazor/SignalR sockets the way a lost connection would end them
/// (code 4000, not a clean 1000), so the client's reconnect logic runs.
const DROP_JS: &str = r#"(() => {
  const live = window.__pneumaticBlazorSockets || [];
  let n = 0;
  for (const s of live.slice()) {
    if (s.readyState === 0 || s.readyState === 1) { try { s.close(4000, 'pneumatic drill: connection dropped'); n++; } catch (e) {} }
  }
  return n;
})()"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn faults_parse() {
        let f: Fault = serde_json::from_value(json!({
            "kind": "proxy", "proxy": "sql", "action": "blackhole", "for": "30s"
        }))
        .unwrap();
        assert_eq!(
            f,
            Fault::Proxy {
                proxy: "sql".into(),
                fault: ProxyFault::Blackhole,
                duration: Some(Dur(Duration::from_secs(30)))
            }
        );
        assert!(!f.is_one_shot());
        assert!(!f.is_disruptive());
        assert_eq!(
            f.describe(),
            "proxy `sql`: blackhole (connections open, nothing moves) for 30s"
        );

        let k: Fault = serde_json::from_value(json!({
            "kind": "sql_kill", "program_name": "DowntimeApp"
        }))
        .unwrap();
        assert!(k.is_disruptive() && k.is_one_shot());
        assert!(k.describe().contains("DowntimeApp"));

        let n: Fault = serde_json::from_value(json!({
            "kind": "network", "network": "hospital-wifi", "for": "1m"
        }))
        .unwrap();
        assert_eq!(n.lasts(), Some(Duration::from_secs(60)));

        let c: Fault = serde_json::from_value(json!({
            "kind": "command", "run": ["clumsy.exe", "--drop", "on"], "restore": ["taskkill", "/im", "clumsy.exe"], "for": "45s"
        }))
        .unwrap();
        assert!(!c.is_one_shot());
        assert!(serde_json::from_value::<Fault>(json!({ "kind": "unplug_server" })).is_err());
    }

    #[test]
    fn misspelled_keys_are_refused() {
        for bad in [
            json!({ "kind": "sql_kill", "login": "app", "databse": "Test" }),
            json!({ "kind": "command", "run": ["x"], "restroe": ["y"] }),
            json!({ "kind": "sql_failover", "connection": "b", "availability_group": "AG", "failback": "a" }),
            json!({ "kind": "proxy", "proxy": "sql", "action": "cut", "fro": "3s" }),
            json!({ "kind": "offline", "for": "3s", "while": "x" }),
            json!({ "kind": "network", "network": "3g", "for": "3s", "x": 1 }),
            json!({ "kind": "drop_live_connection", "for": "3s" }),
            json!({ "kind": "iis_recycle", "app_pool": "P", "host": "web01" }),
        ] {
            let e = serde_json::from_value::<Fault>(bad.clone()).unwrap_err();
            assert!(e.to_string().contains("has no `"), "{bad}: {e}");
        }
        // and what is written can be read again
        for good in [
            json!({ "kind": "proxy", "proxy": "sql", "action": "latency", "latency": "1s", "jitter": "100ms", "for": "3s" }),
            json!({ "kind": "proxy", "proxy": "sql", "action": "loss", "percent": 5.0 }),
            json!({ "kind": "sql_kill", "connection": "a", "program_name": "p", "login": "l", "database": "d", "host_name": "h" }),
            json!({ "kind": "sql_failover", "connection": "b", "availability_group": "AG", "fail_back": "a" }),
            json!({ "kind": "command", "run": ["x"], "restore": ["y"], "for": "3s", "timeout": "1m" }),
            json!({ "kind": "iis_recycle", "app_pool": "P", "computer": "web01" }),
        ] {
            let f: Fault = serde_json::from_value(good).unwrap();
            let again: Fault = serde_json::from_value(serde_json::to_value(&f).unwrap()).unwrap();
            assert_eq!(f, again);
        }
    }

    #[test]
    fn validation_and_iis_command() {
        let proxies = HashMap::new();
        let f = Fault::Proxy {
            proxy: "nope".into(),
            fault: ProxyFault::Cut,
            duration: None,
        };
        assert!(f.validate(&proxies).is_err());
        let k = Fault::SqlKill {
            connection: None,
            filter: SessionFilter::default(),
        };
        assert!(k.validate(&proxies).is_err());
        let bad = Fault::IisRecycle {
            app_pool: "x'; Stop-Computer".into(),
            computer: None,
        };
        assert!(bad.validate(&proxies).is_err());
        let cmd = iis_recycle_command("Downtime Pool", Some("web01.lab")).unwrap();
        assert_eq!(cmd[0], "powershell");
        assert!(cmd[4].contains("Invoke-Command -ComputerName 'web01.lab'"));
        assert!(cmd[4].contains("Restart-WebAppPool -Name 'Downtime Pool'"));
    }

    #[tokio::test]
    async fn commands_report_failures() {
        let (ok, fail) = if cfg!(windows) {
            (
                vec!["cmd".to_string(), "/c".into(), "exit 0".into()],
                vec![
                    "cmd".to_string(),
                    "/c".into(),
                    "echo nope 1>&2 & exit 3".into(),
                ],
            )
        } else {
            (
                vec!["sh".to_string(), "-c".into(), "exit 0".into()],
                vec![
                    "sh".to_string(),
                    "-c".into(),
                    "echo nope >&2; exit 3".into(),
                ],
            )
        };
        run_command(&ok, Duration::from_secs(20)).await.unwrap();
        let e = run_command(&fail, Duration::from_secs(20))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("nope"), "{e}");
    }
}
