// Level 3: a single-page app. One HTML page; the script draws each "page" and changes the
// URL with history.pushState, so links do not load new documents. Made-up data only.
const view = document.getElementById('view');
const base = '/l3-spa';
let orders = null;

const user = () => sessionStorage.getItem('demo-user');

function go(path) {
  history.pushState({}, '', path);
  render();
}

document.addEventListener('click', (e) => {
  const a = e.target.closest('a[data-link]');
  if (!a) return;
  e.preventDefault();
  if (a.id === 'nav-signout') sessionStorage.removeItem('demo-user');
  go(a.getAttribute('href'));
});
window.addEventListener('popstate', render);

async function getOrders() {
  if (!orders) {
    const res = await fetch('/api/items?count=25&page=0&delay=300');
    orders = (await res.json()).items;
  }
  return orders;
}

async function render() {
  const path = location.pathname.replace(/\/+$/, '') || base;
  document.getElementById('nav').hidden = !user();
  document.getElementById('who').textContent = user() ? `Signed in as ${user()}` : '';
  if (path === base) return user() ? go(`${base}/orders`) : signIn();
  if (!user()) return go(base);
  if (path === `${base}/orders`) return list();
  const m = path.match(/^\/l3-spa\/orders\/(ORD-\d+)(\/edit)?$/);
  if (m) return m[2] ? edit(m[1]) : detail(m[1]);
  notFound();
}

function signIn() {
  document.title = 'Level 3: Sign in';
  view.innerHTML = `<div class="card"><h1>Sign in</h1>
    <form id="signin-form">
      <label for="user">User name</label><input id="user" autocomplete="off">
      <label for="pass">Password</label><input id="pass" type="password">
      <p class="error" id="signin-error" role="alert"></p>
      <button id="signin">Sign in</button>
    </form>
    <p class="muted">Demo account: demo / demo-pass</p></div>`;
  document.getElementById('signin-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const u = document.getElementById('user').value.trim();
    const p = document.getElementById('pass').value;
    if (u === 'demo' && p === 'demo-pass') {
      sessionStorage.setItem('demo-user', u);
      go(`${base}/orders`);
    } else {
      document.getElementById('signin-error').textContent = 'Wrong user name or password';
    }
  });
}

async function list() {
  document.title = 'Level 3: Orders';
  view.innerHTML = `<div class="card"><h1>Orders</h1><p id="loading">Loading...</p></div>`;
  const items = await getOrders();
  view.innerHTML = `<div class="card"><h1>Orders</h1>
    <label for="search">Search</label><input id="search" placeholder="Order or customer">
    <table id="orders"><thead><tr><th>Order</th><th>Customer</th><th>Qty</th><th>Total</th></tr></thead><tbody></tbody></table>
    <p><button id="summary">Show summary</button></p><div id="summary-out"></div></div>`;
  const tbody = view.querySelector('tbody');
  const draw = (q) => {
    tbody.innerHTML = '';
    for (const it of items) {
      if (q && !`${it.id} ${it.customer}`.toLowerCase().includes(q)) continue;
      const tr = document.createElement('tr');
      tr.innerHTML = `<td><a data-link href="${base}/orders/${it.id}">${it.id}</a></td><td>${it.customer}</td><td>${it.qty}</td><td>$${it.total.toFixed(2)}</td>`;
      tbody.appendChild(tr);
    }
  };
  draw('');
  document.getElementById('search').addEventListener('input', (e) => draw(e.target.value.trim().toLowerCase()));
  document.getElementById('summary').addEventListener('click', async () => {
    // code split: the module loads only when asked for
    const { summarize } = await import('./report.js');
    document.getElementById('summary-out').textContent = summarize(items);
  });
}

async function detail(id) {
  const it = (await getOrders()).find((o) => o.id === id);
  if (!it) return notFound();
  document.title = `Level 3: ${id}`;
  view.innerHTML = `<div class="card"><h1 id="order-id">${it.id}</h1>
    <dl><dt>Customer</dt><dd id="customer">${it.customer}</dd><dt>Quantity</dt><dd id="qty">${it.qty}</dd>
    <dt>Delivery note</dt><dd id="note">${it.note || 'none'}</dd></dl>
    <p><a class="button" id="edit" data-link href="${base}/orders/${id}/edit">Edit</a>
    <a id="back" data-link href="${base}/orders">Back to orders</a></p></div>`;
}

async function edit(id) {
  const it = (await getOrders()).find((o) => o.id === id);
  if (!it) return notFound();
  document.title = `Level 3: Edit ${id}`;
  view.innerHTML = `<div class="card"><h1>Edit ${it.id}</h1>
    <form id="edit-form" novalidate>
      <label for="qty-input">Quantity (1 to 99)</label><input id="qty-input" type="number" value="${it.qty}">
      <label for="note-input">Delivery note</label><input id="note-input" value="${it.note || ''}" maxlength="80">
      <p class="error" id="edit-error" role="alert"></p>
      <button id="save">Save</button> <a data-link id="cancel" href="${base}/orders/${id}">Cancel</a>
    </form></div>`;
  document.getElementById('edit-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const q = Number(document.getElementById('qty-input').value);
    if (!Number.isInteger(q) || q < 1 || q > 99) {
      document.getElementById('edit-error').textContent = 'Quantity must be a whole number from 1 to 99';
      return;
    }
    it.qty = q;
    it.note = document.getElementById('note-input').value.trim();
    go(`${base}/orders/${id}`);
  });
}

function notFound() {
  document.title = 'Level 3: Not found';
  view.innerHTML = `<div class="card"><h1 id="not-found">Page not found</h1>
    <p><a data-link href="${base}/orders">Back to orders</a></p></div>`;
}

render();
