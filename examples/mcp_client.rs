//! Minimal MCP stdio client: starts a server, runs initialize + tools/list, then optional tool
//! calls given as JSON on the command line. Used to test pneumatic-mcp (and other MCP servers)
//! end to end.
//!
//! ```text
//! cargo run --example mcp_client -- target/release/pneumatic-mcp -- '{"name":"browser_navigate","arguments":{"url":"http://127.0.0.1:8099/"}}'
//! ```
//!
//! Environment: MCP_REPEAT_LIST=N repeats tools/list N more times (to time it), MCP_HOLD=S waits
//! S seconds after the last call before closing the server's stdin.

use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

struct Client {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn send(&mut self, msg: &Value) -> Result<()> {
        writeln!(self.stdin, "{msg}")?;
        self.stdin.flush()?;
        Ok(())
    }

    fn notify(&mut self, method: &str) -> Result<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }))
    }

    /// Send a request and wait for the response with its id (skipping notifications).
    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let mut line = String::new();
        loop {
            line.clear();
            if self.stdout.read_line(&mut line)? == 0 {
                bail!("server closed stdout");
            }
            let r: Value = serde_json::from_str(line.trim())
                .with_context(|| format!("not JSON from the server: {}", line.trim()))?;
            if r.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(r);
            }
        }
    }
}

fn env_num(name: &str) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

/// The server's own CPU time (Linux): utime + stime from /proc, in seconds.
fn server_cpu(pid: u32) -> Option<(f64, f64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    // clock ticks; 100 per second on every Linux this runs on
    let tick = 100.0;
    Some((
        f.get(11)?.parse::<f64>().ok()? / tick,
        f.get(12)?.parse::<f64>().ok()? / tick,
    ))
}

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (server, calls) = match argv.iter().position(|a| a == "--") {
        Some(i) => (&argv[..i], &argv[i + 1..]),
        None => (&argv[..], &argv[..0]),
    };
    let Some((program, args)) = server.split_first() else {
        bail!("usage: mcp_client SERVER [ARGS...] [-- TOOL_CALL_JSON...]");
    };
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let mut c = Client {
        stdin: child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?,
        stdout: BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?),
        next_id: 0,
    };

    let init = c.rpc(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "mcp_client", "version": "0" } }),
    )?;
    println!("server: {}", init["result"]["serverInfo"]);
    c.notify("notifications/initialized")?;
    let tools = c.rpc("tools/list", json!({}))?;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
        .unwrap_or_default();
    println!("tools: {}", names.join(", "));
    for _ in 0..env_num("MCP_REPEAT_LIST") as u64 {
        c.rpc("tools/list", json!({}))?;
    }

    for raw in calls {
        let call: Value =
            serde_json::from_str(raw).with_context(|| format!("tool call is not JSON: {raw}"))?;
        let t = Instant::now();
        let r = c.rpc("tools/call", call.clone())?;
        let res = r
            .get("result")
            .or_else(|| r.get("error"))
            .cloned()
            .unwrap_or(Value::Null);
        let flag = if res["isError"] == json!(true) {
            " (error)"
        } else {
            ""
        };
        println!(
            "\n== {}{flag} [{:.2}s]",
            call["name"].as_str().unwrap_or("?"),
            t.elapsed().as_secs_f64()
        );
        match res.get("content").and_then(Value::as_array) {
            Some(content) => {
                for x in content {
                    let text = match x["text"].as_str() {
                        Some(s) => s.to_string(),
                        None => format!(
                            "<{} {} b64 chars>",
                            x["type"].as_str().unwrap_or("?"),
                            x["data"].as_str().map_or(0, str::len)
                        ),
                    };
                    println!("{}", text.chars().take(3000).collect::<String>());
                }
            }
            None => println!("{res}"),
        }
    }

    std::thread::sleep(Duration::from_secs_f64(env_num("MCP_HOLD")));
    if let Some((u, s)) = server_cpu(child.id()) {
        println!("server CPU: user {u:.2}s + sys {s:.2}s");
    }
    drop(c);
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            println!("server did not exit after stdin closed");
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    println!(
        "\nserver exit code: {}",
        status
            .and_then(|s| s.code())
            .map_or("none".into(), |c| c.to_string())
    );
    Ok(())
}
