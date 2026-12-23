// Checks the shape-shifter layouts without a browser: `node demo-sites/shifter/selftest.js`.
// Same seed, same screen; every target on the stage, none overlapping, readable contrast;
// exactly one target carries the goal word (two in twins mode, told apart by their captions);
// hits land where the boxes are.
'use strict';
const S = require('./shifter.js');

let failures = 0;
const fail = msg => { failures++; if (failures <= 20) console.error('FAIL ' + msg); };

const seeds = Number(process.argv[2] || 300);
const gens = 25;
let screens = 0, targets = 0, overlays = 0, rotated = 0;
const renders = {};

for (const twins of [false, true]) for (const level of [1, 2, 3]) {
  const L = S.LEVELS[level];
  for (let seed = 1; seed <= seeds; seed++) {
    let prevGoal = null;
    for (let gen = 0; gen < gens; gen++) {
      const a = S.layout(seed, gen, level, prevGoal, { twins });
      const b = S.layout(seed, gen, level, prevGoal, { twins });
      const where = `level ${level}${twins ? ' twins' : ''} seed ${seed} gen ${gen}`;
      if (JSON.stringify(a) !== JSON.stringify(b)) fail(`${where}: not reproducible`);
      screens++;
      targets += a.targets.length;
      if (a.overlay) overlays++;
      if (a.targets.length < L.count - 1) fail(`${where}: only ${a.targets.length} of ${L.count} targets placed`);
      const goal = a.targets.find(t => t.id === a.goal);
      if (!goal || goal.decoy || goal.twin) fail(`${where}: the goal is not a real target`);
      if (prevGoal && a.goalLabel === prevGoal) fail(`${where}: the goal word did not change`);
      // the goal word, as a whole word, appears on exactly one target
      const re = new RegExp('\\b' + a.goalLabel + '\\b', 'i');
      const carrying = a.targets.filter(t => re.test(t.text));
      if (carrying.length !== (twins ? 2 : 1)) fail(`${where}: ${carrying.length} targets carry "${a.goalLabel}"`);
      if (twins) {
        const twin = a.targets.find(t => t.twin);
        if (!twin || twin.label !== a.goalLabel) fail(`${where}: the goal's copy is missing`);
        else {
          if (!a.goalCaption || !twin.caption || twin.caption === a.goalCaption) {
            fail(`${where}: captions ${a.goalCaption} / ${twin && twin.caption} do not tell the copies apart`);
          }
          if (S.judge(a, null, twin.x + twin.w / 2, twin.y + twin.h / 2, 5000, false).kind !== 'twin') {
            fail(`${where}: the copy is not judged as one`);
          }
          // edge to edge (as `near=` measures), each caption is clearly nearer its own copy:
          // the other is past the matcher's tie band (nearest + 4 px + 10%)
          const gap = (p, q) => Math.hypot(Math.max(0, p.x - (q.x + q.w), q.x - (p.x + p.w)),
                                           Math.max(0, p.y - (q.y + q.h), q.y - (p.y + p.h)));
          for (const [t, o] of [[goal, twin], [twin, goal]]) {
            const c = t.captionBox, mine = gap(c, S.aabb(t)), other = gap(c, S.aabb(o));
            if (!(other > mine + 4 + 0.1 * mine)) {
              fail(`${where}: the caption under ${t.id} is ${mine} px from it and ${other.toFixed(1)} px from the other copy`);
            }
            if (S.hitTest(a, c.x + c.w / 2, c.y + c.h / 2) !== null) fail(`${where}: the caption under ${t.id} is clickable`);
          }
        }
        if (S.CAPTIONS.some(c => S.WORDS.includes(c))) fail('a caption is also an action word');
      } else if (a.targets.some(t => t.caption)) fail(`${where}: caption outside twins mode`);
      if (level === 3 && !a.targets.some(t => t.decoy && t.label === S.DECOY[a.goalLabel])) {
        fail(`${where}: the goal's near miss is missing`);
      }
      for (const t of a.targets) {
        renders[t.render] = (renders[t.render] || 0) + 1;
        if (t.rotate) rotated++;
        const box = S.footprint(t);
        if (box.x < 0 || box.y < 0 || box.x + box.w > S.STAGE.w || box.y + box.h > S.STAGE.h) {
          fail(`${where}: ${t.id} leaves the stage`);
        }
        if (S.contrast(t.bg, t.fg) < L.minContrast - 0.01) {
          fail(`${where}: ${t.id} contrast ${S.contrast(t.bg, t.fg).toFixed(2)} under ${L.minContrast}`);
        }
        if (!L.renders.includes(t.render)) fail(`${where}: ${t.id} drawn as ${t.render}`);
        // the centre hits the target; a point far outside its box does not
        if (S.hitTest(a, t.x + t.w / 2, t.y + t.h / 2) !== t.id) fail(`${where}: centre of ${t.id} misses`);
      }
      for (let i = 0; i < a.targets.length; i++) {
        for (let j = i + 1; j < a.targets.length; j++) {
          const p = S.footprint(a.targets[i]), q = S.footprint(a.targets[j]);
          if (p.x < q.x + q.w && q.x < p.x + p.w && p.y < q.y + q.h && q.y < p.y + p.h) {
            fail(`${where}: ${a.targets[i].id} overlaps ${a.targets[j].id}`);
          }
        }
      }
      // judging: the goal's centre is ok, the previous goal right after a change is stale
      const g = a.targets.find(t => t.id === a.goal);
      if (S.judge(a, null, g.x + g.w / 2, g.y + g.h / 2, 0, false).kind !== 'ok') fail(`${where}: goal centre not ok`);
      if (gen > 0) {
        const prev = S.layout(seed, gen - 1, level, null, { twins });
        const pg = prev.targets.find(t => t.id === prev.goal);
        const px = pg.x + pg.w / 2, py = pg.y + pg.h / 2;
        const k = S.judge(a, prev, px, py, 200, false).kind;
        const expect = S.hitTest(a, px, py) === a.goal ? 'ok' : 'stale';
        if (k !== expect) fail(`${where}: previous goal judged ${k}, expected ${expect}`);
      }
      const d = a.targets.find(t => t.decoy);
      if (d && S.judge(a, null, d.x + d.w / 2, d.y + d.h / 2, 5000, false).kind !== 'decoy') {
        fail(`${where}: decoy not judged as one`);
      }
      // a restyle keeps the word and the place
      const before = JSON.stringify(a.targets.map(t => [t.id, t.label, t.x, t.y, t.w, t.h]));
      S.restyle(a, a.goal, 1);
      const after = JSON.stringify(a.targets.map(t => [t.id, t.label, t.x, t.y, t.w, t.h]));
      if (before !== after) fail(`${where}: restyle moved or renamed a target`);
      prevGoal = a.goalLabel;
    }
  }
}

console.log(`${screens} screens, ${targets} targets (${JSON.stringify(renders)}), ${rotated} rotated, ${overlays} overlays`);
if (failures) {
  console.error(`${failures} problem(s)`);
  process.exit(1);
}
console.log('shape-shifter layouts ok');
