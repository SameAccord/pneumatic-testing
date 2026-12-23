const test = require('node:test');
const assert = require('node:assert');
const { page } = require('./dom');

const BANNER = '<div id="blazor-error-ui">An unhandled error has occurred. <a class="reload">Reload</a></div>';

function withReadyState(w, state) {
  Object.defineProperty(w.document, 'readyState', { configurable: true, get: () => state });
  return w;
}

test('error banner: not shown while the page loads and its stylesheet has not hidden it yet', () => {
  const w = withReadyState(page(BANNER), 'interactive');
  assert.strictEqual(w.__pneumatic.blazorState().errorShown, false);
});

test('error banner: shown when Blazor turns it on, even during load', () => {
  const w = withReadyState(page(BANNER), 'interactive');
  w.document.getElementById('blazor-error-ui').style.display = 'block';
  const st = w.__pneumatic.blazorState();
  assert.strictEqual(st.errorShown, true);
  assert.match(st.errorText, /unhandled error/);
});

test('error banner: visible after load counts, hidden does not', () => {
  const w = withReadyState(page(BANNER), 'complete');
  assert.strictEqual(w.__pneumatic.blazorState().errorShown, true);
  const hidden = withReadyState(page('<style>#blazor-error-ui{display:none}</style>' + BANNER), 'complete');
  assert.strictEqual(hidden.__pneumatic.blazorState().errorShown, false);
});
