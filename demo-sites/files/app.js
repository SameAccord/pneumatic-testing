// Downloads and uploads. Made-up data only.
const $ = s => document.querySelector(s);
const kb = n => n >= 1048576 ? (n / 1048576).toFixed(1) + ' MB' : (n / 1024).toFixed(1) + ' KB';
let manifest = null;

fetch('/api/files').then(r => r.json()).then(m => {
  manifest = m;
  const body = $('#downloads tbody');
  for (const f of m.files) {
    const tr = document.createElement('tr');
    const name = f.url.split('/').pop();
    tr.dataset.file = name;
    tr.innerHTML = '<td></td><td></td><td></td><td><a></a></td>';
    tr.children[0].textContent = f.save_as;
    tr.children[1].textContent = f.type;
    tr.children[2].textContent = kb(f.size);
    const a = tr.querySelector('a');
    a.href = f.url; a.textContent = 'Download'; a.id = 'dl-' + name.replace(/\W/g, '-');
    body.appendChild(tr);
  }
  const summary = { files: m.files.length, rows: m.rows.length };
  $('#data-url').href = 'data:application/json,' + encodeURIComponent(JSON.stringify(summary));
});

function save(name, type, text) {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement('a');
  a.href = url; a.download = name;
  document.body.appendChild(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
$('#blob-csv').onclick = () => {
  const rows = manifest.rows;
  const cols = Object.keys(rows[0]);
  const esc = v => /[",\n]/.test(v) ? '"' + String(v).replace(/"/g, '""') + '"' : v;
  save('grid-export.csv', 'text/csv', [cols.join(','), ...rows.map(r => cols.map(c => esc(r[c])).join(','))].join('\r\n') + '\r\n');
};
$('#delayed').onclick = () => {
  $('#delayed').disabled = true;
  $('#delayed-status').textContent = 'Preparing…';
  setTimeout(() => {
    $('#delayed-status').textContent = 'Ready';
    $('#delayed').disabled = false;
    location.href = '/download/orders.csv';
  }, 3000);
};

// uploads: picker, multiple, and drag-and-drop
let dropped = [];
const drop = $('#drop');
drop.addEventListener('dragover', e => { e.preventDefault(); drop.classList.add('over'); });
drop.addEventListener('dragleave', () => drop.classList.remove('over'));
drop.addEventListener('drop', e => {
  e.preventDefault(); drop.classList.remove('over');
  dropped = [...e.dataTransfer.files];
  drop.textContent = dropped.map(f => f.name).join(', ') || 'Drop files here';
});
$('#upload-form').onsubmit = async e => {
  e.preventDefault();
  const fd = new FormData($('#upload-form'));
  for (const f of dropped) fd.append('dropped', f);
  const res = await fetch('/api/upload', { method: 'POST', body: fd });
  const out = await res.json();
  $('#upload-error').hidden = res.ok;
  if (!res.ok) { $('#upload-error').textContent = out.error || 'Upload failed'; return; }
  const body = $('#uploaded tbody');
  body.replaceChildren(...out.files.filter(f => f.name).map(f => {
    const tr = document.createElement('tr');
    for (const v of [f.field, f.name, f.type, f.size, f.sha1]) { const td = document.createElement('td'); td.textContent = v; tr.appendChild(td); }
    return tr;
  }));
  $('#uploaded').hidden = false;
};
