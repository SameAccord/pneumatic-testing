// Checks src/js/pneumatic.js in a DOM emulator (no browser): npm install jsdom, then
// node bench/pneumatic_js_check.js src/js/pneumatic.js
const { JSDOM } = require('jsdom');
const fs = require('fs');
const helpers = fs.readFileSync(process.argv[2], 'utf8');
const dom = new JSDOM(`<!doctype html><title>T</title><body>
<h1>Sign in</h1>
<form id="login" action="/x"><label for="u">User</label><input id="u" name="username">
<input id="p" type="password" name="password" placeholder="Password">
<button id="signin">Sign in</button></form>
<a href="/a" target="_blank">ext</a>
<ul><li>One</li><li>Two</li></ul>
<select id="s"><option value="1">A</option><option value="2" selected>B</option></select>
<input type="checkbox" id="c" checked aria-label="Remember me">
</body>`, { runScripts: 'outside-only', url: 'http://localhost/' });
const w = dom.window;
// jsdom has no layout: give elements a size so visibility checks pass
w.HTMLElement.prototype.getBoundingClientRect = function () { return { x: 10, y: 10, width: 50, height: 20, top: 10, left: 10, right: 60, bottom: 30 }; };
w.HTMLElement.prototype.scrollIntoView = function(){};
w.requestAnimationFrame = cb => setTimeout(cb, 0);
w.eval(helpers);
const L = w.__pneumatic;
(async () => {
  console.log(L.snapshot(100));
  console.log('text= count', L.queryAll('text=Sign in').length, L.queryAll('text=Sign in').map(e => e.tagName));
  console.log('exact', L.queryAll('text="Sign in"').map(e => e.tagName));
  console.log('xpath', L.queryAll('//li').length, 'css', L.queryAll('#p').length);
  console.log('ref e1', L.queryAll('ref=e1').map(e => e.tagName));
  w.document.elementFromPoint = () => w.document.getElementById('signin');
  console.log('check', JSON.stringify(await L.check('#signin', 'stable-click', true)));
  console.log('facts', JSON.stringify(L.securityFacts()));
})().catch(e => { console.error('FAIL', e); process.exit(1); });
