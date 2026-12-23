// Shape-shifter: buttons whose look keeps changing, to test finding and clicking things by
// reading the screen (OCR). Every word and colour is made up.
//
// The layout is a pure function of (seed, generation, level), so a failing run can be replayed
// exactly with the same ?seed=. The same file runs in Node for the self-test (selftest.js).
'use strict';
(function (root) {

const WORDS = ['Save', 'Print', 'Refresh', 'Archive', 'Send', 'Export', 'Share', 'Undo',
  'Approve', 'Reject', 'Upload', 'Search', 'Merge', 'Assign', 'Close', 'Renew'];
// near misses that a sloppy match would take for the real word
const DECOY = {
  Save: 'Saved', Print: 'Printed', Refresh: 'Refreshed', Archive: 'Archived', Send: 'Sent',
  Export: 'Exported', Share: 'Shared', Undo: 'Undone', Approve: 'Approved', Reject: 'Rejected',
  Upload: 'Uploaded', Search: 'Searched', Merge: 'Merged', Assign: 'Assigned', Close: 'Closed',
  Renew: 'Renewed',
};
const FONTS = ['Arial', 'Verdana', 'Georgia', 'Tahoma', 'Times New Roman', 'Courier New',
  'Trebuchet MS', 'Segoe UI', 'Impact', 'Comic Sans MS'];
const STAGE = { w: 960, h: 540 };
// Twins mode: the goal word is on screen twice, each copy with a caption under it, and only
// the copy under the goal's caption counts. Captions are never action words.
const CAPTIONS = ['Billing', 'Shipping', 'Orders', 'Invoices', 'Reports', 'Accounts', 'Inbox',
  'Drafts', 'Profile', 'Settings'];
const CAPTION = { size: 15, font: 'Arial', gap: 4 };
const OVERLAY_TEXT = 'Syncing';

// what changes, level by level
const LEVELS = {
  1: { name: 'calm', count: 6, renders: ['dom'], size: [18, 26], rotate: 0, minContrast: 7,
       cases: ['title'], italic: 0, decoys: 0, every: 0, overlay: 0, transition: 0,
       loadDelay: 0, themes: ['light'], fonts: FONTS.slice(0, 4), restyleOnMiss: false },
  2: { name: 'shifting', count: 8, renders: ['dom', 'canvas', 'image'], size: [13, 32],
       rotate: 6, minContrast: 4.5, cases: ['title', 'upper', 'lower'], italic: 0.2, decoys: 1,
       every: 0, overlay: 0, transition: 200, loadDelay: 600, themes: ['light', 'dark'],
       fonts: FONTS, restyleOnMiss: true },
  3: { name: 'chaos', count: 10, renders: ['dom', 'canvas', 'image'], size: [11, 38],
       rotate: 12, minContrast: 3, cases: ['title', 'upper', 'lower'], italic: 0.3, decoys: 3,
       every: 1500, overlay: 0.35, transition: 250, loadDelay: 900,
       themes: ['light', 'dark', 'busy'], fonts: FONTS, restyleOnMiss: true },
};

function mulberry32(a) {
  return function () {
    a |= 0; a = (a + 0x6D2B79F5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function mix(seed, gen, salt) {
  let h = (seed >>> 0) ^ Math.imul(gen + 1, 0x9E3779B1) ^ Math.imul(salt + 1, 0x85EBCA6B);
  h = Math.imul(h ^ (h >>> 16), 0x7feb352d);
  h = Math.imul(h ^ (h >>> 15), 0x846ca68b);
  return (h ^ (h >>> 16)) >>> 0;
}

const pick = (r, a) => a[Math.floor(r() * a.length) % a.length];
const between = (r, lo, hi) => lo + Math.floor(r() * (hi - lo + 1));

function shuffle(r, a) {
  const b = a.slice();
  for (let i = b.length - 1; i > 0; i--) {
    const j = Math.floor(r() * (i + 1));
    [b[i], b[j]] = [b[j], b[i]];
  }
  return b;
}

function hex(n) { return n.toString(16).padStart(2, '0'); }

function hsl(h, s, l) {
  s /= 100; l /= 100;
  const k = n => (n + h / 30) % 12;
  const a = s * Math.min(l, 1 - l);
  const f = n => l - a * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
  return '#' + hex(Math.round(f(0) * 255)) + hex(Math.round(f(8) * 255)) + hex(Math.round(f(4) * 255));
}

function luminance(c) {
  const v = [1, 3, 5].map(i => parseInt(c.slice(i, i + 2), 16) / 255)
    .map(x => (x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4)));
  return 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
}

function contrast(a, b) {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}

// a background and a text colour at least `min`:1 apart (WCAG contrast)
function colours(r, min) {
  for (let i = 0; i < 60; i++) {
    const bg = hsl(between(r, 0, 359), between(r, 20, 90), between(r, 15, 92));
    const fg = hsl(between(r, 0, 359), between(r, 0, 90), between(r, 5, 97));
    if (contrast(bg, fg) >= min) return { bg, fg };
  }
  const bg = hsl(between(r, 0, 359), between(r, 20, 90), between(r, 40, 85));
  return { bg, fg: contrast(bg, '#000000') >= contrast(bg, '#ffffff') ? '#000000' : '#ffffff' };
}

function applyCase(word, how) {
  if (how === 'upper') return word.toUpperCase();
  if (how === 'lower') return word.toLowerCase();
  return word;
}

// rough width of a word: generous, so the text always fits its box
function textWidth(text, size, font) {
  const per = font === 'Courier New' ? 0.62 : font === 'Impact' ? 0.55 : 0.66;
  return Math.ceil(text.length * size * per);
}

// the axis-aligned box of a rotated rectangle
function aabb(t) {
  const a = (t.rotate * Math.PI) / 180;
  const c = Math.abs(Math.cos(a)), s = Math.abs(Math.sin(a));
  const w = t.w * c + t.h * s, h = t.w * s + t.h * c;
  const cx = t.x + t.w / 2, cy = t.y + t.h / 2;
  return { x: cx - w / 2, y: cy - h / 2, w, h };
}

// a caption's box, centred under its word
function captionBox(t, text) {
  const w = textWidth(text, CAPTION.size, CAPTION.font);
  const h = Math.round(CAPTION.size * 1.4);
  return { x: Math.round(t.x + t.w / 2 - w / 2), y: t.y + t.h + CAPTION.gap, w, h };
}

// everything a target takes up: its (rotated) box, plus its caption in twins mode
function footprint(t) {
  const a = aabb(t);
  if (!t.caption) return a;
  const c = t.captionBox;
  const x = Math.min(a.x, c.x), y = Math.min(a.y, c.y);
  return { x, y, w: Math.max(a.x + a.w, c.x + c.w) - x, h: Math.max(a.y + a.h, c.y + c.h) - y };
}

const overlaps = (a, b, m) =>
  a.x < b.x + b.w + m && b.x < a.x + a.w + m && a.y < b.y + b.h + m && b.y < a.y + a.h + m;

function style(r, L, theme) {
  const font = pick(r, L.fonts);
  const c = colours(r, L.minContrast);
  return {
    font,
    size: between(r, L.size[0], L.size[1]),
    weight: r() < 0.5 ? 400 : 700,
    italic: r() < L.italic,
    case: pick(r, L.cases),
    bg: theme === 'light' && L.minContrast >= 7 ? '#ffffff' : c.bg,
    fg: theme === 'light' && L.minContrast >= 7 ? '#102a43' : c.fg,
    radius: between(r, 0, 18),
    border: r() < 0.5,
  };
}

// Size a target from its style and give it a free place on the stage. Returns false when no
// place was found.
function place(r, t, placed, L) {
  for (let shrink = 0; shrink < 6; shrink++) {
    const size = Math.max(L.size[0], t.size - shrink * 2);
    const text = applyCase(t.label, t.case);
    const w = textWidth(text, size, t.font) + Math.round(size * 1.4);
    const h = Math.round(size * 1.9);
    for (let i = 0; i < 200; i++) {
      const cand = Object.assign({}, t, {
        size, text, w, h,
        x: between(r, 8, Math.max(8, STAGE.w - w - 8)),
        y: between(r, 8, Math.max(8, STAGE.h - h - 8)),
      });
      if (cand.caption) cand.captionBox = captionBox(cand, cand.caption);
      const box = footprint(cand);
      if (box.x < 4 || box.y < 4 || box.x + box.w > STAGE.w - 4 || box.y + box.h > STAGE.h - 4) continue;
      if (placed.some(p => overlaps(box, footprint(p), 14))) continue;
      Object.assign(t, cand);
      return true;
    }
  }
  return false;
}

// The whole screen for one generation. `opts.twins` puts the goal word on screen twice, each
// copy with its own caption (a different stream of screens from the same seed).
function layout(seed, gen, level, prevGoal, opts) {
  const twins = !!(opts && opts.twins);
  const L = LEVELS[level] || LEVELS[1];
  const r = mulberry32(mix(seed, gen, twins ? 100 + level : level));
  const theme = pick(r, L.themes);
  const bg = { light: '#f4f4f1', dark: '#1d1f24', busy: '#e9e4d8' }[theme];
  const realCount = L.count - L.decoys;
  const words = shuffle(r, WORDS).slice(0, realCount);
  let goal = Math.floor(r() * words.length);
  if (words[goal] === prevGoal) goal = (goal + 1) % words.length;
  const targets = words.map((label, i) => ({ id: 't' + i, label, decoy: false }));
  // the goal's own near miss comes first, so loose matching is caught
  const decoyWords = [words[goal]].concat(shuffle(r, words.filter((_, i) => i !== goal)));
  for (let i = 0; i < L.decoys; i++) {
    targets.push({ id: 'd' + i, label: DECOY[decoyWords[i]], decoy: true });
  }
  if (twins) {
    // the goal and its copy go first, so both always find a place; captions sit level
    const caps = shuffle(r, CAPTIONS);
    const g = targets[goal];
    g.caption = caps[0];
    targets.splice(goal, 1);
    targets.unshift(g, { id: 'w0', label: g.label, decoy: false, twin: true, caption: caps[1] });
  }
  const placed = [];
  for (const t of targets) {
    Object.assign(t, style(r, L, theme));
    t.render = pick(r, L.renders);
    t.rotate = L.rotate && !t.caption ? Math.round((r() * 2 - 1) * L.rotate * 10) / 10 : 0;
    if (!place(r, t, placed, L)) {
      t.rotate = 0;
      if (!place(r, t, placed, L)) continue; // dropped: the stage is full
    }
    placed.push(t);
  }
  // the goal must be on screen; if it was dropped, take the first real word that was placed
  let goalT = placed.find(t => t.id === 't' + goal) || placed.find(t => !t.decoy && !t.twin);
  let overlay = null;
  if (L.overlay && r() < L.overlay) {
    const w = between(r, 180, 320), h = between(r, 90, 160);
    overlay = { x: between(r, 0, STAGE.w - w), y: between(r, 0, STAGE.h - h), w, h,
                ms: between(r, 300, 800), text: OVERLAY_TEXT };
  }
  return {
    seed, gen, level, name: L.name, theme, bg,
    targets: placed,
    goal: goalT.id,
    goalLabel: goalT.label,
    goalText: goalT.text,
    goalCaption: goalT.caption || null,
    twins,
    captionFg: theme === 'dark' ? '#e6e8eb' : '#1f2933',
    overlay,
    transition: L.transition,
    every: L.every,
  };
}

// A new look for one target that keeps its word and place (a button that changes when clicked).
function restyle(lay, id, salt) {
  const L = LEVELS[lay.level] || LEVELS[1];
  const t = lay.targets.find(x => x.id === id);
  if (!t) return lay;
  const r = mulberry32(mix(lay.seed, lay.gen, 1000 + salt));
  const s = style(r, L, lay.theme);
  const text = applyCase(t.label, s.case);
  // keep the size and place, so nothing else has to move
  Object.assign(t, { font: s.font, weight: s.weight, italic: s.italic, case: s.case,
                     bg: s.bg, fg: s.fg, radius: s.radius, border: s.border, text,
                     render: pick(r, L.renders) });
  const fit = textWidth(text, t.size, t.font) + Math.round(t.size * 1.4);
  if (fit > t.w) t.size = Math.max(L.size[0], Math.floor(t.size * t.w / fit));
  return lay;
}

// Which target a point on the stage falls in (rotation included), or null.
function hitTest(lay, x, y) {
  for (let i = lay.targets.length - 1; i >= 0; i--) {
    const t = lay.targets[i];
    const cx = t.x + t.w / 2, cy = t.y + t.h / 2;
    const a = (-t.rotate * Math.PI) / 180;
    const dx = (x - cx) * Math.cos(a) - (y - cy) * Math.sin(a);
    const dy = (x - cx) * Math.sin(a) + (y - cy) * Math.cos(a);
    if (Math.abs(dx) <= t.w / 2 && Math.abs(dy) <= t.h / 2) return t.id;
  }
  return null;
}

// How a click went: ok, wrong (another target), decoy (a near miss), twin (the other copy of
// the goal word, in twins mode), empty, blocked (by the
// overlay), or stale (the goal of the previous look, clicked just after it changed).
function judge(cur, prev, x, y, sinceChange, blocked) {
  if (blocked) return { hit: null, kind: 'blocked' };
  const hit = hitTest(cur, x, y);
  if (hit === cur.goal) return { hit, kind: 'ok' };
  if (prev && sinceChange < 1500 && hitTest(prev, x, y) === prev.goal) return { hit, kind: 'stale' };
  if (hit === null) return { hit, kind: 'empty' };
  const t = cur.targets.find(x2 => x2.id === hit);
  return { hit, kind: t && t.decoy ? 'decoy' : t && t.twin ? 'twin' : 'wrong' };
}

const api = { WORDS, DECOY, FONTS, STAGE, LEVELS, OVERLAY_TEXT, CAPTIONS, CAPTION, layout,
              restyle, hitTest, judge, aabb, footprint, contrast, mulberry32, mix };
if (typeof module !== 'undefined' && module.exports) module.exports = api;
else root.Shifter = api;

})(typeof self !== 'undefined' ? self : this);
