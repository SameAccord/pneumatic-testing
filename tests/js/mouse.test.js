// pneumatic.js support for the driver's mouse actions: the point to act on (center or a position
// inside the element) and the HTML5 dragstart flag the driver checks after each move.
const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');

const HTML = '<div id="card" draggable="true">Card</div><div id="zone">Drop here</div>';

test('check() acts on the center, or on a position inside the element', async () => {
  const w = page(HTML);
  // dom.js gives every element the box x 10, y 10, 50 x 20
  const center = await w.__pneumatic.check('#card', 'stable', false);
  assert.strictEqual(center.ok, true);
  assert.deepStrictEqual([center.x, center.y], [35, 20]);
  assert.deepStrictEqual({ ...center.box }, { x: 10, y: 10, width: 50, height: 20 });
  const at = await w.__pneumatic.check('#card', 'stable', false, { x: 5, y: 4 });
  assert.deepStrictEqual([at.x, at.y], [15, 14]);
  // without a position the old call still works the same
  const enabled = await w.__pneumatic.check('#zone', 'enabled', false);
  assert.strictEqual(enabled.ok, true);
});

test('a hit test at a position names that position when something covers it', async () => {
  const w = page(HTML);
  w.document.elementFromPoint = () => w.document.querySelector('#zone');
  const r = await w.__pneumatic.check('#card', 'stable-click', false, { x: 2, y: 3 });
  assert.strictEqual(r.ok, false);
  assert.match(r.reason, /at \(2, 3\) in the element: div#zone/);
  w.document.elementFromPoint = () => w.document.querySelector('#card');
  assert.strictEqual((await w.__pneumatic.check('#card', 'stable-click', false)).ok, true);
});

test('dragStarted() reports a dragstart since armDrag()', () => {
  const w = page(HTML);
  const L = w.__pneumatic;
  assert.strictEqual(L.dragStarted(), false);
  L.armDrag();
  assert.strictEqual(L.dragStarted(), false);
  w.document.querySelector('#card').dispatchEvent(new w.Event('dragstart', { bubbles: true }));
  assert.strictEqual(L.dragStarted(), true);
  // arming again resets the flag and does not add a second listener
  L.armDrag();
  assert.strictEqual(L.dragStarted(), false);
  w.document.querySelector('#card').dispatchEvent(new w.Event('dragstart', { bubbles: true }));
  assert.strictEqual(L.dragStarted(), true);
});
