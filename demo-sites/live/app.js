// Sessions, network trouble and a WebSocket. Made-up data only.
const $ = s => document.querySelector(s);
const getJson = async (url, opts) => { const r = await fetch(url, opts); return [r, await r.json().catch(() => ({}))]; };

// ---- session with timeout warning
let countdown = null, left = 0;
function signedIn(user, seconds) {
  $('#signin').hidden = true; $('#signed-in').hidden = false;
  $('#who').textContent = user;
  left = seconds;
  clearInterval(countdown);
  tick();
  countdown = setInterval(tick, 1000);
}
function tick() {
  $('#left').textContent = Math.max(0, Math.ceil(left));
  $('#idle').hidden = left > 10;
  if (left <= 0) return expired();
  left -= 1;
}
function expired(message) {
  clearInterval(countdown);
  $('#signed-in').hidden = true; $('#signin').hidden = false; $('#idle').hidden = true;
  $('#session-message').textContent = message || 'Your session has expired. Please sign in again.';
}
$('#signin').onsubmit = async e => {
  e.preventDefault();
  const [r, out] = await getJson('/api/session/login', {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ user: $('#user').value, pass: $('#pass').value, ttl: Number($('#ttl').value) }),
  });
  $('#signin-error').hidden = r.ok;
  if (!r.ok) { $('#signin-error').textContent = out.error; return; }
  $('#session-message').textContent = '';
  $('#pass').value = '';
  signedIn(out.user, out.expires_in);
};
$('#extend').onclick = async () => {
  const [r, out] = await getJson('/api/session/extend', { method: 'POST' });
  if (!r.ok) return expired(out.error);
  signedIn(out.user, out.expires_in);
  $('#session-message').textContent = 'Session extended';
};
$('#check').onclick = async () => {
  const [r, out] = await getJson('/api/session/me');
  if (!r.ok) return expired(out.error);
  left = out.expires_in;
  $('#session-message').textContent = `Still signed in as ${out.user}`;
};
$('#signout').onclick = async () => { await fetch('/api/session/logout', { method: 'POST' }); expired('You signed out.'); };
fetch('/api/session/me').then(async r => { if (r.ok) { const out = await r.json(); signedIn(out.user, out.expires_in); } });

// ---- slow, flaky with retry, failing
$('#slow').onclick = async () => {
  $('#slow-out').textContent = 'Loading…';
  const started = performance.now();
  await getJson('/api/slow?ms=3000');
  $('#slow-out').textContent = `Report loaded in ${((performance.now() - started) / 1000).toFixed(1)} s`;
};
$('#flaky').onclick = async () => {
  const key = 'k' + Date.now();
  for (let attempt = 1; attempt <= 4; attempt++) {
    $('#flaky-out').textContent = `Trying (attempt ${attempt})…`;
    const [r, out] = await getJson(`/api/flaky?key=${key}&fail=2`);
    if (r.ok) { $('#flaky-out').textContent = out.message; return; }
    await new Promise(res => setTimeout(res, 300 * attempt));
  }
  $('#flaky-out').textContent = 'Gave up after 4 tries';
};
$('#fail').onclick = async () => {
  const [r, out] = await getJson('/api/fail?code=503');
  $('#fail-out').textContent = `Could not load (${r.status}). ${out.error || ''} Reference ${out.ref || 'none'}.`;
};

// ---- offline banner and a queued save
const pending = [];
function online() {
  $('#offline').hidden = navigator.onLine;
  if (navigator.onLine && pending.length) {
    $('#save-out').textContent = `Sent ${pending.length} saved note(s)`;
    pending.length = 0;
  }
}
addEventListener('online', online); addEventListener('offline', online); online();
$('#save-offline').onclick = () => {
  if (navigator.onLine) { $('#save-out').textContent = 'Note saved'; return; }
  pending.push(Date.now());
  $('#save-out').textContent = `Waiting to send ${pending.length} note(s)`;
};

// ---- WebSocket ticker
let ws = null, ticks = 0;
$('#connect').onclick = () => {
  ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws/ticker');
  $('#ws-status').textContent = 'connecting';
  ws.onopen = () => { $('#ws-status').textContent = 'open'; $('#connect').disabled = true; $('#disconnect').disabled = false; $('#send').disabled = false; };
  ws.onclose = () => { $('#ws-status').textContent = 'closed'; $('#connect').disabled = false; $('#disconnect').disabled = true; $('#send').disabled = true; };
  ws.onmessage = e => {
    const line = document.createElement('div');
    line.textContent = e.data;
    $('#ticks').prepend(line);
    while ($('#ticks').children.length > 50) $('#ticks').lastChild.remove();
    try {
      const m = JSON.parse(e.data);
      if (m.price) { $('#price').textContent = m.price; $('#tick-count').textContent = ++ticks; }
    } catch { /* plain text like "pong" */ }
  };
};
$('#disconnect').onclick = () => ws && ws.close();
$('#send').onclick = () => { if (ws && ws.readyState === 1) ws.send($('#say').value || 'ping'); };
