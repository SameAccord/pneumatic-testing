// pneumatic.js's DOM collectors on the security fixture pages (tests/fixtures/security). The Rust
// test feeds facts.json to the analyzer; this test checks pneumatic.js really reports those facts for
// the same HTML, so the collector and the rules are tested against one page.
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');
const { page } = require('./dom');

const DIR = path.join(__dirname, '../fixtures/security');
const URL = 'https://app.example.test/records';

function load(set) {
  const raw = fs.readFileSync(path.join(DIR, set, 'page.http'), 'utf8').replace(/\r\n/g, '\n');
  const html = raw.slice(raw.indexOf('\n\n') + 2);
  const w = page(html, { url: URL });
  // run the page's own inline scripts (jsdom here runs only what the test evaluates)
  for (const s of w.document.querySelectorAll('script')) w.eval(s.textContent);
  return w;
}
const facts = set => JSON.parse(fs.readFileSync(path.join(DIR, set, 'facts.json'), 'utf8'));
// jsdom objects come from another realm; compare as plain JSON
const plain = v => JSON.parse(JSON.stringify(v));

for (const set of ['issues', 'clean']) {
  test(`securityFacts matches ${set}/facts.json`, () => {
    const got = plain(load(set).__pneumatic.securityFacts());
    const want = facts(set);
    // jsdom has no secure-context notion for https: URLs; the Rust test sets it from the URL
    delete got.isSecureContext;
    delete want.isSecureContext;
    assert.deepStrictEqual(got, want);
  });
}

test('sensitiveSources reaches hidden inputs, attributes and storage on the issue page', () => {
  const src = plain(load('issues').__pneumatic.sensitiveSources());
  assert.ok(src.hidden.some(h => h.text === '123-45-6789' && /hidden input ssn/.test(h.loc)), JSON.stringify(src.hidden));
  assert.ok(src.attributes.some(a => a.name === 'data-email' && a.text === 'alice.example@example.test'));
  assert.ok(src.storage.some(s => s.key === 'auth_token'));
});

test('sensitiveSources finds no personal data on the clean page', () => {
  const src = plain(load('clean').__pneumatic.sensitiveSources());
  const text = JSON.stringify(src);
  for (const v of ['123-45-6789', '@example.test', '4111', '(555)']) assert.ok(!text.includes(v), v);
  assert.deepStrictEqual(src.storage, []);
});
