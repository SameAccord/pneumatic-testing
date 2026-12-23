// Locator healing: fingerprints, hints read from a selector, and ranked candidates after the
// page changed under a test.
const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');
// objects made inside the jsdom window have that window's prototypes
const plain = o => JSON.parse(JSON.stringify(o));

const BEFORE = `
<form>
  <label for="rec">Record number</label><input id="rec" name="record">
  <input type="password" id="pw" aria-label="Password">
  <button id="go" data-testid="search">Search</button>
  <button>Clear</button>
  <a href="/help">Help</a>
</form>`;

// the same screen after a release: ids, test id and button text changed, label reworded
const AFTER = `
<form>
  <label for="rn">Record #</label><input id="rn" name="record">
  <input type="password" id="pw" aria-label="Password">
  <button id="search-btn">Search records</button>
  <button>Clear</button>
  <a href="/help">Help</a>
</form>`;

test('fingerprint and describe: stable selector, no values', () => {
  const w = page(BEFORE);
  const L = w.__pneumatic;
  const rec = w.document.querySelector('#rec');
  rec.value = '123-45-6789';
  const fp = L.fingerprint(rec);
  assert.strictEqual(fp.role, 'textbox');
  assert.strictEqual(fp.label, 'Record number');
  assert.strictEqual(fp.nameAttr, 'record');
  assert.ok(!JSON.stringify(fp).includes('6789'), 'the field value is never part of a fingerprint');

  const d = L.describe('#go');
  assert.strictEqual(d.count, 1);
  assert.strictEqual(d.selector, 'testid="search"');
  assert.strictEqual(d.fingerprint.text, 'Search');
  assert.strictEqual(L.describe('#pw').secret, true);
  assert.strictEqual(L.describe('#nothing').count, 0);
});

test('selector hints: what a selector says about its element', () => {
  const L = page(BEFORE).__pneumatic;
  assert.deepStrictEqual(plain(L.selectorHints('role=button[name="Save record"]')), { role: 'button', name: 'Save record' });
  assert.deepStrictEqual(plain(L.selectorHints('label=Record number')), { label: 'Record number' });
  assert.deepStrictEqual(plain(L.selectorHints('text="Sign out"')), { text: 'Sign out' });
  assert.deepStrictEqual(plain(L.selectorHints('testid=save')), { testid: 'save' });
  assert.deepStrictEqual(
    plain(L.selectorHints('form.main > input#rec[name="record"][type=text]')),
    { tag: 'input', id: 'rec', nameAttr: 'record', type: 'text' });
  assert.deepStrictEqual(plain(L.selectorHints('#orders >> role=row >> nth=2')), { role: 'row' });
  assert.deepStrictEqual(plain(L.selectorHints('ref=e4')), {});
});

test('heal: finds the changed elements from their saved fingerprints', () => {
  const before = page(BEFORE).__pneumatic;
  const fpSearch = before.describe('testid=search').fingerprint;
  const fpRec = before.describe('label="Record number"').fingerprint;

  const L = page(AFTER).__pneumatic;
  const s = L.heal('testid=search', fpSearch, 3);
  assert.strictEqual(s.count, 0);
  assert.strictEqual(s.candidates[0].selector, 'role=button[name="Search records"]', JSON.stringify(s));
  assert.ok(s.candidates[0].score > 0.4, JSON.stringify(s.candidates[0]));
  // Clear is a button too, but its name has nothing in common: ranked lower if at all
  const clear = s.candidates.find(c => c.name === 'Clear');
  assert.ok(!clear || clear.score < s.candidates[0].score);

  const r = L.heal('label="Record number"', fpRec, 3);
  assert.strictEqual(r.candidates[0].selector, 'role=textbox[name="Record #"]', JSON.stringify(r));
  assert.ok(r.candidates[0].why.includes('nameAttr'), JSON.stringify(r.candidates[0]));
});

test('heal without a fingerprint reads the selector', () => {
  const L = page(AFTER).__pneumatic;
  // unquoted names match by "contains", so this selector still works
  assert.strictEqual(L.heal('role=button[name=Search]', null, 3).count, 1);
  // quoted names are exact: broken, and the renamed button comes first
  const s = L.heal('role=button[name="Search"]', null, 3);
  assert.strictEqual(s.count, 0);
  assert.strictEqual(s.candidates[0].name, 'Search records', JSON.stringify(s));
  const t = L.heal('text="Search"', null, 3);
  assert.strictEqual(t.count, 0);
  assert.strictEqual(t.candidates[0].name, 'Search records');
  const none = L.heal('ref=e9', null, 3);
  assert.strictEqual(none.candidates.length, 0);
  assert.ok(none.note);
});

test('recorder still uses the shared selector logic', () => {
  const w = page(BEFORE, { recorder: true });
  assert.strictEqual(w.__pneumaticRecorder.bestSelector(w.document.querySelector('#go')), 'testid="search"');
  assert.strictEqual(w.__pneumaticRecorder.isSecret(w.document.querySelector('#pw'), ''), true);
});

test('a text assertion is not located by the text it checks', () => {
  const w = page('<div id="result"><span class="name">Example, Alice</span></div><button>Save</button>');
  const L = w.__pneumatic;
  assert.strictEqual(L.describe('#result .name').selector, 'text="Example, Alice"');
  const d = L.describe('#result .name', true);
  assert.ok(!d.selector.includes('Example'), d.selector);
  assert.strictEqual(L.queryAll(d.selector).length, 1);
  // a button's role name is its text too
  assert.ok(!L.describe('button', true).selector.includes('Save'));
});

test('a renamed button with the same id heals with a fair score', () => {
  const w = page('<button id="go">Search</button><button id="other">Find</button>');
  const want = { id: 'go', name: 'Find records', role: 'button', tag: 'button', text: 'Find records' };
  const r = w.__pneumatic.heal('role=button[name="Find records"]', want, 3);
  assert.strictEqual(r.candidates[0].selector, 'role=button[name="Search"]');
  assert.ok(r.candidates[0].score >= 0.5, String(r.candidates[0].score));
});

// A redesign that moves the top navigation into a sidebar: every link's id changes
// (nav-* to side-*), but each still has its name and still goes to the same page.
const NAV_BEFORE = `
<nav><a id="nav-orders" href="/desk/index.html">Orders</a>
<a id="nav-new" href="/desk/new.html">New order</a>
<a id="nav-reports" href="/desk/reports.html">Reports</a></nav>`;
const NAV_AFTER = `
<aside><a id="side-orders" href="/desk/index.html">Orders</a>
<a id="side-new" href="/desk/new.html">New order</a>
<a id="side-reports" href="/desk/reports.html">Reports</a>
<a id="side-reports-old" href="/desk/reports-archive.html">Reports archive</a></aside>`;

test('a link keeps where it goes in its fingerprint, as a path with ids masked', () => {
  const w = page('<a id="o" href="/desk/order.html?id=ORD-1002">Open</a><a id="p" href="/patients/123456/chart">Chart</a>');
  const L = w.__pneumatic;
  assert.strictEqual(L.fingerprint(w.document.querySelector('#o')).to, '/desk/order.html');
  // a record number in the path is never kept
  assert.strictEqual(L.fingerprint(w.document.querySelector('#p')).to, '/patients/:id/chart');
});

test('heal: a navigation link moved to a sidebar scores on its name and its target', () => {
  const before = page(NAV_BEFORE).__pneumatic;
  const fp = before.describe('#nav-reports').fingerprint;
  assert.strictEqual(fp.to, '/desk/reports.html');
  const r = page(NAV_AFTER).__pneumatic.heal('#nav-reports', fp, 3);
  assert.strictEqual(r.count, 0);
  const best = r.candidates[0];
  assert.strictEqual(best.selector, 'role=link[name="Reports"]', JSON.stringify(r));
  assert.ok(best.why.includes('to'), JSON.stringify(best));
  // above the heal floor (0.8), but not so high that it is accepted without a person
  assert.ok(best.score >= 0.8 && best.score < 0.9, String(best.score));
  // the archive link shares words with the target path, and gets nothing for it
  const archive = r.candidates.find(c => c.name === 'Reports archive');
  assert.ok(!archive || !archive.why.includes('to'), JSON.stringify(archive));
});
