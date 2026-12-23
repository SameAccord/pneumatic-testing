const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');

const HTML = `
<main>
  <section class="card" id="a"><h2>Open</h2><button>Save</button><span class="st">Draft</span></section>
  <section class="card" id="b"><h2>Closed</h2><button>Save</button><span class="st">Paid</span></section>
  <label for="em">Email</label><input id="em" placeholder="you@example.test" value="x">
  <select id="s" multiple><option value="1" selected>One</option><option value="2" selected>Two</option></select>
  <input type="checkbox" id="c" checked><button id="off" disabled class="btn primary">Off</button>
  <div style="display:none" id="hid">hidden text</div>
</main>`;

test('chains search inside earlier matches', () => {
  const L = page(HTML).__pneumatic;
  assert.strictEqual(L.queryAll('.card >> role=button[name="Save"]').length, 2);
  assert.strictEqual(L.queryAll('.card >> nth=1 >> button')[0].closest('section').id, 'b');
  assert.strictEqual(L.queryAll('.card >> nth=-1')[0].id, 'b');
  assert.strictEqual(L.queryAll('.card >> has-text=Paid')[0].id, 'b');
  assert.strictEqual(L.queryAll('div >> visible=false')[0].id, 'hid');
  assert.deepStrictEqual(Array.from(L.splitChain('a[title=">>"] >> text="x >> y"'), ), ['a[title=">>"]', 'text="x >> y"']);
});

test('probe reports what assertions need', () => {
  const L = page(HTML).__pneumatic;
  const p = L.probe('.card >> .st', null);
  assert.strictEqual(p.count, 2);
  assert.deepStrictEqual(Array.from(p.texts), ['Draft', 'Paid']);
  assert.strictEqual(p.text, 'Draft');
  const sel = L.probe('#s', null);
  assert.deepStrictEqual(Array.from(sel.values), ['1', '2']);
  const off = L.probe('#off', 'class');
  assert.strictEqual(off.enabled, false);
  assert.strictEqual(off.attr, 'btn primary');
  assert.deepStrictEqual(Array.from(off.classes), ['btn', 'primary']);
  assert.strictEqual(L.probe('#c', null).checked, true);
  assert.strictEqual(L.probe('label=Email', null).value, 'x');
  const none = L.probe('#nope', null);
  assert.strictEqual(none.count, 0);
  assert.strictEqual(none.attached, false);
  assert.ok(L.probe('role=button[name=', null).error, 'bad selector is reported, not thrown');
});

test('screenshot masks are added and removed', () => {
  const w = page(HTML);
  const n = w.__pneumatic.prepareScreenshot(['.st'], '#123456', true, true);
  assert.strictEqual(n, 2);
  assert.ok(w.document.getElementById('__pneumatic_shot'));
  assert.match(w.document.getElementById('__pneumatic_shot_style').textContent, /caret-color/);
  assert.deepStrictEqual(w.__pneumatic.maskCounts(['.st', '#nothing-here', 'role=button[name=']), [2, 0, 0]);
  w.__pneumatic.unprepareScreenshot();
  assert.strictEqual(w.document.getElementById('__pneumatic_shot'), null);
  assert.strictEqual(w.document.getElementById('__pneumatic_shot_style'), null);
});
