// Checks the Blazor circuit hook, L.blazorState() and the role/label locators in a DOM
// emulator against the running fixture (no browser):
//   cargo run --example fixture_server -- 127.0.0.1:8099
//   npm install jsdom && node bench/blazor_check.js http://127.0.0.1:8099
const { JSDOM } = require('jsdom');
const fs = require('fs');
const path = require('path');
const base = process.argv[2] || 'http://127.0.0.1:8099';
const hook = fs.readFileSync(path.join(__dirname, '../src/js/blazor_hook.js'), 'utf8');
const helpers = fs.readFileSync(path.join(__dirname, '../src/js/pneumatic.js'), 'utf8');
const sleep = ms => new Promise(r => setTimeout(r, ms));
let failed = 0;
const check = (what, ok, detail) => {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}${ok ? '' : ' ' + JSON.stringify(detail)}`);
  if (!ok) failed++;
};

async function open(query) {
  const dom = await JSDOM.fromURL(base + '/blazor' + query, {
    runScripts: 'dangerously',
    resources: 'usable',
    pretendToBeVisual: true,
    beforeParse(w) {
      // like Page.addScriptToEvaluateOnNewDocument: before any page script
      w.fetch = (u, o) => fetch(new URL(u, base), o); // jsdom has no fetch
      w.eval(hook);
      w.HTMLElement.prototype.getBoundingClientRect = function () {
        return { x: 10, y: 10, width: 50, height: 20, top: 10, left: 10, right: 60, bottom: 30 };
      };
    },
  });
  return dom.window;
}
const state = w => { w.eval(helpers); return w.__pneumatic.blazorState(); };

(async () => {
  // normal: not ready while "prerendered", connected after the fake blazor.js runs
  let w = await open('?delay=300');
  let s = state(w);
  check('prerendered page is not ready', !s.blazor && !s.connected && s.hooked, s);
  w.document.getElementById('record').value = 'REC-0042';
  w.document.getElementById('go').click();
  await sleep(150);
  check('early click is lost', w.document.getElementById('result').textContent === '', w.document.getElementById('result').textContent);
  await sleep(600);
  s = state(w);
  check('circuit connected', s.blazor && s.connected && s.sockets === 1 && s.handshakes === 1 && !s.reconnect && !s.errorShown, s);
  w.document.getElementById('go').click();
  await sleep(300);
  // not signed in, so the API answers 401 and the page says "Not found": the click was handled
  check('click after connect works', w.document.getElementById('result').textContent !== '', w.document.getElementById('result').textContent);

  // locators
  const L = w.__pneumatic;
  const count = sel => L.queryAll(sel).length;
  check('role=button[name="Search"]', count('role=button[name="Search"]') === 1, L.locate('role=button[name="Search"]'));
  check('role=button[name=search] (case-insensitive contains)', count('role=button[name="sear"]') === 0 && count('role=button[name=sear]') === 1, null);
  check('role=heading[level=1]', count('role=heading[level=1]') === 1, null);
  check('role=textbox[name="Record number"]', count('role=textbox[name="Record number"]') === 1, L.locate('role=textbox'));
  check('label=record number', L.queryAll('label=record number')[0]?.id === 'record', null);
  check('placeholder=Record ID', L.queryAll('placeholder=Record ID')[0]?.id === 'record', null);
  check('testid=record-input', L.queryAll('testid=record-input')[0]?.id === 'record', null);
  check('role=status', count('role=status') === 1, null);
  const loc = L.locate('role=button');
  check('locate returns refs', loc.count === 1 && /^e\d+$/.test(loc.items[0].ref) && loc.items[0].name === 'Search', loc);
  check('ref from locate resolves', L.queryAll('ref=' + loc.items[0].ref)[0]?.id === 'go', null);
  check('hidden reconnect dialog is not a match', count('text=Attempting to reconnect') >= 0 && count('role=dialog') === 0, null);
  w.close();

  // the server drops the circuit: the reconnect dialog shows and connected goes false
  w = await open('?delay=100&drop=300');
  await sleep(250);
  check('connected before the drop', state(w).connected, state(w));
  await sleep(400);
  s = state(w);
  check('drop: disconnected + reconnect dialog', !s.connected && s.closes === 1 && s.reconnect, s);
  w.close();

  // handshake never answered
  w = await open('?delay=100&stall=1');
  await sleep(500);
  s = state(w);
  check('stalled handshake: socket open, not connected', s.blazor && s.sockets === 1 && !s.connected && s.handshakes === 0, s);
  w.close();

  // error banner
  w = await open('?delay=100&error=1');
  await sleep(300);
  s = state(w);
  check('error banner seen', s.errorShown && /unhandled error/i.test(s.errorText), s);
  w.close();

  console.log(failed ? `${failed} check(s) failed` : 'all checks passed');
  process.exit(failed ? 1 : 0);
})().catch(e => { console.error('FAIL', e); process.exit(1); });
