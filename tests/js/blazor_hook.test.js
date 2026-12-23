const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const HOOK = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'js', 'blazor_hook.js'), 'utf8');

// A window with a stand-in WebSocket that tests can feed messages to.
function load() {
  class FakeSocket extends EventTarget {
    constructor(url) { super(); this.url = url; }
  }
  const w = { WebSocket: FakeSocket, ArrayBuffer, Uint8Array, TextDecoder, Blob, JSON, Date };
  w.window = w;
  vm.createContext(w);
  vm.runInContext(HOOK, w);
  return w;
}

function message(sock, data) {
  const ev = new Event('message');
  ev.data = data;
  sock.dispatchEvent(ev);
}

const bytes = text => new TextEncoder().encode(text);

test('circuit: a text handshake reply counts as connected', () => {
  const w = load();
  const s = new w.WebSocket('ws://127.0.0.1/_blazor?id=1');
  message(s, '{}\u001e');
  assert.strictEqual(w.__pneumaticBlazor.connected, true);
  assert.strictEqual(w.__pneumaticBlazor.handshakes, 1);
});

test('circuit: a binary handshake reply (MessagePack protocol) counts as connected', () => {
  const w = load();
  const s = new w.WebSocket('ws://127.0.0.1/_blazor?id=1');
  const b = bytes('{}\u001e');
  const buf = new ArrayBuffer(b.length + 3);
  new Uint8Array(buf).set(b);
  new Uint8Array(buf).set([0x93, 0x01, 0x02], b.length); // a MessagePack message right after
  message(s, buf);
  assert.strictEqual(w.__pneumaticBlazor.connected, true);
});

test('circuit: a typed-array view is read too', () => {
  const w = load();
  const s = new w.WebSocket('ws://127.0.0.1/_blazor?id=1');
  message(s, bytes('{}\u001e'));
  assert.strictEqual(w.__pneumaticBlazor.connected, true);
});

test('circuit: a Blob handshake reply counts once read', async () => {
  const w = load();
  const s = new w.WebSocket('ws://127.0.0.1/_blazor?id=1');
  message(s, new Blob([bytes('{}\u001e')]));
  await new Promise(r => setTimeout(r, 20));
  assert.strictEqual(w.__pneumaticBlazor.connected, true);
});

test('circuit: an error reply, binary or text, does not count', () => {
  const w = load();
  const s = new w.WebSocket('ws://127.0.0.1/_blazor?id=1');
  message(s, '{"error":"no"}\u001e');
  const b = bytes('{"error":"no"}\u001e');
  message(s, b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength));
  message(s, new Uint8Array([0x93, 0x01, 0x02]).buffer);
  assert.strictEqual(w.__pneumaticBlazor.connected, false);
});

test('circuit: other sockets are left alone', () => {
  const w = load();
  const s = new w.WebSocket('ws://127.0.0.1/chat');
  message(s, '{}\u001e');
  assert.strictEqual(w.__pneumaticBlazor.sockets, 0);
  assert.strictEqual(w.__pneumaticBlazor.connected, false);
});
