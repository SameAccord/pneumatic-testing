// Level 5: a UI drawn on a canvas. Hit-testing and keyboard handling are done by hand, like
// apps built on canvas toolkits. Made-up data only.
const canvas = document.getElementById('app');
const ctx = canvas.getContext('2d');
const ratio = window.devicePixelRatio || 1;
canvas.width = 640 * ratio;
canvas.height = 400 * ratio;
ctx.scale(ratio, ratio);

const orders = Array.from({ length: 8 }, (_, i) => ({
  id: `ORD-${2000 + i}`,
  customer: ['Bluebird Bakery', 'Cedar Hardware', 'Maple Books', 'Harbor Florist',
    'Summit Cycles', 'Willow Tea Room', 'Lantern Toys', 'Pebble Pottery'][i],
  total: 18.5 + i * 7.25,
}));

const state = { screen: 'signin', focus: 'user', user: '', pass: '', error: '', order: null };
const fields = {
  user: { x: 40, y: 90, w: 300, h: 36 },
  pass: { x: 40, y: 160, w: 300, h: 36 },
};
const signInButton = { x: 40, y: 220, w: 120, h: 40 };
const signOutButton = { x: 500, y: 20, w: 120, h: 32 };
const backButton = { x: 20, y: 340, w: 100, h: 36 };
const inside = (p, r) => p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h;

function setScreen(screen) {
  state.screen = screen;
  const extra = screen === 'detail' ? `&order=${state.order.id}` : '';
  history.replaceState(null, '', `#screen=${screen}${extra}`);
  document.title = `Level 5: ${screen}`;
  draw();
}

function button(r, label, primary = true) {
  ctx.fillStyle = primary ? '#334e68' : '#d9e2ec';
  ctx.fillRect(r.x, r.y, r.w, r.h);
  ctx.fillStyle = primary ? '#fff' : '#243b53';
  ctx.font = '16px sans-serif';
  ctx.textBaseline = 'middle';
  ctx.fillText(label, r.x + 14, r.y + r.h / 2);
}

function draw() {
  ctx.clearRect(0, 0, 640, 400);
  ctx.fillStyle = '#fff';
  ctx.fillRect(0, 0, 640, 400);
  ctx.fillStyle = '#102a43';
  ctx.textBaseline = 'alphabetic';
  ctx.font = 'bold 22px sans-serif';
  if (state.screen === 'signin') {
    ctx.fillText('Sign in', 40, 50);
    for (const [name, label] of [['user', 'User name'], ['pass', 'Password']]) {
      const f = fields[name];
      ctx.font = '14px sans-serif';
      ctx.fillStyle = '#486581';
      ctx.fillText(label, f.x, f.y - 6);
      ctx.strokeStyle = state.focus === name ? '#f0b429' : '#9fb3c8';
      ctx.lineWidth = 2;
      ctx.strokeRect(f.x, f.y, f.w, f.h);
      ctx.fillStyle = '#102a43';
      ctx.font = '16px sans-serif';
      const text = name === 'pass' ? '•'.repeat(state.pass.length) : state.user;
      ctx.fillText(text + (state.focus === name ? '|' : ''), f.x + 8, f.y + 24);
    }
    button(signInButton, 'Sign in');
    ctx.fillStyle = '#ab091e';
    ctx.font = '14px sans-serif';
    ctx.fillText(state.error, 40, 290);
    ctx.fillStyle = '#627d98';
    ctx.fillText('Demo account: demo / demo-pass', 40, 330);
  } else if (state.screen === 'orders') {
    ctx.fillText('Orders', 20, 45);
    button(signOutButton, 'Sign out', false);
    ctx.font = '16px sans-serif';
    orders.forEach((o, i) => {
      const y = 70 + 36 * i;
      ctx.fillStyle = i % 2 ? '#f0f4f8' : '#fff';
      ctx.fillRect(20, y, 600, 36);
      ctx.fillStyle = '#102a43';
      ctx.fillText(o.id, 30, y + 24);
      ctx.fillText(o.customer, 150, y + 24);
      ctx.fillText(`$${o.total.toFixed(2)}`, 520, y + 24);
    });
  } else if (state.screen === 'detail') {
    const o = state.order;
    ctx.fillText(o.id, 20, 50);
    ctx.font = '16px sans-serif';
    ctx.fillText(`Customer: ${o.customer}`, 20, 100);
    ctx.fillText(`Total: $${o.total.toFixed(2)}`, 20, 130);
    button(backButton, 'Back');
  }
}

function submit() {
  if (state.user === 'demo' && state.pass === 'demo-pass') {
    state.error = '';
    setScreen('orders');
  } else {
    state.error = 'Wrong user name or password';
    draw();
  }
}

canvas.addEventListener('mousedown', (e) => {
  const r = canvas.getBoundingClientRect();
  const p = { x: e.clientX - r.left, y: e.clientY - r.top };
  canvas.focus();
  if (state.screen === 'signin') {
    for (const name of Object.keys(fields)) if (inside(p, fields[name])) state.focus = name;
    if (inside(p, signInButton)) return submit();
    draw();
  } else if (state.screen === 'orders') {
    if (inside(p, signOutButton)) {
      state.user = '';
      state.pass = '';
      state.focus = 'user';
      return setScreen('signin');
    }
    const i = Math.floor((p.y - 70) / 36);
    if (p.x >= 20 && p.x <= 620 && i >= 0 && i < orders.length) {
      state.order = orders[i];
      setScreen('detail');
    }
  } else if (state.screen === 'detail' && inside(p, backButton)) {
    setScreen('orders');
  }
});

canvas.addEventListener('keydown', (e) => {
  if (state.screen !== 'signin') return;
  if (e.key === 'Tab') {
    e.preventDefault();
    state.focus = state.focus === 'user' ? 'pass' : 'user';
  } else if (e.key === 'Enter') {
    return submit();
  } else if (e.key === 'Backspace') {
    state[state.focus] = state[state.focus].slice(0, -1);
  } else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey) {
    state[state.focus] += e.key;
  } else {
    return;
  }
  e.preventDefault();
  draw();
});

setScreen('signin');
