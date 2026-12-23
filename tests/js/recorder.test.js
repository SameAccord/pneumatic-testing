const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');
// jsdom marks script-made events untrusted; flip the flag the way a real user's input has it
const { implForWrapper } = require('jsdom/lib/jsdom/living/generated/utils');
// (dispatchEvent always clears the flag, so go through jsdom's internal dispatch)
const fire = (target, ev) => {
  const impl = implForWrapper(ev);
  impl.isTrusted = true;
  implForWrapper(target)._dispatch(impl);
};

const HTML = `
<form>
  <button data-testid="go">Go</button>
  <button>Search</button><button>Search</button>
  <label for="n">Name</label><input id="n">
  <input placeholder="Record ID" id="r1"><input placeholder="Record ID" name="other">
  <input type="password" id="pw" aria-label="Password">
  <input id="cc" autocomplete="cc-number" aria-label="Card">
  <a href="/help">Help</a>
  <span class="tag">x</span><span class="tag">x</span>
  <div><i id="icon">*</i></div>
</form>`;

test('selector priority: test id, role, label, placeholder, text, css', () => {
  const w = page(HTML, { recorder: true });
  const R = w.__pneumaticRecorder;
  const $ = s => w.document.querySelector(s);
  assert.strictEqual(R.bestSelector($('[data-testid=go]')), 'testid="go"');
  assert.strictEqual(R.bestSelector($('a')), 'role=link[name="Help"]');
  assert.strictEqual(R.bestSelector($('#n')), 'role=textbox[name="Name"]');
  // two buttons named Search: not unique, falls through to a css path that is unique
  const s = R.bestSelector(w.document.querySelectorAll('button')[1]);
  assert.strictEqual(w.__pneumatic.queryAll(s).length, 1, s);
  assert.ok(!s.startsWith('role=button'), s);
  // duplicate placeholder: the id wins
  assert.strictEqual(R.bestSelector($('#r1')), '#r1');
  assert.strictEqual(R.bestSelector($('[name=other]')), 'input[name="other"]');
});

test('every generated selector finds exactly its element', () => {
  const w = page(HTML, { recorder: true });
  for (const el of w.document.querySelectorAll('form *')) {
    const s = w.__pneumaticRecorder.bestSelector(el);
    const found = w.__pneumatic.queryAll(s);
    assert.strictEqual(found.length, 1, s);
    assert.ok(found[0] === el, s);
  }
});

test('secrets are detected', () => {
  const w = page(HTML, { recorder: true });
  const R = w.__pneumaticRecorder;
  const $ = s => w.document.querySelector(s);
  assert.ok(R.isSecret($('#pw'), 'hunter2'));
  assert.ok(R.isSecret($('#cc'), ''));
  assert.ok(R.isSecret($('#n'), '123-45-6789'));
  assert.ok(R.isSecret($('#n'), 'alice@example.test'));
  assert.ok(!R.isSecret($('#n'), 'Alice'));
});

test('recorded steps go to the binding without secret values', () => {
  const w = page(HTML, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const pw = w.document.querySelector('#pw');
  pw.value = 'hunter2';
  // jsdom events are untrusted; mark them trusted the way a real user's input is
  fire(pw, new w.Event('input', { bubbles: true }));
  assert.strictEqual(sent.length, 1);
  assert.strictEqual(sent[0].action, 'fill');
  assert.strictEqual(sent[0].secret, true);
  assert.strictEqual(sent[0].value, '');
  assert.ok(!JSON.stringify(sent).includes('hunter2'));
  fire(w.document.querySelector('[data-testid=go]'), new w.MouseEvent('click', { bubbles: true }));
  // a page script cannot forge steps
  w.document.querySelector('a').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
  assert.strictEqual(sent.length, 2);
  assert.deepStrictEqual([sent[1].action, sent[1].selector], ['click', 'testid="go"']);
});

test('double and right clicks are recorded; the context-menu key is not', () => {
  const w = page(HTML, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const go = w.document.querySelector('[data-testid=go]');
  fire(go, new w.MouseEvent('click', { bubbles: true, detail: 1 }));
  fire(go, new w.MouseEvent('click', { bubbles: true, detail: 2 }));
  fire(go, new w.MouseEvent('dblclick', { bubbles: true, detail: 2 }));
  fire(go, new w.MouseEvent('contextmenu', { bubbles: true, button: 2 }));
  // the keyboard's menu key fires contextmenu with button 0
  fire(go, new w.MouseEvent('contextmenu', { bubbles: true, button: 0 }));
  // a page script cannot forge them
  go.dispatchEvent(new w.MouseEvent('dblclick', { bubbles: true }));
  assert.deepStrictEqual(sent.map(a => a.action), ['click', 'click', 'dblclick', 'right_click']);
  assert.strictEqual(sent[2].selector, 'testid="go"');
  assert.strictEqual(sent[3].selector, 'testid="go"');
  // typing fields: a double click selects a word, not a step
  fire(w.document.querySelector('#n'), new w.MouseEvent('dblclick', { bubbles: true }));
  assert.strictEqual(sent.length, 4);
});

const DND = `
<ul id="list">
  <li data-testid="a">Alpha</li><li data-testid="b">Beta</li><li data-testid="c">Gamma</li>
</ul>
<div id="track"><span id="thumb" role="slider" aria-label="Volume" aria-valuenow="0"></span></div>
<div id="card" draggable="true">Card</div>
<div id="zone" data-testid="zone"><span>Drop here</span></div>
<p id="para">Some text to select</p>
<button id="ok">OK</button>`;

// a pointer press, moves and release; `over` is what elementsFromPoint reports at the release
function pointerDrag(w, el, from, to, over, { mouseToo = true } = {}) {
  const ev = (type, [x, y], extra = {}) => new w.MouseEvent(type, { bubbles: true, clientX: x, clientY: y, button: 0, ...extra });
  w.document.elementsFromPoint = () => over;
  fire(el, ev('pointerdown', from));
  if (mouseToo) fire(el, ev('mousedown', from));
  fire(el, ev('pointermove', [(from[0] + to[0]) / 2, (from[1] + to[1]) / 2], { buttons: 1 }));
  fire(el, ev('pointermove', to, { buttons: 1 }));
  const up = over[0] || w.document.body;
  fire(up, ev('pointerup', to));
  if (mouseToo) fire(up, ev('mouseup', to));
}

const tick = () => new Promise(r => setTimeout(r, 0));

test('a pointer drag onto another element is one drag step, without the click after it', () => {
  const w = page(DND, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const $ = s => w.document.querySelector(s);
  pointerDrag(w, $('[data-testid=a]'), [20, 15], [20, 80], [$('[data-testid=c]'), $('#list'), w.document.body]);
  // the browser clicks the common ancestor after the release
  fire($('#list'), new w.MouseEvent('click', { bubbles: true }));
  assert.deepStrictEqual(sent.map(a => a.action), ['drag']);
  assert.strictEqual(sent[0].selector, 'testid="a"');
  assert.strictEqual(sent[0].value, 'testid="c"');
});

test('released over its own list or a slider: a drag by an offset', () => {
  const w = page(DND, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const $ = s => w.document.querySelector(s);
  // the dragged item moves with the pointer, so it is on top; under it is the list itself
  pointerDrag(w, $('[data-testid=a]'), [20, 15], [20, 45], [$('[data-testid=a]'), $('#list'), w.document.body]);
  // a slider thumb released over some other element still moves by an offset
  pointerDrag(w, $('#thumb'), [10, 100], [70, 103], [$('#ok'), w.document.body], { mouseToo: false });
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector, a.values]), [
    ['drag_by', 'testid="a"', ['0', '30']],
    ['drag_by', 'role=slider[name="Volume"]', ['60', '3']],
  ]);
});

test('a press that barely moves is a click; selecting text is not a drag', async () => {
  const w = page(DND, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const $ = s => w.document.querySelector(s);
  pointerDrag(w, $('#ok'), [20, 15], [23, 17], [$('#ok')]);
  fire($('#ok'), new w.MouseEvent('click', { bubbles: true }));
  await tick();
  // dragging across a paragraph selects its text
  w.getSelection = () => ({ isCollapsed: false, toString: () => 'text to' });
  pointerDrag(w, $('#para'), [10, 10], [90, 10], [$('#para')]);
  fire($('#para'), new w.MouseEvent('click', { bubbles: true }));
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector]), [['click', 'role=button[name="OK"]'], ['click', 'text="Some text to select"']]);
});

test('an HTML5 drag and drop is one drag step from the source to the drop target', () => {
  const w = page(DND, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const $ = s => w.document.querySelector(s);
  fire($('#card'), new w.MouseEvent('pointerdown', { bubbles: true, clientX: 5, clientY: 5, button: 0 }));
  fire($('#card'), new w.Event('dragstart', { bubbles: true }));
  fire($('#zone span'), new w.Event('drop', { bubbles: true }));
  fire($('#card'), new w.Event('dragend', { bubbles: true }));
  // a script's drop is not a step
  $('#zone').dispatchEvent(new w.Event('drop', { bubbles: true }));
  // the drop target is chosen like a click's: the zone holding the text it was dropped on
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector, a.value]), [['drag', 'text="Card"', 'testid="zone"']]);
});

const UPLOADS = `
<label>Attachments <input type="file" id="files" multiple></label>
<input type="file" id="hidden" style="display:none" aria-label="Scan">
<button id="pick">Choose scan</button>
<button id="next">Next</button>`;

function choose(w, input, files) {
  Object.defineProperty(input, 'files', { configurable: true, value: files.map(([name, body]) => new w.File([body], name)) });
  fire(input, new w.Event('input', { bubbles: true }));
  fire(input, new w.Event('change', { bubbles: true }));
}

test('an upload records the file names only, never paths or contents', () => {
  const w = page(UPLOADS, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  choose(w, w.document.querySelector('#files'), [['report.csv', 'SECRET-CONTENT'], ['alice@example.test.pdf', 'x']]);
  assert.strictEqual(sent.length, 1, JSON.stringify(sent));
  assert.strictEqual(sent[0].action, 'upload');
  assert.ok(w.__pneumatic.queryAll(sent[0].selector)[0] === w.document.querySelector('#files'), sent[0].selector);
  // a name that looks like personal data keeps only its extension
  assert.deepStrictEqual(sent[0].values, ['report.csv', 'file2.pdf']);
  assert.ok(!sent[0].dedupe);
  assert.ok(!JSON.stringify(sent).includes('SECRET-CONTENT'));
  assert.ok(!JSON.stringify(sent).includes('alice'));
});

test('a button that opens the file chooser: its click is marked to be dropped', async () => {
  const w = page(UPLOADS, { recorder: true });
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const $ = s => w.document.querySelector(s);
  $('#pick').addEventListener('click', () => $('#hidden').click());
  fire($('#next'), new w.MouseEvent('click', { bubbles: true }));
  await tick();
  fire($('#pick'), new w.MouseEvent('click', { bubbles: true }));
  await tick();
  choose(w, $('#hidden'), [['scan.png', 'x']]);
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector, !!a.dedupe]), [
    ['click', 'role=button[name="Next"]', false],
    ['click', 'role=button[name="Choose scan"]', false],
    ['upload', sent[2].selector, true],
  ]);
  // a chooser the user opened on the input itself (no click step) drops nothing
  await tick();
  choose(w, $('#files'), [['b.txt', 'x']]);
  assert.strictEqual(w.__pneumatic.queryAll(sent[2].selector)[0], $('#hidden'));
  assert.strictEqual(sent[3].dedupe, undefined);
});

const CHECKS = `
<h1>Sign in</h1>
<p id="msg">Saved   at 10:42</p>
<p id="who">Patient alice@example.test</p>
<label>Record <input id="rec" value="REC-0042"></label>
<input type="password" id="pw2" aria-label="Password" value="hunter2">
<label><input type="checkbox" id="agree"> Agree</label>
<button id="save"><b>Save</b></button>`;

// a check page: the steps sent, the toolbar's shadow root, and its buttons by label
function checksPage() {
  const w = page(CHECKS, { recorder: true });
  w.document.title = 'Fixture Records';
  const sent = [];
  w.__pneumaticRecord = s => sent.push(JSON.parse(s));
  const ui = w.__pneumaticRecorder.ui();
  const button = label => Array.from(ui.querySelectorAll('button')).find(b => b.textContent === label);
  const click = el => fire(el, new w.MouseEvent('click', { bubbles: true, cancelable: true, composed: true, button: 0 }));
  const $ = s => w.document.querySelector(s);
  return { w, sent, ui, button, click, $ };
}

test('the toolbar is in a closed shadow root: page selectors miss it, its clicks are no steps', () => {
  const { w, sent, ui, button, click } = checksPage();
  assert.ok(ui, 'mounted');
  const host = w.document.querySelector('pneumatic-recorder');
  assert.strictEqual(host.shadowRoot, null, 'closed');
  assert.strictEqual(w.__pneumatic.queryAll('text="Visible"').length, 0);
  assert.strictEqual(w.__pneumatic.queryAll('role=button[name="Title"]').length, 0);
  let pageSaw = 0;
  w.document.addEventListener('click', () => pageSaw++);
  click(button('Visible'));
  assert.strictEqual(w.__pneumaticRecorder.picking(), 'visible');
  click(button('Visible')); // again: stop picking
  assert.strictEqual(w.__pneumaticRecorder.picking(), null);
  assert.deepStrictEqual(sent, []);
  assert.strictEqual(pageSaw, 0, 'the page does not see toolbar clicks');
});

test('picking: the page does not get the press or the click; Escape cancels', () => {
  const { w, sent, button, click, $ } = checksPage();
  const seen = [];
  for (const t of ['pointerdown', 'mousedown', 'mouseup', 'click']) $('#save').addEventListener(t, () => seen.push(t));
  click(button('Visible'));
  fire($('#save b'), new w.MouseEvent('pointermove', { bubbles: true }));
  const tag = w.__pneumaticRecorder.ui().querySelector('.tag');
  assert.strictEqual(tag.hidden, false);
  assert.strictEqual(tag.textContent, 'role=button[name="Save"]', 'outlined with the selector it will use');
  for (const t of ['pointerdown', 'mousedown', 'mouseup', 'click']) fire($('#save b'), new w.MouseEvent(t, { bubbles: true, cancelable: true, button: 0 }));
  assert.deepStrictEqual(seen, []);
  // the icon inside the button: the check is about the button
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector]), [['expect_visible', 'role=button[name="Save"]']]);
  assert.strictEqual(w.__pneumaticRecorder.picking(), null, 'one pick, then recording again');
  click($('#save'));
  assert.deepStrictEqual(seen, ['click']);
  assert.strictEqual(sent[1].action, 'click');
  // Escape stops picking and is not a step
  click(button('Text'));
  fire(w.document.body, new w.KeyboardEvent('keydown', { bubbles: true, key: 'Escape' }));
  assert.strictEqual(w.__pneumaticRecorder.picking(), null);
  assert.strictEqual(sent.length, 2);
});

test('a text check: the editor holds the text; shortening it makes a contains check', () => {
  const { w, sent, ui, button, click, $ } = checksPage();
  click(button('Text'));
  click($('#msg'));
  const editor = ui.querySelector('.editor');
  const text = ui.querySelector('textarea');
  assert.strictEqual(editor.hidden, false);
  assert.strictEqual(text.value, 'Saved at 10:42', 'whitespace as the assertion compares it');
  assert.strictEqual(sent.length, 0, 'nothing until Add');
  click(button('Add check'));
  // the selector does not name the text it checks
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector, a.value]), [['expect_text', '#msg', 'Saved at 10:42']]);
  assert.ok(editor.hidden);
  // trim it to the stable part: contains
  click(button('Text'));
  click($('#msg'));
  text.value = 'Saved';
  fire(text, new w.Event('input', { bubbles: true, composed: true }));
  assert.ok(ui.querySelector('input[type=checkbox]').checked);
  fire(text, new w.KeyboardEvent('keydown', { bubbles: true, composed: true, key: 'Enter' }));
  assert.deepStrictEqual([sent[1].action, sent[1].value], ['expect_contains', 'Saved']);
  // Enter and typing in the editor are not steps
  assert.strictEqual(sent.length, 2);
  // Cancel adds nothing
  click(button('Text'));
  click($('h1'));
  click(button('Cancel'));
  assert.strictEqual(sent.length, 2);
});

test('checks never carry personal data or secret values', () => {
  const { w, sent, ui, button, click, $ } = checksPage();
  click(button('Text'));
  click($('#who'));
  assert.ok(ui.querySelector('.editor').hidden, 'no editor for text that may not be written down');
  click(button('Value'));
  click($('#pw2'));
  click(button('Value'));
  click($('#rec'));
  assert.deepStrictEqual(sent.map(a => [a.action, a.selector, a.value, !!a.secret]), [
    ['expect_text', '#who', '', true],
    ['expect_value', 'role=textbox[name="Password"]', '', true],
    ['expect_value', 'role=textbox[name="Record"]', 'REC-0042', false],
  ]);
  assert.ok(!JSON.stringify(sent).includes('alice') && !JSON.stringify(sent).includes('hunter2'));
});

test('a value check wants a field; Title checks the page title', () => {
  const { w, sent, button, click, $ } = checksPage();
  click(button('Value'));
  click($('h1'));
  click($('#agree'));
  assert.strictEqual(sent.length, 0, 'a heading and a checkbox have no value to check');
  assert.strictEqual($('#agree').checked, false, 'the pick did not tick the box');
  assert.strictEqual(w.__pneumaticRecorder.picking(), 'value', 'still picking');
  click(button('Title'));
  assert.strictEqual(w.__pneumaticRecorder.picking(), null);
  assert.deepStrictEqual(sent.map(a => [a.action, a.value]), [['expect_title', 'Fixture Records']]);
});
