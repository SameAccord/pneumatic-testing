// Draws the shape-shifter screens (shifter.js works them out) and judges each click.
// Tests read what happened from window.__shifter; the stage itself gives nothing away.
'use strict';
(function () {
  const S = window.Shifter;
  const q = new URLSearchParams(location.search);
  const level = [1, 2, 3].includes(Number(q.get('level'))) ? Number(q.get('level')) : 1;
  const seed = Math.max(1, Number(q.get('seed')) || 1);
  const L = S.LEVELS[level];
  // ?every=MS changes the look on a timer at any level (0 turns it off); ?load=MS sets the
  // loading delay; ?transition=0 turns the animations off
  const every = q.has('every') ? Math.max(0, Number(q.get('every')) || 0) : L.every;
  const loadDelay = q.has('load') ? Math.max(0, Number(q.get('load')) || 0) : L.loadDelay;
  const transition = q.has('transition') ? Math.max(0, Number(q.get('transition')) || 0) : L.transition;
  // ?twins=1 puts the goal word on screen twice, each copy captioned; only one counts
  const twins = ['1', 'true', 'yes'].includes(q.get('twins'));
  const layoutOf = (g, prevGoal) => S.layout(seed, g, level, prevGoal, { twins });

  const $ = s => document.querySelector(s);
  const stage = $('#stage'), scene = $('#scene'), layer = $('#layer'), paint = $('#paint');
  const ctx = paint.getContext('2d');
  const blocker = $('#blocker'), skeleton = $('#skeleton');
  $('#level').value = String(level);
  $('#seed').value = String(seed);
  $('#twins').checked = twins;

  let cur = null, prev = null, gen = 0, changedAt = 0, loading = true, animating = false;
  let overlayUntil = 0, overlayBox = null, paused = false, timer = null, restyles = 0;
  const hits = [];

  const fontCss = t => `${t.italic ? 'italic ' : ''}${t.weight} ${t.size}px "${t.font}", sans-serif`;

  // a target drawn into a 2D context at its own origin, rotated about its centre
  function drawTarget(c, t, ox, oy) {
    c.save();
    c.translate(ox + t.w / 2, oy + t.h / 2);
    c.rotate((t.rotate * Math.PI) / 180);
    const x = -t.w / 2, y = -t.h / 2, rr = Math.min(t.radius, t.h / 2);
    c.beginPath();
    c.moveTo(x + rr, y);
    c.arcTo(x + t.w, y, x + t.w, y + t.h, rr);
    c.arcTo(x + t.w, y + t.h, x, y + t.h, rr);
    c.arcTo(x, y + t.h, x, y, rr);
    c.arcTo(x, y, x + t.w, y, rr);
    c.closePath();
    c.fillStyle = t.bg;
    c.fill();
    if (t.border) { c.lineWidth = 2; c.strokeStyle = t.fg; c.stroke(); }
    c.fillStyle = t.fg;
    c.font = fontCss(t);
    c.textAlign = 'center';
    c.textBaseline = 'middle';
    c.fillText(t.text, 0, 1);
    c.restore();
  }

  function drawBackground(lay) {
    ctx.clearRect(0, 0, S.STAGE.w, S.STAGE.h);
    ctx.fillStyle = lay.bg;
    ctx.fillRect(0, 0, S.STAGE.w, S.STAGE.h);
    if (lay.theme === 'busy') {
      // stripes and dots behind everything, the kind of noise a real screen has
      const r = S.mulberry32(S.mix(lay.seed, lay.gen, 77));
      ctx.lineWidth = 1;
      for (let i = 0; i < 40; i++) {
        ctx.strokeStyle = `hsla(${Math.floor(r() * 360)}, 40%, 55%, .35)`;
        ctx.beginPath();
        ctx.moveTo(r() * S.STAGE.w, r() * S.STAGE.h);
        ctx.lineTo(r() * S.STAGE.w, r() * S.STAGE.h);
        ctx.stroke();
      }
      for (let i = 0; i < 160; i++) {
        ctx.fillStyle = `hsla(${Math.floor(r() * 360)}, 50%, 50%, .25)`;
        ctx.fillRect(r() * S.STAGE.w, r() * S.STAGE.h, 3, 3);
      }
    }
  }

  function render(lay) {
    drawBackground(lay);
    layer.textContent = '';
    for (const t of lay.targets) {
      const box = `left:${t.x}px;top:${t.y}px;width:${t.w}px;height:${t.h}px;transform:rotate(${t.rotate}deg);`;
      if (t.render === 'canvas') {
        drawTarget(ctx, t, t.x, t.y);
      } else if (t.render === 'image') {
        // a picture of the button: no text anywhere in the page for it
        const off = document.createElement('canvas');
        const k = 2;
        off.width = Math.ceil(t.w * k);
        off.height = Math.ceil(t.h * k);
        const c = off.getContext('2d');
        c.scale(k, k);
        drawTarget(c, Object.assign({}, t, { rotate: 0 }), 0, 0);
        const img = document.createElement('img');
        img.src = off.toDataURL('image/png');
        img.alt = '';
        img.setAttribute('aria-hidden', 'true');
        img.style.cssText = box;
        img.dataset.target = 'image';
        layer.appendChild(img);
      } else {
        const b = document.createElement('button');
        b.type = 'button';
        b.tabIndex = -1;
        b.textContent = t.text;
        b.style.cssText = box + `font:${fontCss(t)};color:${t.fg};background:${t.bg};` +
          `border-radius:${t.radius}px;border:${t.border ? `2px solid ${t.fg}` : '0'};`;
        layer.appendChild(b);
      }
      if (t.caption) {
        // plain page text under the word: what tells the two copies apart
        const c = document.createElement('span');
        const cb = t.captionBox;
        c.className = 'caption';
        c.textContent = t.caption;
        c.style.cssText = `left:${cb.x}px;top:${cb.y}px;width:${cb.w}px;height:${cb.h}px;` +
          `font:400 ${S.CAPTION.size}px ${S.CAPTION.font}, sans-serif;color:${lay.captionFg};`;
        layer.appendChild(c);
      }
    }
  }

  function showGoal() {
    const w = $('#goal-word');
    w.textContent = cur ? cur.goalLabel + (cur.goalCaption ? ` (the one under ${cur.goalCaption})` : '') : '';
    w.dataset.goal = cur ? cur.goalLabel : '';
    $('#status').textContent = `level ${level} (${L.name}) · seed ${seed} · look ${gen}`;
    const n = k => hits.filter(h => h.kind === k).length;
    $('#tally').textContent = `clicks ${hits.length} · right ${n('ok')} · wrong ${n('wrong') + n('decoy') + n('twin')} · ` +
      `just missed a change ${n('stale')} · empty ${n('empty')} · blocked ${n('blocked')}`;
  }

  function animate() {
    if (!transition) return;
    animating = true;
    scene.style.setProperty('--shift-ms', transition + 'ms');
    scene.classList.remove('changing');
    void scene.offsetWidth; // restart the animation
    scene.classList.add('changing');
    setTimeout(() => { animating = false; scene.classList.remove('changing'); }, transition + 20);
  }

  function showOverlay(lay) {
    blocker.classList.remove('open');
    overlayBox = null;
    if (!lay.overlay) return;
    const o = lay.overlay;
    // it pops up a moment into the change, mid-animation
    setTimeout(() => {
      if (cur !== lay) return;
      overlayBox = o;
      overlayUntil = performance.now() + o.ms;
      blocker.style.cssText = `left:${o.x}px;top:${o.y}px;width:${o.w}px;height:${o.h}px;`;
      blocker.classList.add('open');
      setTimeout(() => {
        if (overlayBox === o) { blocker.classList.remove('open'); overlayBox = null; }
      }, o.ms);
    }, Math.min(120, transition));
  }

  function show(lay) {
    prev = cur;
    cur = lay;
    gen = lay.gen;
    changedAt = performance.now();
    render(lay);
    animate();
    showOverlay(lay);
    showGoal();
  }

  function next() {
    show(layoutOf(gen + 1, cur ? cur.goalLabel : null));
  }

  function startTimer() {
    clearInterval(timer);
    if (every > 0 && !paused) timer = setInterval(() => { if (!loading) next(); }, every);
  }

  stage.addEventListener('click', e => {
    if (loading || !cur) return;
    const rect = stage.getBoundingClientRect();
    const x = e.clientX - rect.left - stage.clientLeft, y = e.clientY - rect.top - stage.clientTop;
    const now = performance.now();
    const o = overlayBox;
    const blocked = !!o && x >= o.x && x <= o.x + o.w && y >= o.y && y <= o.y + o.h;
    const sinceChange = now - changedAt;
    const v = S.judge(cur, prev, x, y, sinceChange, blocked);
    const h = {
      n: hits.length + 1, look: gen, goal: cur.goal, goalLabel: cur.goalLabel,
      x: Math.round(x), y: Math.round(y), hit: v.hit, kind: v.kind,
      hitLabel: v.hit ? (cur.targets.find(t => t.id === v.hit) || {}).label : null,
      sinceChangeMs: Math.round(sinceChange), duringAnimation: animating,
    };
    hits.push(h);
    if (v.kind === 'ok') {
      next();
    } else {
      if (v.hit && L.restyleOnMiss) {
        // the button changes when clicked: same word and place, new look
        S.restyle(cur, v.hit, ++restyles);
        render(cur);
      }
      showGoal();
    }
  });

  $('#pause').addEventListener('click', () => {
    paused = !paused;
    $('#pause').textContent = paused ? 'Resume' : 'Pause';
    startTimer();
  });

  window.__shifter = {
    seed, level, every, transition, twins,
    get look() { return gen; },
    get goal() {
      return cur ? { id: cur.goal, label: cur.goalLabel, text: cur.goalText, caption: cur.goalCaption } : null;
    },
    get layout() { return cur; },
    get loading() { return loading; },
    // nothing moving or covering the stage right now
    get settled() { return !loading && !animating && !(overlayBox && performance.now() < overlayUntil); },
    get sinceChangeMs() { return performance.now() - changedAt; },
    hits,
    next,
    pause() { paused = true; startTimer(); },
    resume() { paused = false; startTimer(); },
  };

  // the first look appears after a loading delay (level 2 and 3), behind a skeleton
  function begin() {
    skeleton.classList.remove('open');
    loading = false;
    show(layoutOf(0, null));
    startTimer();
  }
  if (loadDelay > 0) {
    skeleton.classList.add('open');
    showGoal();
    setTimeout(begin, loadDelay);
  } else {
    begin();
  }
})();
