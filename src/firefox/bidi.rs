//! A WebDriver BiDi connection: JSON commands over one WebSocket, answered by id, plus events.
//!
//! Commands are `{"id", "method", "params"}`; the browser answers `{"type": "success", "id",
//! "result"}` or `{"type": "error", "id", "error", "message"}`, and sends `{"type": "event",
//! "method", "params"}` for anything subscribed with `session.subscribe`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow, bail};
use async_tungstenite::tungstenite::Message;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

pub(crate) struct Bidi {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next: AtomicU64,
    events: broadcast::Sender<Arc<Value>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Bidi {
    pub(crate) async fn connect(url: &str) -> Result<Self> {
        let config = async_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            // screenshots and big pages come back in one message
            .max_message_size(Some(256 << 20))
            .max_frame_size(Some(256 << 20));
        let (ws, _) = async_tungstenite::tokio::connect_async_with_config(url, Some(config))
            .await
            .map_err(|e| anyhow!("connecting to Firefox at {url}: {e}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(256);

        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
            let _ = sink.close(None).await;
        });
        let p = pending.clone();
        let ev = events.clone();
        let reader = tokio::spawn(async move {
            while let Some(Ok(m)) = stream.next().await {
                let text = match m {
                    Message::Text(t) => t.to_string(),
                    Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else {
                    tracing::debug!("bidi: unreadable message");
                    continue;
                };
                dispatch(&p, &ev, v);
            }
            // the browser went away: fail whatever is still waiting
            for (_, tx) in p.lock().unwrap().drain() {
                let _ = tx.send(Err(anyhow!("the Firefox connection closed")));
            }
        });
        Ok(Self {
            out,
            pending,
            next: AtomicU64::new(1),
            events,
            tasks: vec![writer, reader],
        })
    }

    /// Send a command and wait for its result.
    pub(crate) async fn send(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({"id": id, "method": method, "params": params}).to_string();
        if self.out.send(Message::Text(msg.into())).is_err() {
            self.pending.lock().unwrap().remove(&id);
            bail!("the Firefox connection is closed");
        }
        // dropping the future (a caller's timeout) forgets the id: a late answer is ignored
        let _forget = Forget(&self.pending, id);
        let r = rx
            .await
            .map_err(|_| anyhow!("the Firefox connection closed"))?;
        r.map_err(|e| e.context(method.to_string()))
    }

    /// Events from now on (`{"method", "params"}`), for whatever is subscribed.
    pub(crate) fn events(&self) -> broadcast::Receiver<Arc<Value>> {
        self.events.subscribe()
    }
}

impl Drop for Bidi {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

struct Forget<'a>(&'a Pending, u64);
impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

fn dispatch(pending: &Pending, events: &broadcast::Sender<Arc<Value>>, v: Value) {
    match v.get("type").and_then(Value::as_str) {
        Some("event") => {
            let _ = events.send(Arc::new(v));
        }
        Some(kind) => {
            let Some(id) = v.get("id").and_then(Value::as_u64) else {
                // an error about a message the browser could not parse at all
                tracing::debug!("bidi: {}", v["message"].as_str().unwrap_or(""));
                return;
            };
            let Some(tx) = pending.lock().unwrap().remove(&id) else {
                return;
            };
            let r = if kind == "success" {
                Ok(v.get("result").cloned().unwrap_or(Value::Null))
            } else {
                Err(anyhow!(
                    "{}: {}",
                    v["error"].as_str().unwrap_or("error"),
                    v["message"].as_str().unwrap_or("")
                ))
            };
            let _ = tx.send(r);
        }
        None => {}
    }
}

/// A BiDi `RemoteValue` as plain JSON, the way DevTools' `returnByValue` would give it:
/// objects and maps become objects, arrays and sets arrays, dates ISO strings, and values JSON
/// has no room for (`undefined`, `NaN`, functions, DOM nodes, windows) `null`.
pub(crate) fn to_json(v: &Value) -> Value {
    let t = v.get("type").and_then(Value::as_str).unwrap_or("");
    let val = v.get("value");
    match t {
        "string" | "boolean" => val.cloned().unwrap_or(Value::Null),
        "number" => match val {
            Some(Value::Number(n)) => Value::Number(n.clone()),
            Some(Value::String(s)) if s == "-0" => json!(0),
            _ => Value::Null, // NaN, Infinity
        },
        "bigint" => val.cloned().unwrap_or(Value::Null),
        "date" => val.cloned().unwrap_or(Value::Null),
        "array" | "set" => Value::Array(
            val.and_then(Value::as_array)
                .map(|a| a.iter().map(to_json).collect())
                .unwrap_or_default(),
        ),
        "object" | "map" => {
            let mut m = serde_json::Map::new();
            for pair in val.and_then(Value::as_array).into_iter().flatten() {
                let (Some(k), Some(x)) = (pair.get(0), pair.get(1)) else {
                    continue;
                };
                let key = match k {
                    Value::String(s) => s.clone(),
                    other => match to_json(other) {
                        Value::String(s) => s,
                        j => j.to_string(),
                    },
                };
                m.insert(key, to_json(x));
            }
            Value::Object(m)
        }
        "regexp" => val
            .map(|r| {
                json!(format!(
                    "/{}/{}",
                    r["pattern"].as_str().unwrap_or(""),
                    r["flags"].as_str().unwrap_or("")
                ))
            })
            .unwrap_or(Value::Null),
        // a DOM node or window comes back as an object in DevTools' by-value mode
        "node" | "window" => json!({}),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_values_become_plain_json() {
        let v = json!({"type": "object", "value": [
            ["ok", {"type": "boolean", "value": true}],
            ["n", {"type": "number", "value": 2.5}],
            ["nan", {"type": "number", "value": "NaN"}],
            ["u", {"type": "undefined"}],
            ["list", {"type": "array", "value": [{"type": "string", "value": "a"}, {"type": "null"}]}],
            ["inner", {"type": "map", "value": [[{"type": "string", "value": "k"}, {"type": "number", "value": 1}]]}],
            ["el", {"type": "node", "sharedId": "x"}],
        ]});
        assert_eq!(
            to_json(&v),
            json!({"ok": true, "n": 2.5, "nan": null, "u": null, "list": ["a", null],
                   "inner": {"k": 1}, "el": {}})
        );
        assert_eq!(to_json(&json!({"type": "number", "value": "-0"})), json!(0));
        assert_eq!(
            to_json(&json!({"type": "regexp", "value": {"pattern": "a+", "flags": "i"}})),
            json!("/a+/i")
        );
    }

    #[test]
    fn answers_reach_their_command_and_events_go_to_subscribers() {
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, mut rx_ev) = broadcast::channel(4);
        let (tx1, mut rx1) = oneshot::channel();
        let (tx2, mut rx2) = oneshot::channel();
        pending.lock().unwrap().insert(1, tx1);
        pending.lock().unwrap().insert(2, tx2);
        dispatch(
            &pending,
            &events,
            json!({"type": "success", "id": 1, "result": {"a": 1}}),
        );
        dispatch(
            &pending,
            &events,
            json!({"type": "error", "id": 2, "error": "no such frame", "message": "gone"}),
        );
        dispatch(
            &pending,
            &events,
            json!({"type": "event", "method": "log.entryAdded", "params": {}}),
        );
        assert_eq!(rx1.try_recv().unwrap().unwrap(), json!({"a": 1}));
        let e = rx2.try_recv().unwrap().unwrap_err().to_string();
        assert_eq!(e, "no such frame: gone");
        assert_eq!(rx_ev.try_recv().unwrap()["method"], "log.entryAdded");
        assert!(pending.lock().unwrap().is_empty());
    }
}
