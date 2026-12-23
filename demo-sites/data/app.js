// Server-paged grid over /api/records. Made-up data only.
const $ = s => document.querySelector(s);
const state = { page: 0, size: 25, sort: '', dir: 'asc', q: '', region: '', status: '' };
let matched = 0, timer = null, seq = 0;

function url() {
  const p = new URLSearchParams({ page: state.page, size: state.size });
  if (state.sort) { p.set('sort', state.sort); p.set('dir', state.dir); }
  for (const k of ['q', 'region', 'status']) if (state[k]) p.set(k, state[k]);
  return '/api/records?' + p;
}

async function load() {
  const mine = ++seq;
  $('#loading').hidden = false;
  $('#grid').setAttribute('aria-busy', 'true');
  const data = await (await fetch(url())).json();
  if (mine !== seq) return; // a newer request won
  matched = data.matched;
  const body = $('#grid tbody');
  body.replaceChildren(...data.rows.map(r => {
    const tr = document.createElement('tr');
    tr.dataset.id = r.id;
    for (const [k, cls] of [['id'], ['name'], ['region'], ['date'], ['status'], ['amount', 'num']]) {
      const td = document.createElement('td');
      td.textContent = r[k];
      if (cls) td.className = cls;
      tr.appendChild(td);
    }
    return tr;
  }));
  const pages = Math.max(1, Math.ceil(matched / state.size));
  const from = matched ? state.page * state.size + 1 : 0;
  const to = Math.min(matched, (state.page + 1) * state.size);
  $('#summary').textContent = matched
    ? `Showing ${from.toLocaleString('en-US')}–${to.toLocaleString('en-US')} of ${matched.toLocaleString('en-US')} orders`
    : 'No orders match';
  $('#page-total').textContent = data.page_amount;
  $('#pages').textContent = pages;
  $('#page').value = state.page + 1;
  $('#first').disabled = $('#prev').disabled = state.page === 0;
  $('#next').disabled = $('#last').disabled = state.page >= pages - 1;
  for (const th of document.querySelectorAll('th[data-key]')) {
    th.setAttribute('aria-sort', th.dataset.key === state.sort ? (state.dir === 'asc' ? 'ascending' : 'descending') : 'none');
  }
  $('#loading').hidden = true;
  $('#grid').removeAttribute('aria-busy');
  history.replaceState(null, '', '?' + new URLSearchParams(Object.entries(state).filter(([, v]) => v !== '' && v !== 0)));
}

function go(page) {
  const pages = Math.max(1, Math.ceil(matched / state.size));
  state.page = Math.min(Math.max(0, page), pages - 1);
  load();
}
for (const th of document.querySelectorAll('th[data-key]')) {
  th.querySelector('button').onclick = () => {
    const k = th.dataset.key;
    state.dir = state.sort === k && state.dir === 'asc' ? 'desc' : 'asc';
    state.sort = k;
    state.page = 0;
    load();
  };
}
$('#search').oninput = () => {
  clearTimeout(timer);
  timer = setTimeout(() => { state.q = $('#search').value.trim(); state.page = 0; load(); }, 300);
};
for (const k of ['region', 'status']) $('#' + k).onchange = () => { state[k] = $('#' + k).value; state.page = 0; load(); };
$('#size').onchange = () => { state.size = Number($('#size').value); state.page = 0; load(); };
$('#first').onclick = () => go(0);
$('#prev').onclick = () => go(state.page - 1);
$('#next').onclick = () => go(state.page + 1);
$('#last').onclick = () => go(Infinity);
$('#page').onchange = () => go(Number($('#page').value) - 1);

// start from the address, so a test can open a deep link
const start = new URLSearchParams(location.search);
for (const k of Object.keys(state)) if (start.has(k)) state[k] = ['page', 'size'].includes(k) ? Number(start.get(k)) : start.get(k);
$('#search').value = state.q; $('#region').value = state.region; $('#status').value = state.status; $('#size').value = String(state.size);
load();
