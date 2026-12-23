// Pop-ups and modals. Made-up data only.
const $ = s => document.querySelector(s);
const open = id => $(id).classList.add('open');
const close = id => $(id).classList.remove('open');
let toastCount = 0;
function toast(text) {
  const t = document.createElement('div');
  t.textContent = text;
  $('#toasts').appendChild(t);
  $('#toast-count').textContent = String(++toastCount);
  setTimeout(() => t.remove(), 4000);
}

// cookie banner: blocks everything until a choice, then a late newsletter pop-up
const lateMs = Number(new URLSearchParams(location.search).get('late') || 1500);
function choose(choice) {
  $('#cookie').hidden = true;
  $('#result').textContent = 'cookies: ' + choice;
  setTimeout(() => open('#late'), lateMs);
}
$('#cookie-accept').onclick = () => choose('accepted');
$('#cookie-reject').onclick = () => choose('rejected');
$('#late-close').onclick = () => close('#late');

// stacked modals
$('#open-first').onclick = () => { open('#first'); $('#note').focus(); };
$('#first-close').onclick = () => close('#first');
$('#first-save').onclick = () => {
  $('#saved').textContent = $('#note').value || 'none';
  close('#first');
  toast('Order saved');
};
$('#first-discount').onclick = () => { open('#second'); $('#code').focus(); };
$('#second-cancel').onclick = () => close('#second');
$('#second-apply').onclick = () => {
  const ok = $('#code').value.trim().toUpperCase() === 'SPRING10';
  $('#code-error').hidden = ok;
  if (ok) {
    close('#second');
    $('#note').value = ($('#note').value + ' (10% off)').trim();
    toast('Discount applied');
  }
};
document.addEventListener('keydown', e => {
  if (e.key !== 'Escape') return;
  // Escape closes the top-most layer only
  for (const id of ['#late', '#second', '#first']) {
    if ($(id).classList.contains('open')) { close(id); return; }
  }
  if ($('#drawer').classList.contains('open')) closeDrawer();
});

// native dialog with a nested dialog
$('#open-dialog').onclick = () => $('#details').showModal();
$('#details-close').onclick = () => $('#details').close();
$('#details-more').onclick = () => $('#shipping').showModal();
$('#shipping-close').onclick = () => $('#shipping').close();

// drawer, menu
function closeDrawer() { $('#drawer').classList.remove('open'); $('#drawer').setAttribute('aria-hidden', 'true'); }
$('#open-drawer').onclick = () => { $('#drawer').classList.add('open'); $('#drawer').setAttribute('aria-hidden', 'false'); };
$('#drawer-close').onclick = () => { closeDrawer(); toast($('#only-open').checked ? 'Showing open orders' : 'Showing all orders'); };
$('#menu-button').onclick = () => {
  const m = $('#menu'); m.hidden = !m.hidden;
  $('#menu-button').setAttribute('aria-expanded', String(!m.hidden));
};
for (const b of document.querySelectorAll('#menu button')) {
  b.onclick = () => { $('#menu').hidden = true; $('#menu-button').setAttribute('aria-expanded', 'false'); toast(b.textContent + ' done'); };
}

// browser dialogs
$('#alert').onclick = () => { alert('Saved for later'); $('#result').textContent = 'alert closed'; };
$('#confirm').onclick = () => { $('#result').textContent = confirm('Delete this draft?') ? 'draft deleted' : 'kept the draft'; };
$('#prompt').onclick = () => {
  const name = prompt('New name for the order', $('#order-name').textContent);
  if (name !== null && name.trim()) $('#order-name').textContent = name.trim();
  $('#result').textContent = name === null ? 'rename cancelled' : 'renamed';
};
