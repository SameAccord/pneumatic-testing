// Fake clock for pneumatic (see src/clock.rs). Replaces Date, setTimeout, setInterval and
// performance.now in the page so tests can move time on: an idle logoff after 15 minutes, a
// shift change at 07:00, midnight, a daylight-saving jump. requestAnimationFrame and the
// browser's own timers are left alone, and so are timers started by scripts whose URL
// contains one of `keepReal` (by default Blazor's `/_framework/` scripts, so the SignalR
// heartbeat of a Blazor Server circuit keeps real time while the app's own timers jump).
// Installed once per document, before the page's scripts, with its starting state in INIT.
// Kept in one file so it can be syntax-checked with `node --check`.
(() => {
  const KEY = Symbol.for('pneumatic.clock');
  if (globalThis[KEY]) return;
  const INIT = __PNEUMATIC_CLOCK_INIT__;

  const real = {
    Date: globalThis.Date,
    setTimeout: globalThis.setTimeout.bind(globalThis),
    clearTimeout: globalThis.clearTimeout.bind(globalThis),
    setInterval: globalThis.setInterval.bind(globalThis),
    clearInterval: globalThis.clearInterval.bind(globalThis),
    perfNow: performance.now.bind(performance),
    Error: globalThis.Error,
  };
  // the real timers stay reachable for pneumatic's own page helpers
  Object.defineProperty(globalThis, Symbol.for('pneumatic.clock.real'), { value: real });
  const RealDate = real.Date;
  const MAX_DELAY = 2147483647;

  // Timers run on `ticks` (ms, never goes back). Date is dateBase + ticks, unless fixed.
  let anchorTicks = 0;
  let anchorReal = real.perfNow();
  let paused = !!INIT.paused;
  const perfBase = real.perfNow();
  // a running clock went on while the page navigated: add the real time since INIT was made
  let startDate = INIT.date;
  if (!paused && INIT.realAt) startDate += Math.max(0, RealDate.now() - INIT.realAt);
  let dateBase = startDate;
  let fixed = INIT.fixed == null ? null : INIT.fixed;
  const keepReal = (INIT.keepReal || []).filter(Boolean);

  const ticks = () => paused ? anchorTicks : anchorTicks + (real.perfNow() - anchorReal);
  const setTicks = t => { anchorTicks = t; anchorReal = real.perfNow(); };
  const dateNow = () => fixed != null ? fixed : Math.floor(dateBase + ticks());

  // ---- timers ----
  const timers = new Map(); // id -> {id, at, every, fn, args}
  let nextId = 1e6; // far from the ids of real timers started before install
  let handle = null;
  let fired = 0;

  function fromKeptScript() {
    if (!keepReal.length) return false;
    const stack = new real.Error().stack || '';
    return keepReal.some(k => stack.includes(k));
  }
  function add(fn, delay, args, every) {
    const d = Math.max(0, Math.min(MAX_DELAY, Number(delay) || 0));
    const id = nextId++;
    const call = typeof fn === 'function' ? fn : () => (0, eval)(String(fn));
    timers.set(id, { id, at: ticks() + d, every: every ? Math.max(1, d) : null, fn: call, args });
    arm();
    return id;
  }
  function next(limit) {
    let best = null;
    for (const t of timers.values()) {
      if (t.at <= limit && (!best || t.at < best.at || (t.at === best.at && t.id < best.id))) best = t;
    }
    return best;
  }
  function run(t) {
    if (t.every) t.at += t.every; else timers.delete(t.id);
    fired++;
    try { t.fn.apply(globalThis, t.args); } catch (e) { real.setTimeout(() => { throw e; }, 0); }
  }
  // While running, fire due timers off one real timeout aimed at the earliest one.
  function arm() {
    if (handle != null) { real.clearTimeout(handle); handle = null; }
    if (paused || !timers.size) return;
    let first = Infinity;
    for (const t of timers.values()) first = Math.min(first, t.at);
    handle = real.setTimeout(tick, Math.max(0, Math.min(MAX_DELAY, first - ticks())));
  }
  function tick() {
    handle = null;
    const now = ticks();
    let t, guard = 0;
    while ((t = next(now)) && guard++ < 1000) run(t);
    arm();
  }

  const fake = {
    setTimeout(fn, delay, ...args) {
      return fromKeptScript() ? real.setTimeout(fn, delay, ...args) : add(fn, delay, args, false);
    },
    setInterval(fn, delay, ...args) {
      return fromKeptScript() ? real.setInterval(fn, delay, ...args) : add(fn, delay, args, true);
    },
    clearTimeout(id) { if (timers.delete(id)) arm(); else real.clearTimeout(id); },
    clearInterval(id) { if (timers.delete(id)) arm(); else real.clearInterval(id); },
  };
  for (const k of Object.keys(fake)) {
    Object.defineProperty(fake[k], 'name', { value: k });
    fake[k].toString = () => `function ${k}() { [native code] }`;
    globalThis[k] = fake[k];
  }

  // ---- Date and performance.now ----
  function FakeDate(...a) {
    if (!new.target) return new RealDate(dateNow()).toString();
    const d = a.length === 0 ? new RealDate(dateNow()) : new RealDate(...a);
    if (new.target !== FakeDate) Object.setPrototypeOf(d, new.target.prototype);
    return d;
  }
  FakeDate.prototype = RealDate.prototype;
  FakeDate.now = () => dateNow();
  FakeDate.parse = RealDate.parse;
  FakeDate.UTC = RealDate.UTC;
  FakeDate.toString = () => 'function Date() { [native code] }';
  Object.defineProperty(FakeDate, 'name', { value: 'Date' });
  Object.defineProperty(RealDate.prototype, 'constructor', { value: FakeDate, writable: true, configurable: true });
  globalThis.Date = FakeDate;
  try {
    Object.defineProperty(performance, 'now', { value: () => perfBase + ticks(), configurable: true, writable: true });
  } catch (e) { /* left real */ }

  // ---- controls, driven from src/clock.rs ----
  const toMs = t => {
    const v = typeof t === 'number' ? t : new RealDate(t).getTime();
    if (!Number.isFinite(v)) throw new Error('not a time: ' + t);
    return v;
  };
  const yieldTask = () => new Promise(r => real.setTimeout(r, 0));
  const state = () => {
    const d = dateNow();
    return {
      time_ms: d,
      iso: new RealDate(d).toISOString(),
      local: new RealDate(d).toString(),
      paused,
      fixed: fixed != null,
      timers: timers.size,
      fired,
    };
  };
  const api = {
    state,
    // Move time on by ms, firing every timer that falls due in order (intervals repeat), as
    // if that much time had passed with the page open. Promise callbacks run between timers.
    async runFor(ms) {
      const wasPaused = paused;
      setTicks(ticks()); paused = true; arm();
      const target = anchorTicks + Math.max(0, ms);
      let t, n = 0;
      while ((t = next(target))) {
        setTicks(Math.max(anchorTicks, t.at));
        run(t);
        if (++n % 50 === 0) await yieldTask(); else await null;
        if (n > 200000) throw new Error('more than 200000 timers fired: an interval of 0 ms?');
      }
      setTicks(target);
      paused = wasPaused; setTicks(anchorTicks); arm();
      await yieldTask();
      return state();
    },
    // Jump ms ahead (a laptop waking from sleep): timers that fell due fire once, late.
    async fastForward(ms) {
      const target = ticks() + Math.max(0, ms);
      setTicks(target);
      const due = [...timers.values()].filter(t => t.at <= target).sort((a, b) => a.at - b.at || a.id - b.id);
      for (const t of due) {
        if (t.every) t.at = target + t.every; else timers.delete(t.id);
        fired++;
        try { t.fn.apply(globalThis, t.args); } catch (e) { real.setTimeout(() => { throw e; }, 0); }
        await null;
      }
      arm();
      await yieldTask();
      return state();
    },
    pause() { setTicks(ticks()); paused = true; arm(); return state(); },
    resume() { setTicks(ticks()); paused = false; arm(); return state(); },
    // Run on to a time of day (firing timers on the way) and stop there.
    async pauseAt(t) {
      const want = toMs(t);
      const now = dateNow();
      if (want < now) throw new Error(`pause_at ${new RealDate(want).toISOString()} is before the clock's time ${new RealDate(now).toISOString()}; use set_system_time to go back`);
      api.pause();
      await api.runFor(want - now);
      dateBase = want - ticks();
      return api.pause();
    },
    // Change the date without firing timers (the user changed the PC's clock, or a jump back).
    setSystemTime(t) { dateBase = toMs(t) - ticks(); return state(); },
    // Date always says this time (null: follow the clock again); timers keep running.
    setFixedTime(t) { fixed = t == null ? null : toMs(t); return state(); },
  };
  Object.defineProperty(globalThis, KEY, { value: api });
  arm();
})();
