// pneumatic.js across same-origin iframes and open shadow roots: "enter-frame" steps, plain CSS that
// pierces shadow DOM, snapshot lines inside both, and selectors suggested for such elements.
const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');

function withFrame() {
  const w = page('<p id="top">Top</p><iframe id="editor"></iframe>');
  const f = w.document.getElementById('editor');
  const inner = f.contentWindow;
  inner.HTMLElement.prototype.getBoundingClientRect = w.HTMLElement.prototype.getBoundingClientRect;
  f.contentDocument.body.innerHTML = '<label>Name <input id="name"></label><button id="save">Save</button>';
  return w;
}

function withShadow() {
  const w = page('<greet-card id="card"></greet-card><p id="outside">Out</p>');
  const root = w.document.getElementById('card').attachShadow({ mode: 'open' });
  root.innerHTML = '<input id="who" placeholder="Name"><button id="hello">Say hello</button>';
  return w;
}

test('enter-frame searches the frame document', () => {
  const w = withFrame();
  const L = w.__pneumatic;
  const save = L.first('#editor >> enter-frame >> #save');
  assert.ok(save, 'found the button inside the frame');
  assert.strictEqual(save.textContent, 'Save');
  assert.strictEqual(save.ownerDocument, w.document.getElementById('editor').contentDocument);
  // without enter-frame the top document has no such button
  assert.strictEqual(L.queryAll('#save').length, 0);
  assert.deepStrictEqual(Array.from(L.frameChain(save), f => f.id), ['editor']);
});

test('enter-frame after something that is not a frame explains itself', () => {
  const w = withFrame();
  assert.throws(() => w.__pneumatic.queryAll('#top >> enter-frame >> #save'), /needs an <iframe>/);
});

test('CSS selectors pierce open shadow roots', () => {
  const w = withShadow();
  const L = w.__pneumatic;
  const hello = L.first('#hello');
  assert.ok(hello, 'found the button in the shadow root');
  assert.strictEqual(hello.getRootNode().host.id, 'card');
  assert.strictEqual(L.queryAll('button').length, 1);
  assert.strictEqual(L.first('role=button[name="Say hello"]'), hello);
});

test('the snapshot lists what is inside frames and shadow roots', () => {
  const lines = withFrame().__pneumatic.snapshot(200);
  const text = typeof lines === 'string' ? lines : JSON.stringify(lines);
  assert.match(text, /Save/);
  const shadow = withShadow().__pneumatic.snapshot(200);
  assert.match(typeof shadow === 'string' ? shadow : JSON.stringify(shadow), /Say hello/);
});

test('a suggested selector for an element in a frame goes through the frame', () => {
  const w = withFrame();
  const L = w.__pneumatic;
  const save = L.first('#editor >> enter-frame >> #save');
  const sel = L.bestSelector(save);
  assert.match(sel, /enter-frame/);
  assert.strictEqual(L.first(sel), save);
});
