// Charts from /api/sales. Made-up data only.
const COLORS = ['#2f80ed', '#f2994a'];
const W = 640, H = 240, PAD = { l: 40, r: 10, t: 10, b: 30 };
const NS = 'http://www.w3.org/2000/svg';
const el = (name, attrs) => { const e = document.createElementNS(NS, name); for (const k in attrs) e.setAttribute(k, attrs[k]); return e; };

function scale(max) {
  const x = i => PAD.l + i * (W - PAD.l - PAD.r) / 11;
  const y = v => H - PAD.b - v / max * (H - PAD.t - PAD.b);
  return { x, y };
}

function drawLine(data, max) {
  const svg = document.getElementById('line');
  const { x, y } = scale(max);
  for (let v = 0; v <= max; v += 25) {
    svg.appendChild(el('line', { x1: PAD.l, x2: W - PAD.r, y1: y(v), y2: y(v), stroke: '#d9e2ec' }));
    const t = el('text', { x: PAD.l - 6, y: y(v) + 4, 'text-anchor': 'end' }); t.textContent = v; svg.appendChild(t);
  }
  data.months.forEach((m, i) => {
    const t = el('text', { x: x(i), y: H - 10, 'text-anchor': 'middle' }); t.textContent = m; svg.appendChild(t);
  });
  data.series.forEach((s, si) => {
    const g = el('g', { 'data-series': s.name });
    g.appendChild(el('polyline', {
      fill: 'none', stroke: COLORS[si], 'stroke-width': 2,
      points: s.values.map((v, i) => `${x(i)},${y(v)}`).join(' '),
    }));
    s.values.forEach((v, i) => {
      const c = el('circle', {
        cx: x(i), cy: y(v), r: 4, fill: COLORS[si], tabindex: 0,
        'data-series': s.name, 'data-month': data.months[i], 'data-value': v,
        'aria-label': `${s.name} ${data.months[i]}: ${v}`,
      });
      c.addEventListener('mouseenter', e => tip(e, `${s.name} ${data.months[i]}: ${v}`));
      c.addEventListener('focus', e => tip(e, `${s.name} ${data.months[i]}: ${v}`));
      c.addEventListener('mouseleave', () => document.getElementById('tip').hidden = true);
      g.appendChild(c);
    });
    svg.appendChild(g);
  });
}

function tip(e, text) {
  const t = document.getElementById('tip');
  const r = e.target.getBoundingClientRect();
  t.textContent = text; t.hidden = false;
  t.style.left = r.right + 6 + 'px'; t.style.top = r.top - 6 + 'px';
}

function drawBars(data, max) {
  const canvas = document.getElementById('bars');
  const ctx = canvas.getContext('2d');
  const { y } = scale(max);
  const slot = (W - PAD.l - PAD.r) / 12, bw = slot / 3;
  const bars = [];
  ctx.fillStyle = '#486581'; ctx.font = '11px sans-serif'; ctx.textAlign = 'center';
  data.months.forEach((m, i) => ctx.fillText(m, PAD.l + slot * i + slot / 2, H - 10));
  data.series.forEach((s, si) => {
    ctx.fillStyle = COLORS[si];
    s.values.forEach((v, i) => {
      const bx = PAD.l + slot * i + slot / 6 + si * bw, by = y(v), bh = H - PAD.b - by;
      ctx.fillRect(bx, by, bw, bh);
      bars.push({ series: s.name, month: data.months[i], value: v, x: bx, y: by, w: bw, h: bh, color: COLORS[si] });
    });
  });
  return bars;
}

fetch('/api/sales').then(r => r.json()).then(data => {
  const max = 100;
  drawLine(data, max);
  const bars = drawBars(data, max);
  const body = document.querySelector('#sales-table tbody');
  let year = 0, best = -1, bestMonth = '';
  data.months.forEach((m, i) => {
    const vals = data.series.map(s => s.values[i]);
    const total = vals.reduce((a, b) => a + b, 0);
    year += total;
    if (total > best) { best = total; bestMonth = m; }
    const tr = document.createElement('tr');
    for (const v of [m, ...vals, total]) { const td = document.createElement('td'); td.textContent = v; tr.appendChild(td); }
    body.appendChild(tr);
  });
  document.getElementById('busiest').textContent = `${bestMonth} (${best})`;
  document.getElementById('year-total').textContent = year.toLocaleString('en-US');
  // what the canvas drew, so a test can check the picture against /api/sales
  window.__chart = { source: '/api/sales', bars, width: W, height: H };
  document.body.dataset.chartsReady = 'true';
});
