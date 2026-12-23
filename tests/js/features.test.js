// Feature inventory: what a page offers, by role and name, without values or row data.
const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');
const plain = o => JSON.parse(JSON.stringify(o));

const HTML = `
<h1>Records</h1>
<nav><a href="/home">Home</a><a href="/reports">Reports</a><a href="https://elsewhere.test/x">Docs</a></nav>
<form aria-label="Search records">
  <label for="q">Record number</label><input id="q" name="record" required value="123-45-6789">
  <button data-testid="search">Search</button>
</form>
<table><thead><tr><th>Name</th><th></th></tr></thead><tbody>
  <tr><td><a href="/records/1042">Example, Alice</a></td><td><button>Edit</button></td></tr>
  <tr><td><a href="/records/1043">Sample, Bruno</a></td><td><button>Edit</button></td></tr>
</tbody></table>
<button style="display:none">Hidden</button>`;

test('features: controls by role and name, no values, row data collapsed', () => {
  const w = page(HTML, { url: 'http://127.0.0.1:8080/records/77?tab=1' });
  const r = plain(w.__pneumatic.features());
  assert.strictEqual(r.path, '/records/:id');
  const by = (role, name) => r.features.find(f => f.role === role && f.name === name);
  assert.ok(by('heading', 'Records'));
  assert.strictEqual(by('link', 'Reports').to, '/reports');
  assert.strictEqual(by('link', 'Docs').external, 'elsewhere.test');
  assert.ok(by('form', 'Search records'));
  const field = r.features.find(f => f.label === 'Record number');
  assert.strictEqual(field.nameAttr, 'record');
  assert.strictEqual(field.form, 'Search records');
  assert.strictEqual(field.required, true);
  assert.strictEqual(by('button', 'Search').testid, 'search');
  // the Edit button on every row is one feature; the record names are data
  assert.strictEqual(r.features.filter(f => f.name === 'Edit').length, 1);
  assert.strictEqual(by('button', 'Edit').rows, true);
  assert.ok(!by('link', 'Example, Alice'));
  assert.ok(!by('button', 'Hidden'));
  assert.ok(!JSON.stringify(r).includes('6789'), 'field values never appear');
});
