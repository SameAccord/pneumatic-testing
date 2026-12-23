// Level 2: the DOM changes after load. Made-up data from /api/items.
const status = document.getElementById('status');
const table = document.getElementById('orders');
const body = table.querySelector('tbody');
const more = document.getElementById('more');
const count = document.getElementById('count');
let page = 0;

async function load() {
  more.disabled = true;
  // the first page arrives after a delay, so a test has to wait for it
  const res = await fetch(`/api/items?page=${page}&count=10&delay=${page === 0 ? 800 : 300}`);
  const data = await res.json();
  for (const it of data.items) {
    const tr = document.createElement('tr');
    tr.dataset.id = it.id;
    tr.innerHTML = `<td>${it.id}</td><td>${it.customer}</td><td>$${it.total.toFixed(2)}</td><td><button class="view">View</button></td>`;
    body.appendChild(tr);
  }
  page += 1;
  table.hidden = false;
  status.textContent = `${body.rows.length} of ${data.total} orders`;
  count.textContent = `page ${page}`;
  more.disabled = body.rows.length >= data.total;
}

body.addEventListener('click', (e) => {
  const b = e.target.closest('button.view');
  if (!b) return;
  const tr = b.closest('tr');
  document.getElementById('modal-title').textContent = `Order ${tr.dataset.id}`;
  document.getElementById('modal-body').textContent = `${tr.cells[1].textContent}, ${tr.cells[2].textContent}`;
  document.getElementById('note').value = '';
  document.getElementById('modal').classList.add('open');
  document.getElementById('note').focus();
});
document.getElementById('close-modal').addEventListener('click', () => {
  document.getElementById('modal').classList.remove('open');
});
document.getElementById('save-note').addEventListener('click', () => {
  const note = document.getElementById('note').value.trim();
  document.getElementById('modal').classList.remove('open');
  toast(note ? `Note saved: ${note}` : 'Nothing to save');
});
more.addEventListener('click', load);

function toast(text) {
  const t = document.getElementById('toast');
  t.textContent = text;
  t.classList.add('show');
  setTimeout(() => t.classList.remove('show'), 4000);
}

for (const tab of document.querySelectorAll('[role=tab]')) {
  tab.addEventListener('click', () => {
    for (const other of document.querySelectorAll('[role=tab]')) {
      const on = other === tab;
      other.setAttribute('aria-selected', String(on));
      document.getElementById(other.getAttribute('aria-controls')).hidden = !on;
    }
  });
}

class DemoCounter extends HTMLElement {
  connectedCallback() {
    const root = this.attachShadow({ mode: 'open' });
    root.innerHTML = `<style>button{font:inherit;padding:4px 10px}</style>
      <button id="dec" aria-label="Decrease">-</button>
      <span id="value">0</span>
      <button id="inc" aria-label="Increase">+</button>`;
    let n = 0;
    const v = root.getElementById('value');
    root.getElementById('inc').addEventListener('click', () => { v.textContent = String(++n); });
    root.getElementById('dec').addEventListener('click', () => { v.textContent = String(--n); });
  }
}
customElements.define('demo-counter', DemoCounter);

window.addEventListener('message', (e) => {
  if (e.origin === location.origin && e.data && e.data.coupon) {
    document.getElementById('coupon').textContent = e.data.coupon;
  }
});

load();
