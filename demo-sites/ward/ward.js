// Ward desk: a made-up ward app for the plain-English test scripts. Every patient, record
// number and order is invented. State lives in sessionStorage, so a reload keeps the sign-in
// and the orders added in this tab.
(function () {
  const PATIENTS = [
    { name: 'Smith, John', record: 'TEST-1001', unit: 'Oncology', room: '4B-12', allergies: 'None known' },
    { name: 'Garcia, Maria', record: 'TEST-1002', unit: 'Oncology', room: '4B-14', allergies: 'Penicillin' },
    { name: 'Nguyen, Linh', record: 'TEST-1003', unit: 'Cardiology', room: '3A-02', allergies: 'None known' },
    { name: 'Okafor, Ada', record: 'TEST-1004', unit: 'Oncology', room: '4B-20', allergies: 'Latex' },
    { name: 'Berg, Lars', record: 'TEST-1005', unit: 'Orthopedics', room: '2C-07', allergies: 'None known' },
  ];
  const START_ORDERS = {
    'TEST-1002': [{ med: 'Ondansetron', dose: '4 mg', route: 'IV', status: 'Verified' }],
  };

  const $ = (id) => document.getElementById(id);
  const load = (k, d) => { try { return JSON.parse(sessionStorage.getItem(k)) ?? d; } catch { return d; } };
  const save = (k, v) => sessionStorage.setItem(k, JSON.stringify(v));

  let user = load('ward.user', null);
  let orders = load('ward.orders', START_ORDERS);
  let current = load('ward.patient', null);

  function show(view) {
    for (const id of ['sign-in', 'patients', 'chart']) $(id).hidden = id !== view;
    $('sign-out').hidden = !user;
    $('who').textContent = user ? `Signed in as ${user.name} (${user.roleLabel})` : '';
  }

  function listPatients(filter) {
    const q = (filter || '').trim().toLowerCase();
    const body = $('patient-list').querySelector('tbody');
    body.innerHTML = '';
    const hits = PATIENTS.filter(p => !q || p.name.toLowerCase().includes(q) || p.record.toLowerCase().includes(q));
    for (const p of hits) {
      const tr = document.createElement('tr');
      tr.innerHTML = `<td><a href="#" data-record="${p.record}"></a></td><td>${p.record}</td><td>${p.unit}</td><td>${p.room}</td>`;
      tr.querySelector('a').textContent = p.name;
      tr.querySelector('a').addEventListener('contextmenu', (e) => {
        e.preventDefault();
        const m = $('patient-menu');
        m.dataset.record = p.record;
        m.style.left = e.pageX + 'px';
        m.style.top = e.pageY + 'px';
        m.hidden = false;
        $('pin-patient').focus();
      });
      body.appendChild(tr);
    }
    $('patient-count').textContent = hits.length === 1 ? '1 patient' : `${hits.length} patients`;
  }

  function openChart(record) {
    const p = PATIENTS.find(x => x.record === record);
    if (!p) return;
    current = record;
    save('ward.patient', current);
    $('chart-title').textContent = `Chart: ${p.name}`;
    $('record').textContent = p.record;
    $('unit').textContent = p.unit;
    $('room').textContent = p.room;
    $('allergies').textContent = p.allergies;
    selectTab('summary');
    renderOrders();
    show('chart');
  }

  function selectTab(name) {
    for (const t of ['summary', 'meds', 'notes']) {
      $('tab-' + t).setAttribute('aria-selected', String(t === name));
      $('panel-' + t).hidden = t !== name;
    }
    $('med-message').textContent = '';
    $('med-error').textContent = '';
    $('med-details').textContent = '';
  }

  function renderOrders() {
    const list = orders[current] || [];
    const body = $('med-orders').querySelector('tbody');
    body.innerHTML = '';
    list.forEach((o, i) => {
      const tr = document.createElement('tr');
      const cls = o.status === 'Pending' ? 'status-pending' : 'status-verified';
      tr.innerHTML = `<td></td><td></td><td></td><td class="${cls}"></td><td></td>`;
      tr.children[0].textContent = o.med;
      tr.children[1].textContent = o.dose;
      tr.children[2].textContent = o.route;
      tr.children[3].textContent = o.status;
      tr.addEventListener('dblclick', () => {
        $('med-details').textContent = `Details: ${o.med} ${o.dose} ${o.route}, ${o.status}`;
      });
      if (o.status === 'Pending' && user && user.role === 'pharmacist') {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = 'Verify';
        b.setAttribute('aria-label', `Verify ${o.med}`);
        b.addEventListener('click', () => {
          o.status = 'Verified';
          save('ward.orders', orders);
          renderOrders();
          $('med-message').textContent = `Order verified: ${o.med} ${o.dose}`;
        });
        tr.children[4].appendChild(b);
      }
      body.appendChild(tr);
    });
    $('no-orders').hidden = list.length > 0;
    $('med-orders').hidden = list.length === 0;
  }

  $('user').addEventListener('input', () => { $('sign-in-btn').disabled = !$('user').value.trim(); });
  $('pin-patient').addEventListener('click', () => {
    const m = $('patient-menu');
    const p = PATIENTS.find(x => x.record === m.dataset.record);
    m.hidden = true;
    if (p) $('pinned').textContent = `Pinned ${p.name}`;
  });
  document.addEventListener('keydown', (e) => { if (e.key === 'Escape') $('patient-menu').hidden = true; });
  document.addEventListener('click', (e) => { if (!e.target.closest('[role=menu]')) $('patient-menu').hidden = true; });
  $('help').addEventListener('mouseenter', () => { $('help-tip').hidden = false; });
  $('help').addEventListener('mouseleave', () => { $('help-tip').hidden = true; });
  $('note-file').addEventListener('change', () => {
    const f = $('note-file').files[0];
    $('attached').textContent = f ? `Attached: ${f.name}` : '';
  });
  $('sign-in-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const name = $('user').value.trim();
    if (!name) { $('sign-in-error').textContent = 'Enter your user name'; return; }
    const sel = $('role');
    user = { name, role: sel.value, roleLabel: sel.options[sel.selectedIndex].text };
    save('ward.user', user);
    $('sign-in-error').textContent = '';
    listPatients('');
    show('patients');
  });
  $('sign-out').addEventListener('click', () => {
    user = null; current = null;
    sessionStorage.removeItem('ward.user');
    sessionStorage.removeItem('ward.patient');
    show('sign-in');
  });
  $('find-btn').addEventListener('click', () => listPatients($('find').value));
  $('find').addEventListener('keydown', (e) => { if (e.key === 'Enter') listPatients($('find').value); });
  $('patient-list').addEventListener('click', (e) => {
    const a = e.target.closest('a[data-record]');
    if (!a) return;
    e.preventDefault();
    // a short delay, like a chart loading from the server
    $('loading').hidden = false;
    setTimeout(() => { $('loading').hidden = true; openChart(a.dataset.record); }, 600);
  });
  $('back').addEventListener('click', (e) => {
    e.preventDefault();
    current = null;
    sessionStorage.removeItem('ward.patient');
    listPatients('');
    show('patients');
  });
  for (const t of ['summary', 'meds', 'notes']) $('tab-' + t).addEventListener('click', () => selectTab(t));

  $('add-med').addEventListener('submit', (e) => {
    e.preventDefault();
    const med = $('med').value.trim();
    const dose = $('dose').value.trim();
    $('med-message').textContent = '';
    if (!med) { $('med-error').textContent = 'Enter a medication'; return; }
    if (!dose || Number(dose) <= 0) { $('med-error').textContent = 'Enter a dose above zero'; return; }
    $('med-error').textContent = '';
    const unit = $('dose-unit').value;
    const o = { med, dose: `${dose} ${unit}`, route: $('route').value, status: 'Pending' };
    (orders[current] = orders[current] || []).push(o);
    save('ward.orders', orders);
    renderOrders();
    $('med-message').textContent = `Order added: ${med} ${dose} ${unit}`;
    $('med').value = '';
    $('dose').value = '';
  });

  $('save-note').addEventListener('click', () => {
    const text = $('note').value.trim();
    if (!text) return;
    const li = document.createElement('li');
    li.textContent = ($('note-urgent').checked ? 'URGENT: ' : '') + text;
    $('notes').appendChild(li);
    $('note').value = '';
    $('note-urgent').checked = false;
  });

  if (user && current) { listPatients(''); openChart(current); }
  else if (user) { listPatients(''); show('patients'); }
  else show('sign-in');
})();
