// Order desk 1.0. Made-up data only.
document.getElementById('updated').textContent = new Date().toLocaleTimeString('en-US');
function filter(input, shown) {
  const q = input.value.trim().toLowerCase();
  let n = 0;
  for (const tr of document.querySelectorAll('#orders tbody tr')) {
    const hit = !q || tr.textContent.toLowerCase().includes(q);
    tr.hidden = !hit;
    if (hit) n++;
  }
  shown.textContent = n === 1 ? '1 order' : `${n} orders`;
}
const search = document.getElementById('search');
if (search) {
  document.getElementById('search-btn').onclick = () => filter(search, document.getElementById('shown'));
  search.addEventListener('keydown', e => { if (e.key === 'Enter') filter(search, document.getElementById('shown')); });
}
const exp = document.getElementById('export');
if (exp) exp.onclick = () => {
  const rows = [...document.querySelectorAll('#orders tr')].map(tr => [...tr.children].slice(0, 5).map(c => c.textContent).join(','));
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([rows.join('\r\n') + '\r\n'], { type: 'text/csv' }));
  a.download = 'orders.csv';
  document.body.appendChild(a); a.click(); a.remove();
};
