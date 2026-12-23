// Level 6: a big page for memory measurements. Everything is generated in the page from a
// fixed seed, so every run builds the same rows. Made-up data only.
const params = new URLSearchParams(location.search);
const rows = Math.min(Math.max(parseInt(params.get('rows') || '5000', 10) || 5000, 1), 50000);
let seed = 42;
const rand = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const words = ['bracket', 'hinge', 'gasket', 'valve', 'spring', 'washer', 'sensor', 'bearing', 'clamp', 'fitting'];
const sites = ['North yard', 'South yard', 'East dock', 'West shop', 'Annex'];
const data = Array.from({ length: rows }, (_, i) => ({
  id: `P-${String(100000 + i)}`,
  name: `${words[Math.floor(rand() * words.length)]} ${Math.floor(rand() * 900 + 100)}`,
  site: sites[Math.floor(rand() * sites.length)],
  bin: `B${Math.floor(rand() * 400)}`,
  qty: Math.floor(rand() * 1000),
  cost: Math.round(rand() * 50000) / 100,
  updated: new Date(Date.UTC(2026, 0, 1) + Math.floor(rand() * 300) * 86400000).toISOString().slice(0, 10),
  hue: Math.floor(rand() * 360),
}));

const tbody = document.querySelector('#grid tbody');
const status = document.getElementById('status');
const icon = (h) => `<svg width="18" height="18" viewBox="0 0 18 18" aria-hidden="true"><circle cx="9" cy="9" r="7" fill="hsl(${h},55%,50%)"/><rect x="5" y="8" width="8" height="2" fill="#fff"/></svg>`;

function render(list) {
  const html = new Array(list.length);
  for (let i = 0; i < list.length; i++) {
    const r = list[i];
    html[i] = `<tr><td>${r.id}</td><td>${r.name}</td><td>${r.site}</td><td>${r.bin}</td><td>${r.qty}</td><td>$${r.cost.toFixed(2)}</td><td>${r.updated}</td><td>${icon(r.hue)}</td></tr>`;
  }
  tbody.innerHTML = html.join('');
  status.textContent = `${list.length} of ${data.length} rows`;
  window.demoRows = list.length;
}

let view = data;
let sortKey = null, asc = true;
document.querySelector('#grid thead').addEventListener('click', (e) => {
  const key = e.target.dataset && e.target.dataset.key;
  if (!key) return;
  asc = sortKey === key ? !asc : true;
  sortKey = key;
  view = [...view].sort((a, b) => (a[key] < b[key] ? -1 : a[key] > b[key] ? 1 : 0) * (asc ? 1 : -1));
  render(view);
});
let timer;
document.getElementById('filter').addEventListener('input', (e) => {
  clearTimeout(timer);
  timer = setTimeout(() => {
    const q = e.target.value.trim().toLowerCase();
    view = q ? data.filter((r) => r.id.toLowerCase().includes(q) || r.site.toLowerCase().includes(q)) : data;
    render(view);
  }, 150);
});

// let the heading paint first, then build the grid
setTimeout(() => render(view), 50);
