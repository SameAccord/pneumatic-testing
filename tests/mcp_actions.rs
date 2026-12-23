//! pneumatic-mcp's action tools end to end over stdio (as Claude Code calls them), with every
//! kind of selector an agent is handed: a snapshot ref, CSS, role=, label=, a selector into a
//! frame, and `ocr=` for a word drawn on a canvas below the fold. The page (the fixture app's
//! `/actions`) writes what each action did into `#log`, and the test checks it.
//!
//! The library has its own tests for each of these; this one catches what only the server
//! does on top (waiting for the target before acting, describing it for the recording). Such a
//! wait once read the screen without scrolling, so `ocr=` text below the fold timed out after
//! 30 s although browser_ocr had just handed out its selector.
#![cfg(feature = "mcp")]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

struct Mcp {
    _child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: u64,
}

impl Mcp {
    async fn start(out_dir: &Path) -> Mcp {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pneumatic-mcp"));
        cmd.args(["--output-dir", &out_dir.display().to_string()])
            .arg("--no-startup-cleanup");
        // Ubuntu's AppArmor rules stop Chrome's sandbox for unprivileged users on CI
        if std::env::var_os("CI").is_some() && cfg!(target_os = "linux") {
            cmd.arg("--no-sandbox");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("start pneumatic-mcp");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut m = Mcp {
            _child: child,
            stdin,
            out,
            next: 1,
        };
        let init = m
            .request(
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "actions-test", "version": "1"}}),
            )
            .await;
        assert!(init.get("result").is_some(), "{init}");
        m.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        m
    }

    async fn send(&mut self, v: Value) {
        let mut line = serde_json::to_vec(&v).unwrap();
        line.push(b'\n');
        self.stdin.write_all(&line).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let mut line = String::new();
            let n = tokio::time::timeout(Duration::from_secs(90), self.out.read_line(&mut line))
                .await
                .expect("pneumatic-mcp answered in time")
                .unwrap();
            assert!(n > 0, "pneumatic-mcp closed its output");
            let v: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
        }
    }

    /// Call a tool; returns (is_error, all its text).
    async fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let v = self
            .request("tools/call", json!({"name": tool, "arguments": args}))
            .await;
        let r = &v["result"];
        let text = r["content"]
            .as_array()
            .map(|c| {
                c.iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|| v.to_string());
        (r["isError"].as_bool().unwrap_or(false), text)
    }

    async fn ok(&mut self, tool: &str, args: Value) -> String {
        let (err, text) = self.call(tool, args.clone()).await;
        assert!(!err, "{tool} {args} failed: {text}");
        text
    }

    /// What the page logged last.
    async fn log(&mut self) -> String {
        let t = self
            .ok(
                "browser_evaluate",
                json!({"function": "() => document.getElementById('log').textContent"}),
            )
            .await;
        t.trim().trim_matches('"').to_string()
    }

    /// Back to a fresh page at the top, so every case starts the same way.
    async fn fresh(&mut self, app: &str) {
        self.ok("browser_navigate", json!({"url": format!("{app}/actions")}))
            .await;
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pneumatic-mcp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The ref a snapshot gave the element on the line containing `needle`.
fn ref_for(snapshot: &str, needle: &str) -> String {
    let line = snapshot
        .lines()
        .find(|l| l.contains(needle) && l.contains("[ref="))
        .unwrap_or_else(|| panic!("no ref for {needle:?} in:\n{snapshot}"));
    let at = line.find("[ref=").unwrap() + 5;
    line[at..line[at..].find(']').unwrap() + at].to_string()
}

#[tokio::test]
async fn every_action_tool_with_every_kind_of_selector() {
    let (addr, _server) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let app = format!("http://{addr}");
    let root = scratch("actions");
    let mut mcp = Mcp::start(&root.join("out")).await;

    // clicks: each way of naming the same button, then the one inside a frame
    for (how, target) in [
        ("css", json!({"selector": "#hit"})),
        ("role", json!({"selector": "role=button[name=\"Hit me\"]"})),
        ("text", json!({"selector": "text=Hit me"})),
    ] {
        mcp.fresh(&app).await;
        mcp.ok("browser_click", target).await;
        assert_eq!(mcp.log().await, "clicked Hit me", "click by {how}");
    }
    let snap = mcp
        .ok("browser_navigate", json!({"url": format!("{app}/actions")}))
        .await;
    let r = ref_for(&snap, "button \"Hit me\"");
    mcp.ok("browser_click", json!({"ref": r, "element": "Hit me"}))
        .await;
    assert_eq!(mcp.log().await, "clicked Hit me", "click by snapshot ref");

    mcp.fresh(&app).await;
    mcp.ok(
        "browser_click",
        json!({"selector": "iframe#inner >> enter-frame >> #in"}),
    )
    .await;
    assert_eq!(mcp.log().await, "clicked Inside", "click inside a frame");

    // typing, choosing and hovering
    mcp.fresh(&app).await;
    mcp.ok(
        "browser_type",
        json!({"selector": "label=Note", "text": "ward 4"}),
    )
    .await;
    assert_eq!(mcp.log().await, "typed ward 4", "type by label");
    mcp.ok(
        "browser_select_option",
        json!({"selector": "#colour", "values": ["green"]}),
    )
    .await;
    assert_eq!(mcp.log().await, "chose green", "select by css");
    mcp.ok("browser_hover", json!({"selector": "#hover-me"}))
        .await;
    assert_eq!(mcp.log().await, "hovered", "hover by css");

    // waiting and checking
    mcp.ok(
        "browser_wait_for",
        json!({"selector": "#hover-me", "state": "visible"}),
    )
    .await;
    mcp.ok(
        "browser_expect",
        json!({"kind": "text", "selector": "#log", "value": "hovered"}),
    )
    .await;
    let (err, text) = mcp
        .call(
            "browser_expect",
            json!({"kind": "text", "selector": "#log", "value": "something else", "timeout_s": 1}),
        )
        .await;
    assert!(err, "a wrong expectation must fail: {text}");

    // a word drawn on a canvas below the fold: only reading the screen finds it
    mcp.fresh(&app).await;
    let ocr = r#"#board >> ocr="Proceed""#;
    match pneumatic::ocr::check_available(None) {
        Ok(()) => {
            let read = mcp
                .ok(
                    "browser_ocr",
                    json!({"selector": "#board", "find": "\"Proceed\""}),
                )
                .await;
            assert!(
                read.contains(ocr),
                "browser_ocr hands out the selector: {read}"
            );
            // back to the top: the click itself must scroll the canvas into view
            mcp.ok(
                "browser_evaluate",
                json!({"function": "() => scrollTo(0, 0)"}),
            )
            .await;
            mcp.ok("browser_click", json!({"selector": ocr})).await;
            assert_eq!(mcp.log().await, "clicked Proceed", "click by ocr=");
        }
        Err(why) => {
            // no OCR here: the tool says why at once rather than timing out
            let (err, text) = mcp.call("browser_click", json!({"selector": ocr})).await;
            assert!(err, "{text}");
            assert!(
                text.contains(&why.to_string()),
                "expected the reason OCR cannot run ({why}), got: {text}"
            );
            eprintln!("ocr= click not checked: {why}");
        }
    }

    mcp.ok("browser_close", json!({})).await;
}
