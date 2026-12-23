// Order desk 1.1. Made-up data only.
document.getElementById('updated').textContent = new Date().toLocaleTimeString('en-US');
const find = document.getElementById('find');
function filter() {
  const q = find.value.trim().toLowerCase();
  let n = 0;
  for (const tr of document.querySelectorAll('#orders tbody tr')) {
    const hit = !q || tr.textContent.toLowerCase().includes(q);
    tr.hidden = !hit;
    if (hit) n++;
  }
  document.getElementById('shown').textContent = n === 1 ? '1 order' : `${n} orders`;
}
if (find) {
  document.getElementById('find-btn').onclick = filter;
  find.addEventListener('keydown', e => { if (e.key === 'Enter') filter(); });
}
