// Registration with browser and server checks. Made-up data only.
const $ = s => document.querySelector(s);
const FIELDS = ['username', 'email', 'password', 'confirm', 'phone', 'company', 'terms'];

function setError(name, text) {
  const input = $('#' + name), out = $('#' + name + '-error');
  input.setAttribute('aria-invalid', text ? 'true' : 'false');
  out.textContent = text || '';
  out.hidden = !text;
}

function clientErrors() {
  const e = {};
  const v = n => $('#' + n).value.trim();
  if (v('username').length < 3) e.username = 'Use at least 3 characters.';
  if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(v('email'))) e.email = 'Enter an email address like name@example.com.';
  if ($('#password').value.length < 10 || !/\d/.test($('#password').value)) e.password = 'Use 10 or more characters with a number.';
  if ($('#confirm').value !== $('#password').value) e.confirm = 'The passwords do not match.';
  if (v('phone') && !/^\(?\d{3}\)?[ -.]?\d{3}[-.]?\d{4}$/.test(v('phone'))) e.phone = 'Enter a phone number like (555) 010-1234.';
  if (document.querySelector('input[name=kind]:checked').value === 'business' && !v('company')) e.company = 'Enter the company name.';
  if (!$('#terms').checked) e.terms = 'Accept the terms to go on.';
  return e;
}

function show(errors) {
  for (const f of FIELDS) setError(f, errors[f]);
  const names = Object.keys(errors);
  const sum = $('#error-summary');
  sum.hidden = !names.length;
  if (names.length) {
    sum.textContent = names.length === 1 ? 'Fix 1 problem to go on.' : `Fix ${names.length} problems to go on.`;
    sum.focus();
  }
}

// live checks after the first blur
for (const f of ['username', 'email', 'password', 'confirm', 'phone']) {
  $('#' + f).addEventListener('blur', () => setError(f, clientErrors()[f]));
}
$('#password').addEventListener('input', () => {
  const p = $('#password').value;
  const score = [p.length >= 10, /\d/.test(p), /[A-Z]/.test(p), /[^A-Za-z0-9]/.test(p)].filter(Boolean).length;
  $('#strength').textContent = p ? ['weak', 'weak', 'fair', 'good', 'strong'][score] : 'none';
});
for (const r of document.querySelectorAll('input[name=kind]')) {
  r.onchange = () => { $('#company-field').hidden = r.value !== 'business' || !r.checked; };
}
$('#bio').oninput = () => $('#bio-left').textContent = 140 - $('#bio').value.length;
$('#register').onreset = () => { setTimeout(() => { show({}); $('#company-field').hidden = true; $('#bio-left').textContent = 140; $('#strength').textContent = 'none'; }); };

$('#register').onsubmit = async e => {
  e.preventDefault();
  const errors = clientErrors();
  if (Object.keys(errors).length) return show(errors);
  $('#submit').disabled = true;
  $('#submit').textContent = 'Creating…';
  const res = await fetch('/api/register', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      username: $('#username').value, email: $('#email').value,
      password: $('#password').value, terms: $('#terms').checked,
    }),
  });
  const out = await res.json();
  $('#submit').disabled = false;
  $('#submit').textContent = 'Create account';
  if (!res.ok) return show(out.errors || {});
  show({});
  $('#register').hidden = true;
  $('#user-id').textContent = out.id;
  $('#done').hidden = false;
};
