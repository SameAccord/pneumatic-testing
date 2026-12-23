// The fake clock (src/js/clock.js) in a bare JS realm: no DOM needed.
const test = require('node:test');
const assert = require('node:assert');
const vm = require('vm');
const { src } = require('./dom');

const START = Date.UTC(2026, 2, 8, 7, 59, 0); // 2026-03-08T07:59:00Z

function realm(init) {
  const ctx = vm.createContext({
    setTimeout, clearTimeout, setInterval, clearInterval,
    performance: { now: performance.now.bind(performance) },
  });
  const full = { date: START, paused: true, fixed: null, keepReal: ['/_framework/'], realAt: 0, ...init };
  vm.runInContext(src('clock.js').replace('__PNEUMATIC_CLOCK_INIT__', JSON.stringify(full)), ctx);
  const run = (code, filename = 'http://app.test/app.js') => vm.runInContext(code, ctx, { filename });
  const clock = run("globalThis[Symbol.for('pneumatic.clock')]");
  return { ctx, run, clock };
}

test('a paused clock stands still at its start, and Date behaves like Date', async () => {
  const { run } = realm();
  assert.strictEqual(run('Date.now()'), START);
  assert.strictEqual(run('new Date().toISOString()'), '2026-03-08T07:59:00.000Z');
  assert.strictEqual(run('new Date(0).getTime()'), 0);
  assert.strictEqual(run('new Date(2020, 0, 1) instanceof Date'), true);
  assert.strictEqual(run('typeof Date()'), 'string');
  assert.strictEqual(run('Date.UTC(1970, 0, 1)'), 0);
  assert.strictEqual(run('class D extends Date {}; new D() instanceof D && new D().getTime()'), START);
  await new Promise(r => setTimeout(r, 30));
  assert.strictEqual(run('Date.now()'), START, 'paused: real time does not move it');
});

test('run_for fires a 15-minute idle timer and every interval tick, in order', async () => {
  const { run, clock } = realm();
  run(`globalThis.log = [];
       setTimeout(() => log.push('idle ' + new Date().toISOString()), 15 * 60 * 1000);
       globalThis.n = 0; setInterval(() => n++, 60 * 1000);`);
  let s = await clock.runFor(14 * 60 * 1000);
  assert.deepStrictEqual(run('log').length, 0);
  assert.strictEqual(run('n'), 14);
  s = await clock.runFor(60 * 1000);
  assert.deepStrictEqual(Array.from(run('log')), ['idle 2026-03-08T08:14:00.000Z']);
  assert.strictEqual(run('n'), 15);
  assert.strictEqual(s.time_ms, START + 15 * 60 * 1000);
  assert.strictEqual(s.paused, true);
  assert.strictEqual(s.timers, 1, 'the interval is still waiting');
});

test('promise callbacks run between timers', async () => {
  const { run, clock } = realm();
  run(`globalThis.seen = [];
       setTimeout(() => Promise.resolve().then(() => seen.push('a then')), 10);
       setTimeout(() => seen.push('b'), 20);`);
  await clock.runFor(30);
  assert.deepStrictEqual(Array.from(run('seen')), ['a then', 'b']);
});

test('fast_forward fires each due timer once, like a laptop waking up', async () => {
  const { run, clock } = realm();
  run('globalThis.n = 0; setInterval(() => n++, 1000);');
  await clock.fastForward(10 * 1000);
  assert.strictEqual(run('n'), 1);
});

test('set_system_time moves the date, also back, without firing timers', async () => {
  const { run, clock } = realm();
  run('globalThis.fired = false; setTimeout(() => fired = true, 1000);');
  clock.setSystemTime(START - 3600 * 1000);
  assert.strictEqual(run('Date.now()'), START - 3600 * 1000);
  clock.setSystemTime('2027-01-01T00:00:00Z');
  assert.strictEqual(run('new Date().getUTCFullYear()'), 2027);
  assert.strictEqual(run('fired'), false);
  await clock.runFor(1000);
  assert.strictEqual(run('fired'), true, 'timers keep their own schedule');
});

test('pause_at runs on to a time and refuses to go back', async () => {
  const { run, clock } = realm();
  run('globalThis.hit = 0; setTimeout(() => hit++, 30 * 1000);');
  const s = await clock.pauseAt('2026-03-08T08:00:00Z');
  assert.strictEqual(s.iso, '2026-03-08T08:00:00.000Z');
  assert.strictEqual(run('hit'), 1);
  await assert.rejects(clock.pauseAt(START), /before the clock's time/);
});

test('a fixed time holds Date while timers keep running', async () => {
  const { run, clock } = realm();
  clock.setFixedTime(0);
  run('globalThis.t = -1; setTimeout(() => t = Date.now(), 500);');
  await clock.runFor(1000);
  assert.strictEqual(run('t'), 0);
  clock.setFixedTime(null);
  assert.strictEqual(run('Date.now()'), START + 1000);
});

test('timers of Blazor framework scripts keep real time', async () => {
  const { run, clock } = realm();
  run('globalThis.hb = 0; setTimeout(() => hb++, 10);', 'http://app.test/_framework/blazor.web.js');
  run('globalThis.app = 0; setTimeout(() => app++, 10);');
  assert.strictEqual(clock.state().timers, 1, 'only the app timer is on the fake clock');
  await new Promise(r => setTimeout(r, 40));
  assert.strictEqual(run('hb'), 1, 'real timer fired with real time');
  assert.strictEqual(run('app'), 0, 'paused clock: app timer waits');
  run('clearTimeout(1000000)');
  assert.strictEqual(clock.state().timers, 0);
});

test('a running clock fires timers with real time', async () => {
  const { run } = realm({ paused: false });
  run('globalThis.done = false; setTimeout(() => done = true, 15);');
  await new Promise(r => setTimeout(r, 60));
  assert.strictEqual(run('done'), true);
  const d = run('Date.now()') - START;
  assert.ok(d >= 15 && d < 5000, `clock moved ${d} ms`);
});

test('a running clock carries on from where the last page left it', () => {
  const { run } = realm({ paused: false, realAt: Date.now() - 60 * 1000 });
  const d = run('Date.now()') - START;
  assert.ok(d >= 60 * 1000 && d < 65 * 1000, `started ${d} ms on`);
});

test('installing twice keeps the first clock', () => {
  const { ctx, run } = realm();
  vm.runInContext(src('clock.js').replace('__PNEUMATIC_CLOCK_INIT__', JSON.stringify({ date: 0, paused: true })), ctx);
  assert.strictEqual(run('Date.now()'), START);
});
