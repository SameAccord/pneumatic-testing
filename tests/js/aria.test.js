const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');

const HTML = `
<main>
  <input type="checkbox" id="a" aria-label="Allergies" checked>
  <input type="checkbox" id="b" aria-label="Bloods">
  <input type="checkbox" id="m" aria-label="All">
  <div role="checkbox" id="c" aria-checked="mixed" aria-label="Consent">x</div>
  <div role="switch" id="s" aria-checked="true" aria-label="Alerts">on</div>
  <button id="bold" aria-pressed="true">Bold</button>
  <button id="ital" aria-pressed="false">Italic</button>
  <button id="plain">Plain</button>
  <button id="menu" aria-expanded="false">Menu</button>
  <button id="open" aria-expanded="true">Open</button>
  <div role="tablist"><div role="tab" aria-selected="true">Vitals</div><div role="tab">Notes</div></div>
  <select id="sel"><option>One</option><option selected>Two</option></select>
  <fieldset disabled><legend><button id="inlegend">Legend</button></legend><button id="infs">In set</button></fieldset>
  <div aria-disabled="true"><button id="aria-off">Aria off</button></div>
  <button id="on">On</button>
</main>`;

const plain = v => JSON.parse(JSON.stringify(v));
function ids(L, sel) { return plain(L.queryAll(sel).map(e => e.id)); }

test('outlines show what is in a field, but of a password only its length', () => {
  const L = page(`<main>
    <input id="user" aria-label="User" value="nurse7">
    <input id="pw" type="password" aria-label="Password" value="hunter2">
    <input id="code" autocomplete="one-time-code" aria-label="Code" value="493021">
  </main>`).__pneumatic;
  const all = L.snapshot(100) + JSON.stringify(L.ariaTree('main'));
  assert.match(all, /nurse7/);
  assert.doesNotMatch(all, /hunter2|493021/);
  assert.match(all, /\(7 characters\)/);
});

test('role filters: checked, mixed and native checkboxes', () => {
  const w = page(HTML);
  w.document.getElementById('m').indeterminate = true;
  const L = w.__pneumatic;
  assert.deepStrictEqual(ids(L, 'role=checkbox[checked]'), ['a']);
  assert.deepStrictEqual(ids(L, 'role=checkbox[checked=true]'), ['a']);
  assert.deepStrictEqual(ids(L, 'role=checkbox[checked=false]'), ['b']);
  assert.deepStrictEqual(ids(L, 'role=checkbox[checked=mixed]'), ['m', 'c']);
  assert.deepStrictEqual(ids(L, 'role=switch[checked]'), ['s']);
  assert.deepStrictEqual(ids(L, 'role=checkbox[name=Allergies][checked]'), ['a']);
});

test('role filters: pressed, expanded, selected, disabled', () => {
  const L = page(HTML).__pneumatic;
  assert.deepStrictEqual(ids(L, 'role=button[pressed]'), ['bold']);
  assert.deepStrictEqual(ids(L, 'role=button[pressed=false]').slice(0, 2), ['ital', 'plain']);
  assert.deepStrictEqual(ids(L, 'role=button[expanded]'), ['open']);
  // a button with no aria-expanded is neither expanded nor collapsed
  assert.deepStrictEqual(ids(L, 'role=button[expanded=false]'), ['menu']);
  assert.deepStrictEqual(L.queryAll('role=tab[selected]').map(e => e.textContent).join('|').split('|'), ['Vitals']);
  assert.deepStrictEqual(L.queryAll('role=tab[selected=false]').map(e => e.textContent).join('|').split('|'), ['Notes']);
  assert.deepStrictEqual(L.queryAll('role=option[selected]').map(e => e.textContent).join('|').split('|'), ['Two']);
  assert.deepStrictEqual(ids(L, 'role=button[disabled]'), ['infs', 'aria-off']);
  assert.ok(ids(L, 'role=button[disabled=false]').includes('inlegend'), 'the first legend stays enabled');
  assert.ok(ids(L, 'role=button[disabled=false]').includes('on'));
});

test('role filters: wrong role or value is an error', () => {
  const L = page(HTML).__pneumatic;
  assert.throws(() => L.queryAll('role=link[pressed]'), /only supported for roles button/);
  assert.throws(() => L.queryAll('role=button[checked]'), /only supported for roles checkbox/);
  assert.throws(() => L.queryAll('role=tab[selected=mixed]'), /takes true or false/);
  assert.ok(L.probe('role=button[pressed=maybe]', null).error);
});

test('aria tree: roles, names, states, text and see-through wrappers', () => {
  const w = page(`
<nav aria-label="Main"><ul><li><a href="/a">Home</a></li><li>Plain <b>bold</b> text</li></ul></nav>
<h2>Orders</h2>
<div><p>Hello <span>there</span></p></div>
<label for="n">Name</label><input id="n" value="Alice">
<input type="checkbox" aria-label="Flag" checked>
<button aria-expanded="false" disabled>More</button>
<div style="display:none"><button>Hidden</button></div>
<div aria-hidden="true">secret</div>
<img alt="Logo" src="x.png">`);
  const t = w.__pneumatic.ariaTree('body');
  assert.strictEqual(t.count, 1);
  const n = JSON.parse(JSON.stringify(t.nodes));
  assert.deepStrictEqual(n[0], {
    role: 'navigation', name: 'Main', children: [{
      role: 'list', name: '', children: [
        { role: 'listitem', name: '', children: [{ role: 'link', name: 'Home', children: [] }] },
        { role: 'listitem', name: '', children: ['Plain bold text'] },
      ],
    }],
  });
  assert.deepStrictEqual(n[1], { role: 'heading', name: 'Orders', level: 2, children: [] });
  // neighbouring text joins up, as in Playwright
  assert.strictEqual(n[2], 'Hello there Name');
  assert.deepStrictEqual(n[3], { role: 'textbox', name: 'Name', children: ['Alice'] });
  assert.deepStrictEqual(n[4], { role: 'checkbox', name: 'Flag', checked: true, children: [] });
  assert.deepStrictEqual(n[5], { role: 'button', name: 'More', expanded: false, disabled: true, children: [] });
  assert.deepStrictEqual(n[6], { role: 'img', name: 'Logo', children: [] });
  assert.strictEqual(n.length, 7);
});

test('aria tree: no match, and the first of several matches', () => {
  const L = page('<ul><li>a</li></ul><ul><li>b</li></ul>').__pneumatic;
  assert.deepStrictEqual(JSON.parse(JSON.stringify(L.ariaTree('#nope'))), { count: 0, nodes: [] });
  const t = L.ariaTree('ul');
  assert.strictEqual(t.count, 2);
  assert.strictEqual(t.nodes[0].children[0].children[0], 'a');
});

test('aria tree: select options carry selected', () => {
  const L = page('<select aria-label="Ward"><option>North</option><option selected>South</option></select>').__pneumatic;
  const n = JSON.parse(JSON.stringify(L.ariaTree('select').nodes));
  assert.deepStrictEqual(n[0].children, [
    { role: 'option', name: 'North', selected: false, children: [] },
    { role: 'option', name: 'South', selected: true, children: [] },
  ]);
});
