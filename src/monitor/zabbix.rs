//! Push results to Zabbix the way `zabbix_sender` does (Zabbix trapper items), so a run
//! scheduled by Task Scheduler or cron needs no agent configuration and no time limit from the
//! agent.
//!
//! The usual set-up sends the whole JSON report as one value to a trapper item
//! (`pneumatic.monitor.json`); the template in `contrib/zabbix/` derives every other item (overall
//! status, each check's status, duration and message) from it with JSONPath and discovers
//! the checks automatically. See `docs/monitor.md`.
//!
//! Protocol: `ZBXD`, flags `0x01`, data length and reserved as two little-endian u32, then
//! the JSON request. The server answers in the same framing with
//! `{"response":"success","info":"processed: 1; failed: 0; total: 1; ..."}`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The default trapper key for the whole report.
pub const DEFAULT_KEY: &str = "pneumatic.monitor.json";
pub const DEFAULT_PORT: u16 = 10051;
const MAX_RESPONSE: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// The host name exactly as configured in Zabbix.
    pub host: String,
    pub key: String,
    pub value: String,
    /// Seconds since the Unix epoch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SenderResult {
    pub response: String,
    pub info: String,
    pub processed: u64,
    pub failed: u64,
    pub total: u64,
}

/// `ZBXD\x01` framing around a JSON payload.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + payload.len());
    out.extend_from_slice(b"ZBXD\x01");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Read one framed message.
pub async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut head = [0u8; 13];
    r.read_exact(&mut head)
        .await
        .context("reading the Zabbix response header")?;
    if &head[..4] != b"ZBXD" {
        bail!("not a Zabbix response (no ZBXD header): is this the trapper port (10051)?");
    }
    let flags = head[4];
    if flags & 0x02 != 0 {
        bail!(
            "the Zabbix server sent a compressed response, which pneumatic-monitor does not read"
        );
    }
    if flags & 0x04 != 0 {
        bail!(
            "the Zabbix server sent a large-packet response, which pneumatic-monitor does not read"
        );
    }
    let len = u32::from_le_bytes([head[5], head[6], head[7], head[8]]) as usize;
    if len > MAX_RESPONSE {
        bail!("Zabbix response too large ({len} bytes)");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .await
        .context("reading the Zabbix response")?;
    Ok(body)
}

/// `processed: 1; failed: 0; total: 1; seconds spent: 0.000055`
pub fn parse_info(info: &str) -> (u64, u64, u64) {
    let get = |k: &str| {
        info.split(';')
            .filter_map(|p| p.split_once(':'))
            .find(|(n, _)| n.trim().eq_ignore_ascii_case(k))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    (get("processed"), get("failed"), get("total"))
}

/// `host`, `host:port`, `[v6]:port`.
pub fn server_addr(s: &str) -> String {
    let s = s.trim();
    if s.starts_with('[') {
        if s.contains("]:") {
            s.to_string()
        } else {
            format!("{s}:{DEFAULT_PORT}")
        }
    } else if s.matches(':').count() == 1 {
        s.to_string()
    } else if s.contains(':') {
        format!("[{s}]:{DEFAULT_PORT}")
    } else {
        format!("{s}:{DEFAULT_PORT}")
    }
}

/// Send values to a Zabbix server or proxy (its trapper port, 10051 by default).
/// Fails when Zabbix rejects any value: usually a host name that does not match Zabbix, or a
/// key with no trapper item on that host.
pub async fn send(server: &str, items: &[Item], timeout: Duration) -> Result<SenderResult> {
    let addr = server_addr(server);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let req = serde_json::json!({
        "request": "sender data",
        "data": items,
        "clock": now,
    });
    let payload = serde_json::to_vec(&req)?;
    let fut = async {
        let mut s = TcpStream::connect(&addr)
            .await
            .with_context(|| format!("connecting to Zabbix at {addr}"))?;
        s.write_all(&frame(&payload)).await?;
        s.flush().await?;
        let body = read_frame(&mut s).await?;
        anyhow::Ok(body)
    };
    let body = tokio::time::timeout(timeout, fut).await.map_err(|_| {
        anyhow!(
            "no answer from Zabbix at {addr} within {} s",
            timeout.as_secs()
        )
    })??;
    let v: serde_json::Value =
        serde_json::from_slice(&body).context("Zabbix answered with something that is not JSON")?;
    let response = v
        .get("response")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let info = v
        .get("info")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let (processed, failed, total) = parse_info(&info);
    let r = SenderResult {
        response,
        info,
        processed,
        failed,
        total,
    };
    if r.response != "success" {
        bail!("Zabbix did not accept the data: {} {}", r.response, r.info);
    }
    if r.failed > 0 {
        bail!(
            "Zabbix rejected {} of {} value(s) ({}): check that the host name matches the host in Zabbix exactly and that it has a trapper item with this key (the pneumatic-monitor template adds one)",
            r.failed,
            r.total,
            r.info
        );
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        let f = frame(b"{}");
        assert_eq!(&f[..5], b"ZBXD\x01");
        assert_eq!(u32::from_le_bytes([f[5], f[6], f[7], f[8]]), 2);
        assert_eq!(u32::from_le_bytes([f[9], f[10], f[11], f[12]]), 0);
        assert_eq!(&f[13..], b"{}");
    }

    #[test]
    fn info_line() {
        assert_eq!(
            parse_info("processed: 3; failed: 1; total: 4; seconds spent: 0.000055"),
            (3, 1, 4)
        );
        assert_eq!(parse_info(""), (0, 0, 0));
    }

    #[test]
    fn addresses() {
        assert_eq!(server_addr("zbx.example.test"), "zbx.example.test:10051");
        assert_eq!(
            server_addr("zbx.example.test:10052"),
            "zbx.example.test:10052"
        );
        assert_eq!(server_addr("::1"), "[::1]:10051");
        assert_eq!(server_addr("[::1]:10055"), "[::1]:10055");
    }
}
