//! Fixture pages for frames, uploads, drags to record, pop-ups, network waits, shadow DOM, device
//! settings and the request gate. Synthetic content only.

pub(super) const FRAMES: &str = r##"<!doctype html>
<html><head><title>Frames</title>/*STYLE*/<style>iframe{width:100%;height:160px;border:1px solid #ccc}</style></head>
<body><h1>Frames</h1>
<p id="top">Top page</p>
<iframe id="editor" title="Editor" src="/frames/inner"></iframe>
</body></html>"##;

pub(super) const FRAMES_INNER: &str = r##"<!doctype html>
<html><head><title>Inner frame</title></head>
<body>
<label>Name <input id="name"></label>
<button id="save">Save</button>
<p id="out"></p>
<iframe class="preview" title="Preview" srcdoc="&lt;button id=&quot;deep&quot;&gt;Deep&lt;/button&gt;&lt;script&gt;document.getElementById('deep').onclick=e=&gt;e.target.textContent='Deep clicked'&lt;/script&gt;"></iframe>
<script>
document.getElementById('save').addEventListener('click', () => {
  document.getElementById('out').textContent = 'Saved ' + document.getElementById('name').value;
});
</script>
</body></html>"##;

/// Frames from another origin. The page loads `#pay` from the other loopback name (served at
/// `localhost` it uses `127.0.0.1`, and the other way round): another site, so Chrome runs it
/// in a process of its own. `#note` is a `data:` frame: another origin in the same process.
/// The spacer puts `#pay` below the fold, and its margin, border and padding move its content
/// away from the page's corner, so clicks need the frame's offset.
pub(super) const FRAMES_CROSS: &str = r##"<!doctype html>
<html><head><title>Cross-origin frames</title>/*STYLE*/<style>
#note{width:320px;height:70px;border:1px solid #ccc}
#spacer{height:900px}
#pay{display:block;width:460px;height:300px;margin-left:70px;border:5px solid #888;padding:7px}
#cover{position:absolute;left:0;top:0;width:100%;height:100%;display:none;background:rgba(0,0,0,.2)}
</style></head>
<body><h1>Cross-origin frames</h1>
<p id="top">Top page</p>
<iframe id="note" title="Note" src="data:text/html,<button id=nb onclick=&quot;this.textContent='Noted'&quot;>Note</button>"></iframe>
<div id="spacer"></div>
<div style="position:relative">
<iframe id="pay" title="Payment"></iframe>
<div id="cover"></div>
</div>
<script>
const other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';
document.getElementById('pay').src = location.protocol + '//' + other + ':' + location.port + '/frames/pay';
</script>
</body></html>"##;

/// The payment form inside `/frames/cross` (on the other origin). The gap puts the Pay button
/// below the frame's fold, `#late` shows up after a moment, `#memo` is a `data:` frame (in the
/// payment frame's process) and `#receipt` comes from the first origin again: a frame from
/// another origin inside one.
pub(super) const FRAMES_PAY: &str = r##"<!doctype html>
<html><head><title>Payment</title><style>body{font-family:sans-serif;margin:12px}#gap{height:420px}</style></head>
<body>
<h2>Payment</h2>
<label>Card number <input id="card"></label>
<iframe id="memo" title="Memo" style="width:240px;height:50px" src="data:text/html,<button id=mb onclick=&quot;this.textContent='Memo saved'&quot;>Memo</button>"></iframe>
<div id="gap"></div>
<button id="pay-btn">Pay</button>
<p id="status"></p>
<iframe id="receipt" title="Receipt" style="width:320px;height:110px"></iframe>
<script>
document.getElementById('pay-btn').addEventListener('click', e => {
  document.getElementById('status').textContent = (e.isTrusted ? 'Paid with ' : 'Untrusted click with ') + document.getElementById('card').value;
});
setTimeout(() => {
  const b = document.createElement('button');
  b.id = 'late';
  b.textContent = 'Late';
  b.onclick = () => { b.textContent = 'Late clicked'; };
  document.body.insertBefore(b, document.getElementById('gap'));
}, 700);
const other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';
document.getElementById('receipt').src = location.protocol + '//' + other + ':' + location.port + '/frames/receipt';
</script>
</body></html>"##;

pub(super) const FRAMES_RECEIPT: &str = r##"<!doctype html>
<html><head><title>Receipt</title></head>
<body>
<button id="print">Print</button> <input id="email" aria-label="Email">
<p id="printed"></p>
<script>
document.getElementById('print').addEventListener('click', () => {
  document.getElementById('printed').textContent = 'Printed for ' + document.getElementById('email').value;
});
</script>
</body></html>"##;

pub(super) const UPLOAD: &str = r##"<!doctype html>
<html><head><title>Upload</title>/*STYLE*/</head>
<body><h1>Upload</h1>
<label>One file <input type="file" id="one"></label>
<label class="styled">Many files <input type="file" id="many" multiple style="display:none"></label>
<ul id="files"></ul>
<script>
for (const id of ['one', 'many']) {
  document.getElementById(id).addEventListener('change', e => {
    const ul = document.getElementById('files');
    ul.innerHTML = '';
    for (const f of e.target.files) {
      const li = document.createElement('li');
      li.textContent = id + ':' + f.name + ':' + f.size;
      ul.appendChild(li);
    }
  });
}
</script>
</body></html>"##;

/// For recording drags and uploads (pneumatic-codegen): a list sorted with pointer events (no HTML5
/// drag and drop), a card dragged with HTML5 drag and drop onto one of two lanes, a slider moved
/// with mouse events, a file input for several files, and a hidden file input opened from a
/// button. `#state` sums up the page, so a replayed test can be compared with the recording.
pub(super) const DRAG_UPLOAD: &str = r##"<!doctype html>
<html lang="en"><head><title>Drag and upload</title>/*STYLE*/
<style>
 /* the heading's web font arrives late; a fixed box keeps the page from shifting mid-drag */
 h1 { height: 40px; line-height: 40px; margin: 0 0 8px; overflow: hidden; }
 #list { list-style: none; padding: 0; width: 220px; }
 #list li { margin: 4px 0; padding: 8px; border: 1px solid #888; background: #f4f4f4; user-select: none; touch-action: none; cursor: grab; }
 .lane { display: inline-block; vertical-align: top; width: 180px; min-height: 70px; margin: 8px; border: 2px dashed #888; padding: 4px; }
 #task { width: 120px; padding: 8px; border: 1px solid #444; background: #ffd; user-select: none; }
 #track { position: relative; width: 300px; height: 20px; background: #ddd; margin: 16px 0; }
 #knob { position: absolute; left: 0; top: 0; width: 20px; height: 20px; background: #36c; }
</style></head>
<body><h1>Drag and upload</h1>
<ul id="list" aria-label="Priorities">
  <li data-testid="item-alpha">Alpha</li>
  <li data-testid="item-beta">Beta</li>
  <li data-testid="item-gamma">Gamma</li>
  <li data-testid="item-delta">Delta</li>
</ul>
<div id="task" draggable="true">Sample task</div>
<div class="lane" id="lane-todo" data-testid="lane-todo"><b>To do</b></div>
<div class="lane" id="lane-done" data-testid="lane-done"><b>Done</b></div>
<div id="track"><div id="knob" role="slider" aria-label="Volume" aria-valuemin="0" aria-valuemax="280" aria-valuenow="0" tabindex="0"></div></div>
<p><label>Attachments <input type="file" id="attachments" multiple></label></p>
<p><input type="file" id="scan" aria-label="Scan file" style="display:none">
<button id="attach-scan" type="button">Attach scan</button></p>
<pre id="state"></pre>
<script>
const list = document.getElementById('list'), knob = document.getElementById('knob'), track = document.getElementById('track');
const task = document.getElementById('task');
const names = id => Array.from(document.getElementById(id).files).map(f => f.name + ':' + f.size).join(',');
function show() {
  document.getElementById('state').textContent = [
    'order=' + Array.from(list.children).map(li => li.textContent).join(','),
    'task=' + task.parentElement.id,
    'volume=' + knob.getAttribute('aria-valuenow'),
    'attachments=' + names('attachments'),
    'scan=' + names('scan'),
    'clicks=' + clicks,
  ].join('\n');
}
let clicks = 0;
list.addEventListener('click', () => { clicks++; show(); });
// sortable with pointer events: drop an item on another and it takes that one's place
let held = null;
list.addEventListener('pointerdown', e => {
  const li = e.target.closest('li');
  if (!li || e.button !== 0) return;
  e.preventDefault();
  held = li;
  li.style.opacity = '0.5';
});
document.addEventListener('pointerup', e => {
  if (!held) return;
  const li = held;
  held = null;
  li.style.opacity = '';
  const over = document.elementsFromPoint(e.clientX, e.clientY).find(el => el.parentElement === list && el !== li);
  if (over) {
    const items = Array.from(list.children);
    list.insertBefore(li, items.indexOf(li) < items.indexOf(over) ? over.nextSibling : over);
  }
  show();
});
// HTML5 drag and drop between the lanes
task.addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'task'));
for (const lane of document.querySelectorAll('.lane')) {
  lane.addEventListener('dragover', e => e.preventDefault());
  lane.addEventListener('drop', e => { e.preventDefault(); lane.appendChild(task); show(); });
}
// a slider moved with mouse events
let grab = null;
knob.addEventListener('mousedown', e => { grab = { x: e.clientX, left: knob.offsetLeft }; e.preventDefault(); });
document.addEventListener('mousemove', e => {
  if (!grab) return;
  const left = Math.max(0, Math.min(track.clientWidth - knob.offsetWidth, grab.left + e.clientX - grab.x));
  knob.style.left = left + 'px';
  knob.setAttribute('aria-valuenow', String(Math.round(left)));
});
document.addEventListener('mouseup', () => { if (grab) { grab = null; show(); } });
document.getElementById('attachments').addEventListener('change', show);
document.getElementById('scan').addEventListener('change', show);
document.getElementById('attach-scan').addEventListener('click', () => document.getElementById('scan').click());
show();
</script>
</body></html>"##;

pub(super) const DIALOGS: &str = r##"<!doctype html>
<html><head><title>Dialogs</title>/*STYLE*/</head>
<body><h1>Dialogs</h1>
<button id="alert">Alert</button>
<button id="confirm">Confirm</button>
<button id="prompt">Prompt</button>
<p id="result"></p>
<script>
const out = t => document.getElementById('result').textContent = t;
document.getElementById('alert').onclick = () => { alert('Saved (synthetic)'); out('alert done'); };
document.getElementById('confirm').onclick = () => out('confirm:' + confirm('Delete the sample record?'));
document.getElementById('prompt').onclick = () => out('prompt:' + prompt('Your name?', 'Sample'));
</script>
</body></html>"##;

pub(super) const POPUP: &str = r##"<!doctype html>
<html><head><title>Pop-ups</title>/*STYLE*/</head>
<body><h1>Pop-ups</h1>
<a id="link" href="/popup/child?via=link" target="_blank">Open in a new tab</a>
<button id="open">Open a window</button>
<script>
document.getElementById('open').onclick = () => window.open('/popup/child?via=open', 'child');
</script>
</body></html>"##;

pub(super) const POPUP_CHILD: &str = r##"<!doctype html>
<html><head><title>Child page</title></head>
<body><h1>Child page</h1><p id="via"></p>
<script>document.getElementById('via').textContent = new URLSearchParams(location.search).get('via');</script>
</body></html>"##;

pub(super) const NETWORK: &str = r##"<!doctype html>
<html><head><title>Network</title>/*STYLE*/</head>
<body><h1>Network</h1>
<button id="load">Load items later</button>
<button id="add">Add item</button>
<p id="out"></p>
<script>
const out = t => document.getElementById('out').textContent = t;
document.getElementById('load').onclick = () => setTimeout(async () => {
  const r = await fetch('/api/items');
  out('loaded ' + (await r.json()).items.length);
}, 300);
document.getElementById('add').onclick = async () => {
  const r = await fetch('/api/items', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{"name":"sample"}' });
  out('added ' + r.status);
};
</script>
</body></html>"##;

pub(super) const ITEMS_JSON: &str = r#"{"items":["sample-1","sample-2"]}"#;

pub(super) const SHADOW: &str = r##"<!doctype html>
<html><head><title>Shadow DOM</title>/*STYLE*/</head>
<body><h1>Shadow DOM</h1>
<greet-card></greet-card>
<script>
customElements.define('greet-card', class extends HTMLElement {
  connectedCallback() {
    const root = this.attachShadow({ mode: 'open' });
    root.innerHTML = '<label>Name <input id="who"></label><button id="hello">Say hello</button><p id="greet"></p>';
    root.getElementById('hello').onclick = () => {
      root.getElementById('greet').textContent = 'Hello, ' + root.getElementById('who').value;
    };
  }
});
</script>
</body></html>"##;

pub(super) const DEVICE: &str = r##"<!doctype html>
<html><head><meta name="viewport" content="width=device-width, initial-scale=1"><title>Device</title>/*STYLE*/<style>#info{white-space:pre-wrap;word-break:break-all} #scroller{height:120px;overflow:auto;border:1px solid #ccc} #scroller div{height:2000px}</style></head>
<body><h1>Device</h1>
<pre id="info"></pre>
<p id="net"></p>
<button id="where">Where am I?</button>
<p id="geo"></p>
<div id="scroller"><div>Scroll me</div></div>
<p id="wheel">0</p>
<script>
function info() {
  document.getElementById('info').textContent = JSON.stringify({
    online: navigator.onLine,
    userAgent: navigator.userAgent,
    width: innerWidth,
    height: innerHeight,
    scale: devicePixelRatio,
    touch: navigator.maxTouchPoints,
    timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
    language: navigator.language,
    dark: matchMedia('(prefers-color-scheme: dark)').matches,
  });
}
info();
addEventListener('resize', info);
addEventListener('online', () => { document.getElementById('net').textContent = 'online'; info(); });
addEventListener('offline', () => { document.getElementById('net').textContent = 'offline'; info(); });
document.getElementById('where').onclick = () => navigator.geolocation.getCurrentPosition(
  p => document.getElementById('geo').textContent = p.coords.latitude.toFixed(3) + ',' + p.coords.longitude.toFixed(3),
  e => document.getElementById('geo').textContent = 'error:' + e.code);
let total = 0;
document.getElementById('scroller').addEventListener('wheel', e => {
  total += e.deltaY;
  document.getElementById('wheel').textContent = String(Math.round(total));
});
</script>
</body></html>"##;

/// Every way a page can reach another host. With a gate that refuses `localhost`, a page
/// served from 127.0.0.1 must leave `/escape/count` at zero.
pub(super) const ESCAPE: &str = r##"<!doctype html>
<html><head><title>Escape</title>/*STYLE*/</head>
<body><h1>Escape attempts</h1>
<button id="fetch">fetch</button>
<button id="img">image</button>
<form id="form" method="post"><button id="post">form post</button></form>
<a id="nav" href="#">link</a>
<a id="redirect" href="#">link through a redirect</a>
<p id="out"></p>
<script>
const other = via => 'http://localhost:' + location.port + '/escape/hit?via=' + via;
document.getElementById('form').action = other('form');
document.getElementById('nav').href = other('nav');
document.getElementById('redirect').href = '/escape/redirect?port=' + location.port;
document.getElementById('fetch').onclick = () => fetch(other('fetch'), { mode: 'no-cors' })
  .then(() => document.getElementById('out').textContent = 'fetch sent')
  .catch(() => document.getElementById('out').textContent = 'fetch refused');
document.getElementById('img').onclick = () => { const i = new Image(); i.src = other('img'); };
</script>
</body></html>"##;

/// A results grid with synthetic orders, for the grid vs expected rows check, plus an element
/// that never shows and a button under an overlay, for timeout causes.
pub(super) const GRID: &str = r##"<!doctype html>
<html><head><title>Orders</title>/*STYLE*/<style>
#cover { position: fixed; left: 0; top: 0; width: 100%; height: 100%; background: rgba(0,0,0,.05); }
</style></head>
<body><h1>Orders</h1>
<table id="orders">
<thead><tr><th>Order #</th><th>Customer</th><th>Total</th><th>Placed</th><th>Actions</th></tr></thead>
<tbody>
<tr><td>1001</td><td>Sample, Ada</td><td>$1,200.00</td><td>01/05/2024</td><td><button>Edit</button></td></tr>
<tr><td>1002</td><td>Sample, Bo</td><td>$12.70</td><td>02/10/2024</td><td><button>Edit</button></td></tr>
<tr><td>1003</td><td>Sample, Cy</td><td>$3.00</td><td>03/01/2024</td><td><button>Edit</button></td></tr>
</tbody>
<tfoot><tr><td colspan="2">Total</td><td>$1,215.70</td><td colspan="2"></td></tr></tfoot>
</table>
<p id="never" hidden>Never shown</p>
<button id="covered">Under the overlay</button>
<div id="cover"></div>
</body></html>"##;

/// Benchmark page: nothing on it waits, so timing an action measures the driver and the browser,
/// not the app (`bench/compare_flow.py`, `examples/bench_flow.rs`).
pub(super) const BENCH: &str = r##"<!doctype html>
<html><head><title>Bench</title>/*STYLE*/</head>
<body><h1>Bench</h1>
<label for="name">Name</label> <input id="name">
<button id="inc">Add one</button>
<p id="count">0</p>
<table id="rows"><thead><tr><th>Id</th><th>Name</th></tr></thead><tbody></tbody></table>
<script>
let n = 0;
document.getElementById('inc').onclick = () => { document.getElementById('count').textContent = String(++n); };
const tb = document.querySelector('#rows tbody');
for (let i = 1; i <= 50; i++) tb.insertAdjacentHTML('beforeend', `<tr><td>${i}</td><td>Row ${i}</td></tr>`);
</script>
</body></html>"##;

/// One of each kind of target for the MCP server's action tools (tests/mcp_actions.rs): a
/// button, a labelled field, a list, something that reacts to hover, a button inside a frame,
/// and a word drawn on a canvas below the fold (only `ocr=` finds it, and only after
/// scrolling). Every action writes what it did into `#log`.
pub(super) const ACTIONS: &str = r##"<!doctype html>
<html><head><title>Actions</title>/*STYLE*/<style>
#spacer{height:1400px} #board{border:1px solid #ccc}
</style></head>
<body><h1>Actions</h1>
<p id="log">nothing yet</p>
<button id="hit" onclick="say('clicked Hit me')">Hit me</button>
<label>Note <input id="note" oninput="say('typed ' + this.value)"></label>
<label>Colour <select id="colour" onchange="say('chose ' + this.value)">
<option value="red">Red</option><option value="green">Green</option></select></label>
<span id="hover-me" onmouseenter="say('hovered')">Hover me</span>
<iframe id="inner" title="Inner" style="width:240px;height:60px"
 srcdoc="&lt;button id=&quot;in&quot; onclick=&quot;parent.say('clicked Inside')&quot;&gt;Inside&lt;/button&gt;"></iframe>
<div id="spacer"></div>
<canvas id="board" width="420" height="120" aria-hidden="true"></canvas>
<script>
function say(t) { document.getElementById('log').textContent = t; }
const c = document.getElementById('board'), g = c.getContext('2d');
g.fillStyle = '#fff'; g.fillRect(0, 0, c.width, c.height);
g.fillStyle = '#123'; g.font = 'bold 36px Arial'; g.textBaseline = 'middle';
// the word's box, for the click handler below
const word = { x: 120, y: 60, w: g.measureText('Proceed').width, h: 40 };
g.fillText('Proceed', word.x, word.y);
c.addEventListener('click', e => {
  const r = c.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
  const on = x >= word.x && x <= word.x + word.w && Math.abs(y - word.y) <= word.h / 2;
  say(on ? 'clicked Proceed' : 'clicked the canvas beside the word');
});
</script>
</body></html>"##;
