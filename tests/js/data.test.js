// pneumatic.js's column reader and page inventory on the data fixtures (tests/fixtures/data). The
// Rust test (tests/data_checks.rs) runs the format, sort and PDF checks on columns.json and
// inventory.json; this test proves pneumatic.js really reads those values from the same HTML.
// Set UPDATE=1 to rewrite the JSON after an intended change to the pages.
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');
const { page } = require('./dom');

const DIR = path.join(__dirname, '../fixtures/data');
const URL = 'https://app.example.test/statement';
const HEADERS = ['Date', 'Order', 'Customer', 'Amount', 'Rate', 'Phone'];
const plain = v => JSON.parse(JSON.stringify(v));

function read(set) {
  const w = page(fs.readFileSync(path.join(DIR, set, 'page.html'), 'utf8'), { url: URL });
  const columns = {};
  for (const h of HEADERS) columns[h] = plain(w.__pneumatic.column('#orders', h));
  return { columns, inventory: plain(w.__pneumatic.inventory({ maxRows: 50 })) };
}

for (const set of ['issues', 'clean']) {
  test(`column() and inventory() match ${set}/*.json`, () => {
    const got = read(set);
    for (const [name, value] of [['columns', got.columns], ['inventory', got.inventory]]) {
      const file = path.join(DIR, set, name + '.json');
      if (process.env.UPDATE) fs.writeFileSync(file, JSON.stringify(value, null, 2) + '\n');
      assert.deepStrictEqual(value, JSON.parse(fs.readFileSync(file, 'utf8')));
    }
  });
}

test('column() keeps a non-breaking space and drops HTML indentation', () => {
  const { columns } = read('issues');
  assert.strictEqual(columns.Amount.cells[4].raw, '$89.05 ');
  assert.strictEqual(columns.Customer.cells[4].raw, 'Drew Patel');
  assert.strictEqual(columns.Date.cells[0].raw, '03-28-2026');
});

test('column() by 1-based index, quoted exact header, and a list selector', () => {
  const w = page(fs.readFileSync(path.join(DIR, 'clean', 'page.html'), 'utf8'), { url: URL });
  assert.strictEqual(w.__pneumatic.column('#orders', '4').header, 'Amount');
  assert.strictEqual(w.__pneumatic.column('#orders', '"Rate"').cells[0].raw, '7.5%');
  assert.deepStrictEqual(plain(w.__pneumatic.column('#summary dd').cells.map(c => c.raw)), ['ACC-20417', '03/31/2026', '$1,284.70']);
  assert.throws(() => w.__pneumatic.column('#orders', 'Total'), /no column "Total"/);
});

test('column() reads an ARIA grid', () => {
  const w = page(`<div role="grid" id="g">
    <div role="row"><div role="columnheader">Name</div><div role="columnheader">Due</div></div>
    <div role="row"><div role="gridcell">A</div><div role="gridcell">01/02/2026</div></div>
    <div role="row"><div role="gridcell">B</div><div role="gridcell">1-3-2026</div></div>
  </div>`, { url: URL });
  assert.deepStrictEqual(plain(w.__pneumatic.column('#g', 'Due').cells.map(c => c.raw)), ['01/02/2026', '1-3-2026']);
});

test('grid() reads every column of a table, colspan aware, skipping the footer', () => {
  const w = page(`<table id="t">
    <thead><tr><th>Order #</th><th>Customer</th><th>Total</th><th>Actions</th></tr></thead>
    <tbody>
      <tr><td>1001</td><td>Sample, Ada</td><td>$1,200.00</td><td><button>Edit</button></td></tr>
      <tr><td colspan="2">1002 (merged)</td><td>$12.70</td><td></td></tr>
      <tr><td>1003</td><td><input value="Sample, Cy"></td><td>$3.00</td><td></td></tr>
    </tbody>
    <tfoot><tr><td colspan="2">Total</td><td>$1,215.70</td><td></td></tr></tfoot>
  </table>`, { url: URL });
  const g = w.__pneumatic.grid('#t');
  assert.deepStrictEqual(plain(g.headers), ['Order #', 'Customer', 'Total', 'Actions']);
  assert.strictEqual(g.rows.length, 3);
  assert.deepStrictEqual(plain(g.rows[0].cells), ['1001', 'Sample, Ada', '$1,200.00', 'Edit']);
  assert.deepStrictEqual(plain(g.rows[1].cells), ['1002 (merged)', '1002 (merged)', '$12.70', '']);
  assert.strictEqual(g.rows[2].cells[1], 'Sample, Cy');
  assert.match(g.rows[0].loc, /tr/);
  assert.strictEqual(w.__pneumatic.grid('#t', 2).rows.length, 2);
  assert.throws(() => w.__pneumatic.grid('#nope'), /no table matches/);
});

test('grid() names columns 1, 2, 3 when there is no header row', () => {
  const w = page(`<div role="grid" id="g">
    <div role="row"><div role="gridcell">A</div><div role="gridcell">1</div></div>
    <div role="row"><div role="gridcell">B</div><div role="gridcell">2</div></div>
  </div>`, { url: URL });
  const g = w.__pneumatic.grid('#g');
  assert.deepStrictEqual(plain(g.headers), ['1', '2']);
  assert.deepStrictEqual(plain(g.rows.map(r => r.cells[0])), ['A', 'B']);
});
