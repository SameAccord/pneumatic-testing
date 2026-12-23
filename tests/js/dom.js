// Shared helper: a jsdom window with pneumatic.js (and optionally recorder.js) loaded. jsdom has no
// layout, so every element gets a fixed box unless it is display:none / hidden.
const { JSDOM } = require('jsdom');
const fs = require('fs');
const path = require('path');
const src = f => fs.readFileSync(path.join(__dirname, '../../src/js', f), 'utf8');

function page(html, { recorder = false, url = 'http://127.0.0.1:8080/' } = {}) {
  const dom = new JSDOM(html, { runScripts: 'outside-only', pretendToBeVisual: true, url });
  const w = dom.window;
  w.HTMLElement.prototype.getBoundingClientRect = function () {
    return { x: 10, y: 10, width: 50, height: 20, top: 10, left: 10, right: 60, bottom: 30 };
  };
  // jsdom has no innerText; the helpers fall back to textContent
  w.eval(src('pneumatic.js'));
  if (recorder) w.eval(src('recorder.js'));
  return w;
}
module.exports = { page, src };
