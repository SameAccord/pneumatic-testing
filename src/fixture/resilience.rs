//! A ward board for the resilience drills (synthetic data): it polls `/api/board` every
//! `?every=` ms (default 1000) and shows a census count with its "as of" time.
//!
//! - default: when a poll fails it shows a banner, "Connection lost: data may be out of
//!   date", and greys the data out, which is what a drill wants to see;
//! - `?silent=1`: when a poll fails it keeps showing the old data, with no sign of trouble
//!   (the failure a drill must catch);
//! - `?leak=1`: every poll leaves DOM nodes, a retained array and an event listener behind
//!   (what the long-shift drill must catch).

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Resp, resp};

static POLLS: AtomicU64 = AtomicU64::new(0);

pub(super) fn route(path: &str, html: &dyn Fn(&str) -> Vec<u8>) -> Option<Resp> {
    match path {
        "/board" => Some(resp(
            "200 OK",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            html(BOARD),
        )),
        "/api/board" => {
            let n = POLLS.fetch_add(1, Ordering::Relaxed) + 1;
            let body = format!(
                r#"{{"census":{},"as_of":"{}"}}"#,
                100 + n,
                crate::resilience::utc_text(std::time::SystemTime::now())
            );
            Some(resp(
                "200 OK",
                "application/json",
                "Cache-Control: no-store\r\n",
                body,
            ))
        }
        _ => None,
    }
}

const BOARD: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Ward board</title>
<link rel="icon" href="data:,">
/*STYLE*/
<style>
#offline{display:none;background:#fde2e1;color:#7a1712;padding:8px;margin:8px 0}
.dim{opacity:.45}
#junk{display:none}
</style></head>
<body>
<h1>Ward board</h1>
<div id="offline" role="alert"></div>
<p>Census: <strong id="census"></strong></p>
<p>Updated <time id="as-of"></time></p>
<div id="junk"></div>
<script>
(function () {
  const q = new URLSearchParams(location.search);
  const silent = q.has('silent'), leak = q.has('leak');
  const every = +(q.get('every') || 1000);
  // a request timeout on the page's timers; 0 turns it off (a sped-up clock shrinks it)
  const limit = q.has('timeout') ? +q.get('timeout') : Math.max(800, every * 2);
  const census = document.getElementById('census');
  const asOf = document.getElementById('as-of');
  const offline = document.getElementById('offline');
  const junk = document.getElementById('junk');
  const kept = [];
  let busy = false;
  async function load() {
    if (busy) return;
    busy = true;
    const ctl = new AbortController();
    const t = limit > 0 ? setTimeout(() => ctl.abort(), limit) : null;
    try {
      const r = await fetch('/api/board', { cache: 'no-store', signal: ctl.signal });
      if (!r.ok) throw new Error('HTTP ' + r.status);
      const j = await r.json();
      census.textContent = j.census;
      asOf.setAttribute('datetime', j.as_of);
      asOf.textContent = new Date(j.as_of).toLocaleTimeString();
      offline.style.display = 'none';
      census.classList.remove('dim');
      if (leak) {
        for (let i = 0; i < 50; i++) {
          const d = document.createElement('div');
          d.textContent = 'row ' + j.census + ' ' + i;
          junk.appendChild(d);
        }
        kept.push(new Array(20000).fill(j.census));
        window.addEventListener('resize', () => kept.length);
      }
    } catch (e) {
      if (!silent) {
        offline.textContent = 'Connection lost: data may be out of date.';
        offline.style.display = 'block';
        census.classList.add('dim');
      }
    } finally {
      if (t) clearTimeout(t);
      busy = false;
    }
  }
  load();
  setInterval(load, every);
})();
</script></body></html>"#;
