// pneumatic recorder: turns clicks, double and right clicks, typing, choices, drags and file
// uploads into actions with the most stable selector it can find. Needs window.__pneumatic (pneumatic.js). Each action is sent to Rust through the
// `__pneumaticRecord` binding as JSON; tests call window.__pneumaticRecorder.bestSelector directly.
//
// Selector priority (like Playwright codegen, see bestSelector in pneumatic.js): test id, role +
// accessible name, label, placeholder, short unique text, then a CSS path. Every candidate must
// match exactly one element or it is skipped.
//
// Values typed into password fields, or that look like personal data, are never sent: the
// action carries `secret: true` and the generated code reads an environment variable instead.
//
// Drags: an HTML5 drag (dragstart, then drop) becomes `drag` from the source to the drop target.
// A pointer drag (a sortable list or slider moved by mouse or pointer events) becomes `drag` onto
// the element it was released over, or `drag_by` an offset when it was released over its own
// track or list (sliders always). A press that moves less than DRAG_MIN pixels is a click, and
// the click the browser fires after a drag is not a step. Dragging across text selects it and
// is not recorded.
//
// Uploads: a file input's change becomes `upload` with the chosen files' NAMES only (a page
// never sees paths, and file contents are never read; a name that looks like personal data is
// replaced by file1.pdf). When a button opened the file chooser
// (it called input.click() or showPicker()), the upload carries `dedupe: true` so the button's
// click is dropped: replaying it would open the browser's file dialog.
//
// Checks: a toolbar at the top of the page (top frame only) adds assertions. Text, Visible and
// Value start picking: the element under the pointer is outlined with the selector the check
// will use, and a click picks it without the page seeing the press or the click (Escape
// cancels). Text opens a small editor to trim the expected text or make it a "contains" check;
// Visible and Value are added at once; Title checks the page title. Text or a value that looks
// like personal data is never sent: the check carries `secret: true` and the test reads an
// environment variable. The toolbar sits in a closed shadow root, so page selectors and styles
// do not reach it, and its own clicks and keys are not steps.
(() => {
  if (window.__pneumaticRecorder) return;
  const L = window.__pneumatic;
  // selector choice and secret detection live in pneumatic.js, shared with pneumatic-mcp's recording
  const bestSelector = el => L.bestSelector(el);
  const isSecret = (el, value) => L.isSecret(el, value);

  function target(el) {
    // clicks on an icon inside a button belong to the button
    const t = el.closest && el.closest('button,a[href],[role=button],[role=link],[role=checkbox],[role=tab],[role=menuitem],label,input,select,textarea,summary,[data-testid]');
    return t || el;
  }

  function send(action) {
    action.url = location.href;
    action.time = Date.now();
    if (typeof window.__pneumaticRecord === 'function') window.__pneumaticRecord(JSON.stringify(action));
    (window.__pneumaticRecorder.log || []).push(action);
  }

  const isFile = el => !!el && el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'file';
  // the chosen files' names; one that looks like personal data (an e-mail address, a record
  // number) becomes file1.pdf, keeping only its extension
  const fileNames = (el, files) => Array.from(files || []).map((f, i) => {
    if (!isSecret(el, f.name)) return f.name;
    const ext = /\.[A-Za-z0-9]{1,8}$/.exec(f.name);
    return 'file' + (i + 1) + (ext ? ext[0] : '');
  });
  // the click step sent during the current event, so a file chooser it opens can be traced to it
  let clickNow = null;
  // a file input whose chooser a script opened: { el, opener } (opener: the click step, if any)
  let chooser = null;
  function scriptOpened(input) {
    chooser = { el: input, opener: clickNow };
  }
  // the click the browser fires after a pointer drag (until this time) is not a step
  let swallowClick = 0;

  function onClick(e) {
    if (!e.isTrusted) {
      // a page script opening a hidden file input from its own button
      if (isFile(e.target)) scriptOpened(e.target);
      return;
    }
    if (swallowClick) {
      const after = Date.now() <= swallowClick;
      swallowClick = 0;
      if (after) return;
    }
    chooser = null;
    const el = target(e.target);
    const tag = el.tagName;
    const type = (el.type || '').toLowerCase();
    // typing and choosing are recorded on change; clicks into fields add nothing
    if (tag === 'SELECT' || tag === 'TEXTAREA') return;
    if (tag === 'INPUT' && !['button', 'submit', 'reset', 'image', 'checkbox', 'radio'].includes(type)) return;
    if (tag === 'LABEL' && el.control) return; // the control's own change event follows
    if (tag === 'INPUT' && (type === 'checkbox' || type === 'radio')) {
      send({ action: el.checked ? 'check' : 'uncheck', selector: bestSelector(el) });
      return;
    }
    const step = { action: 'click', selector: bestSelector(el) };
    send(step);
    clickNow = step;
    setTimeout(() => { if (clickNow === step) clickNow = null; }, 0);
  }

  // a double click arrives as click, click, dblclick; the Rust side folds the clicks away
  function onDblClick(e) {
    if (!e.isTrusted) return;
    const el = target(e.target);
    if (['INPUT', 'SELECT', 'TEXTAREA'].includes(el.tagName) && !['button', 'submit', 'reset', 'image'].includes((el.type || '').toLowerCase())) return;
    send({ action: 'dblclick', selector: bestSelector(el) });
  }

  function onContextMenu(e) {
    // a trusted contextmenu from the mouse (button 2); the keyboard's menu key is not a click
    if (!e.isTrusted || e.button !== 2) return;
    send({ action: 'right_click', selector: bestSelector(target(e.target)) });
  }

  function onChange(e) {
    if (!e.isTrusted) return;
    const el = e.target;
    if (el.tagName === 'SELECT') {
      send({ action: 'select', selector: bestSelector(el), values: Array.from(el.selectedOptions).map(o => o.value) });
    } else if (el.tagName === 'INPUT' && ['checkbox', 'radio'].includes((el.type || '').toLowerCase())) {
      // already recorded by the click (keyboard toggles land here only)
      if (e.detail !== 'click') send({ action: el.checked ? 'check' : 'uncheck', selector: bestSelector(el), dedupe: true });
    } else if (isFile(el)) {
      // names only: where the files came from is not the page's to know, contents never leave
      const values = fileNames(el, el.files);
      const opened = chooser && chooser.el === el && chooser.opener;
      chooser = null;
      send(opened ? { action: 'upload', selector: bestSelector(el), values, dedupe: true } : { action: 'upload', selector: bestSelector(el), values });
    }
  }

  // ---------- drags ----------
  const DRAG_MIN = 8;
  let press = null; // { el, x, y, selector } from button down until up
  let html5 = null; // { selector } while an HTML5 drag runs
  const isField = el => /^(INPUT|SELECT|TEXTAREA|OPTION)$/.test(el.tagName) || el.isContentEditable;
  const slider = el => !!(el.closest && el.closest('[role=slider],[role=scrollbar],[role=separator],[aria-valuenow]'));
  const root = el => el === document.documentElement || el === document.body;
  const elementOf = n => (n && n.nodeType === 1 ? n : n && n.parentElement) || null;

  function onDown(e) {
    if (!e.isTrusted || e.button !== 0) return;
    // the mousedown that follows its pointerdown
    if (press && press.x === e.clientX && press.y === e.clientY) return;
    press = null;
    const raw = elementOf(e.target);
    if (!raw || root(raw) || isField(raw)) return;
    // a press on an element's scroll bar scrolls it
    if (raw.clientWidth > 0 && (e.offsetX > raw.clientWidth || e.offsetY > raw.clientHeight)) return;
    press = { el: target(raw), x: e.clientX, y: e.clientY, selector: null };
  }

  function onMove(e) {
    if (!e.isTrusted || !press || press.selector) return;
    // once it is a drag, take the selector before the page starts moving things
    if (Math.hypot(e.clientX - press.x, e.clientY - press.y) >= DRAG_MIN) press.selector = bestSelector(press.el);
  }

  // what the pointer was released over: not the dragged element (pages move it with the
  // pointer) nor anything inside it; null over the page itself or over what holds the source
  // (its slider track, its own list), which makes the step a move by an offset
  function dropTarget(x, y, src) {
    const stack = document.elementsFromPoint ? document.elementsFromPoint(x, y)
      : document.elementFromPoint ? [document.elementFromPoint(x, y)] : [];
    for (const el of stack) {
      if (!el || root(el) || el.contains(src)) return null;
      if (src.contains(el)) continue;
      const t = target(el);
      return t.contains(src) ? el : t;
    }
    return null;
  }

  function onUp(e) {
    const p = press;
    press = null;
    if (!p || !e.isTrusted || e.button !== 0 || html5) return;
    const dx = Math.round(e.clientX - p.x), dy = Math.round(e.clientY - p.y);
    if (Math.hypot(dx, dy) < DRAG_MIN) return; // a click
    const sel = window.getSelection && window.getSelection();
    if (sel && !sel.isCollapsed && String(sel).trim()) return; // selecting text
    swallowClick = Date.now() + 1000;
    // a click on the common ancestor follows in the same task, if at all
    setTimeout(() => { swallowClick = 0; }, 0);
    const selector = p.selector || bestSelector(p.el);
    const over = slider(p.el) ? null : dropTarget(e.clientX, e.clientY, p.el);
    if (over) send({ action: 'drag', selector, value: bestSelector(over) });
    else send({ action: 'drag_by', selector, values: [String(dx), String(dy)] });
  }

  function onDragStart(e) {
    if (!e.isTrusted) return;
    press = null; // the browser owns the pointer now: no button up follows
    html5 = null;
    const el = elementOf(e.target);
    // dragging selected text (into a field, say) is not an element drag
    if (!el || e.target.nodeType !== 1) return;
    const sel = window.getSelection && window.getSelection();
    if (sel && !sel.isCollapsed && String(sel).trim() && el.getAttribute('draggable') !== 'true') return;
    html5 = { selector: bestSelector(el) };
  }

  function onDrop(e) {
    if (!e.isTrusted) return;
    const over = target(elementOf(e.target) || document.body);
    const files = e.dataTransfer && e.dataTransfer.files;
    if (!html5 && files && files.length) {
      // files dropped from outside the browser: a test cannot do that, say so in the script
      const names = fileNames(over, files).join(', ');
      send({ action: 'todo', value: 'files dropped onto ' + bestSelector(over) + ' (' + names + '); drops from outside the page cannot be replayed: put the files in the page\'s file input with set_input_files' });
      return;
    }
    if (!html5) return;
    send({ action: 'drag', selector: html5.selector, value: bestSelector(over) });
    html5 = null;
  }

  function onInput(e) {
    if (!e.isTrusted) return;
    const el = e.target;
    if (!(el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !['checkbox', 'radio', 'button', 'submit', 'file'].includes((el.type || '').toLowerCase())) || el.isContentEditable)) return;
    const value = el.isContentEditable ? el.innerText : el.value;
    const secret = isSecret(el, value);
    send({ action: 'fill', selector: bestSelector(el), value: secret ? '' : value, secret });
  }

  function onKey(e) {
    if (!e.isTrusted) return;
    if (['Enter', 'Escape', 'Tab'].includes(e.key) && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const el = document.activeElement;
      if (e.key === 'Tab') return; // focus moves are not worth a step
      send({ action: 'press', selector: el && el !== document.body ? bestSelector(el) : null, key: e.key });
    }
  }

  // ---------- checks: the toolbar, picking an element, the text editor ----------
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  let host = null;   // <pneumatic-recorder>, holding the closed shadow root `ui`
  let ui = null;
  let parts = null;  // the toolbar's elements
  let mode = null;   // 'text', 'visible' or 'value' while picking
  let shown = null;  // the element outlined while picking, and its selector
  let shownSel = '';
  let editing = null; // { el, selector, full } while the text editor is open
  let statusTimer = 0;
  // events from inside the toolbar reach page listeners retargeted to its host
  const ours = e => !!host && e.target === host;
  const VALUE_TYPES = ['checkbox', 'radio', 'file', 'button', 'submit', 'reset', 'image', 'hidden'];

  // what a check on the element under the pointer would be about; null when it cannot be
  function pickable(raw, m) {
    const el = elementOf(raw);
    if (!el || el === host || root(el)) return null;
    if (m === 'value') {
      const f = el.closest('input,select,textarea');
      return f && !(f.tagName === 'INPUT' && VALUE_TYPES.includes((f.type || '').toLowerCase())) ? f : null;
    }
    // text inside a button, link or label is about that control; anything else is what it says
    return el.closest('button,a[href],[role=button],[role=link],[role=tab],[role=menuitem],[role=option],label,summary,option') || el;
  }
  const textOf = el => norm(el.innerText !== undefined ? el.innerText : el.textContent);
  // a text check's selector does not name the text it checks (`text="Saved"` would only ever
  // find an element that already says Saved)
  const selectorFor = (el, m) => L.bestSelector(el, m === 'text');

  function status(msg) {
    if (!parts) return;
    parts.status.textContent = msg;
    parts.status.title = msg;
    clearTimeout(statusTimer);
    if (msg) statusTimer = setTimeout(() => { parts.status.textContent = ''; }, 4000);
  }

  function setMode(m) {
    mode = m;
    shown = null;
    if (!parts) return;
    for (const b of parts.modes) b.setAttribute('aria-pressed', String(b.dataset.mode === m));
    parts.box.hidden = parts.tag.hidden = true;
    if (m) {
      closeEditor();
      status(m === 'value' ? 'Click a field (Escape cancels)' : 'Click an element (Escape cancels)');
    }
  }

  function outline(raw) {
    if (!mode || !parts) return;
    const el = pickable(raw, mode);
    if (!el) {
      shown = null;
      parts.box.hidden = parts.tag.hidden = true;
      if (mode === 'value' && elementOf(raw) && elementOf(raw) !== host) {
        const r = elementOf(raw).getBoundingClientRect();
        place(r, 'not a field', true);
      }
      return;
    }
    if (el !== shown) {
      shown = el;
      try { shownSel = selectorFor(el, mode); } catch (e) { shownSel = '?'; }
    }
    place(el.getBoundingClientRect(), shownSel, false);
  }

  function place(r, label, bad) {
    const { box, tag } = parts;
    box.hidden = tag.hidden = false;
    box.classList.toggle('bad', bad);
    Object.assign(box.style, { left: r.left + 'px', top: r.top + 'px', width: r.width + 'px', height: r.height + 'px' });
    tag.textContent = label;
    const below = r.top < 28;
    Object.assign(tag.style, { left: Math.max(0, r.left) + 'px', top: (below ? r.bottom + 4 : r.top - 24) + 'px' });
  }

  function pick(raw) {
    const m = mode;
    const el = pickable(raw, m);
    if (!el) {
      status(m === 'value' ? 'That is not a field: click an input, select or text area' : 'Nothing to check there');
      return;
    }
    const selector = selectorFor(el, m);
    if (m === 'visible') {
      setMode(null);
      send({ action: 'expect_visible', selector });
      status('Added: visible ' + selector);
    } else if (m === 'value') {
      setMode(null);
      const value = el.value || '';
      const secret = isSecret(el, value);
      send({ action: 'expect_value', selector, value: secret ? '' : value, secret });
      status(secret ? 'Added: value of ' + selector + ' (read from an environment variable)' : 'Added: value of ' + selector);
    } else {
      const full = textOf(el);
      if (!full) {
        status('That element has no text: pick another one');
        return;
      }
      setMode(null);
      if (isSecret(el, full)) {
        // the editor would only show what may never be written down
        send({ action: 'expect_text', selector, value: '', secret: true });
        status('Added: text of ' + selector + ' (looks like personal data: read from an environment variable)');
        return;
      }
      openEditor(el, selector, full);
    }
  }

  function openEditor(el, selector, full) {
    editing = { el, selector, full };
    const { editor, sel, text, contains } = parts;
    sel.textContent = selector;
    text.value = full;
    contains.checked = false;
    editor.hidden = false;
    text.focus();
    text.select();
  }

  function closeEditor() {
    editing = null;
    if (parts) parts.editor.hidden = true;
  }

  function addText() {
    if (!editing) return;
    const { el, selector, full } = editing;
    const value = norm(parts.text.value);
    if (!value) {
      status('Type the text to expect');
      return;
    }
    const contains = parts.contains.checked;
    const secret = isSecret(el, value);
    closeEditor();
    send({ action: contains ? 'expect_contains' : 'expect_text', selector, value: secret ? '' : value, secret });
    if (!contains && value !== full) {
      status('Added, but ' + selector + ' says something else now: the check fails until it does');
    } else {
      const what = secret ? 'text from an environment variable' : JSON.stringify(value.length > 40 ? value.slice(0, 40) + '...' : value);
      status('Added: ' + selector + (contains ? ' contains ' : ' has ') + what);
    }
  }

  function addTitle() {
    setMode(null);
    closeEditor();
    const value = norm(document.title);
    const secret = isSecret(document.documentElement, value);
    send({ action: 'expect_title', value: secret ? '' : value, secret });
    status('Added: title ' + (secret ? '(read from an environment variable)' : JSON.stringify(value)));
  }

  const CSS = `
    :host { all: initial; }
    [hidden] { display: none !important; }
    .bar { position: fixed; top: 8px; left: 50%; transform: translateX(-50%); z-index: 2147483647;
      display: flex; align-items: center; gap: 4px; padding: 4px 6px; border-radius: 6px;
      background: #1f2328; color: #fff; font: 12px/1.4 system-ui, sans-serif; box-shadow: 0 2px 8px rgba(0,0,0,.35); }
    .bar.bottom { top: auto; bottom: 8px; }
    .rec { color: #ff6b6b; margin-right: 4px; white-space: nowrap; }
    button { font: inherit; color: #fff; background: #2d333b; border: 1px solid #545d68; border-radius: 4px;
      padding: 2px 8px; cursor: pointer; }
    button:hover { background: #3d444d; }
    button[aria-pressed="true"] { background: #1f6feb; border-color: #1f6feb; }
    .status { margin-left: 6px; color: #b4e1b4; max-width: 380px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .box { position: fixed; pointer-events: none; z-index: 2147483646; box-sizing: border-box;
      border: 2px solid #1f6feb; background: rgba(31,111,235,.12); }
    .box.bad { border-color: #d1242f; background: rgba(209,36,47,.08); }
    .tag { position: fixed; pointer-events: none; z-index: 2147483647; max-width: 60vw; overflow: hidden;
      text-overflow: ellipsis; white-space: nowrap; padding: 2px 6px; border-radius: 3px;
      background: #1f2328; color: #fff; font: 11px/1.4 ui-monospace, Consolas, monospace; }
    .editor { position: fixed; top: 44px; left: 50%; transform: translateX(-50%); z-index: 2147483647;
      width: min(480px, 90vw); box-sizing: border-box; padding: 8px; border-radius: 6px; border: 1px solid #8c959f;
      background: #fff; color: #1f2328; font: 12px/1.4 system-ui, sans-serif; box-shadow: 0 4px 16px rgba(0,0,0,.3); }
    .bar.bottom ~ .editor { top: auto; bottom: 44px; }
    .editor code { font: 11px ui-monospace, Consolas, monospace; word-break: break-all; }
    .editor textarea { display: block; width: 100%; box-sizing: border-box; min-height: 56px; margin: 6px 0;
      font: 12px ui-monospace, Consolas, monospace; }
    .editor .row { display: flex; align-items: center; gap: 6px; }
    .editor .row label { flex: 1; }
    .editor button { color: #1f2328; background: #f6f8fa; border-color: #8c959f; }
    .editor button.add { color: #fff; background: #1f883d; border-color: #1f883d; }`;

  function make(tag, props, kids) {
    const el = document.createElement(tag);
    Object.assign(el, props || {});
    for (const k of kids || []) el.append(k);
    return el;
  }

  function mount() {
    if (host || window.top !== window || !document.documentElement) return;
    host = document.createElement('pneumatic-recorder');
    ui = host.attachShadow({ mode: 'closed' });
    // a constructed sheet is CSSOM, so a page's style-src policy does not block it
    try {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(CSS);
      ui.adoptedStyleSheets = [sheet];
    } catch (e) {
      ui.append(make('style', { textContent: CSS }));
    }
    const modeButton = (m, label, title) => {
      const b = make('button', { type: 'button', textContent: label, title });
      b.dataset.mode = m;
      b.setAttribute('aria-pressed', 'false');
      b.addEventListener('click', () => setMode(mode === m ? null : m));
      return b;
    };
    const modes = [
      modeButton('text', 'Text', 'Check an element\'s text: click it in the page'),
      modeButton('visible', 'Visible', 'Check an element is visible: click it in the page'),
      modeButton('value', 'Value', 'Check a field\'s value: click it in the page'),
    ];
    const title = make('button', { type: 'button', textContent: 'Title', title: 'Check the page title' });
    title.addEventListener('click', addTitle);
    const flip = make('button', { type: 'button', textContent: '⇅', title: 'Move the toolbar to the other edge' });
    const statusEl = make('span', { className: 'status' });
    statusEl.setAttribute('role', 'status');
    const bar = make('div', { className: 'bar' }, [make('span', { className: 'rec', textContent: '● Recording' }), make('span', { textContent: 'Check:' }), ...modes, title, flip, statusEl]);
    flip.addEventListener('click', () => bar.classList.toggle('bottom'));
    const sel = make('code');
    const text = make('textarea', { spellcheck: false });
    text.setAttribute('aria-label', 'Expected text');
    const contains = make('input', { type: 'checkbox' });
    const add = make('button', { type: 'button', textContent: 'Add check', className: 'add' });
    const cancel = make('button', { type: 'button', textContent: 'Cancel' });
    add.addEventListener('click', addText);
    cancel.addEventListener('click', () => { closeEditor(); status('Check not added'); });
    text.addEventListener('input', () => {
      // shortened to a part of the text: that is a "contains" check
      const v = norm(text.value);
      if (editing && v && v !== editing.full && editing.full.includes(v)) contains.checked = true;
    });
    text.addEventListener('keydown', e => {
      if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); addText(); }
      else if (e.key === 'Escape') { closeEditor(); status('Check not added'); }
    });
    const editor = make('div', { className: 'editor', hidden: true }, [
      make('div', {}, ['Text of ', sel]),
      text,
      make('div', { className: 'row' }, [make('label', {}, [contains, ' contains (only part of the text)']), cancel, add]),
    ]);
    editor.setAttribute('role', 'dialog');
    editor.setAttribute('aria-label', 'Text check');
    const box = make('div', { className: 'box', hidden: true });
    const tag = make('div', { className: 'tag', hidden: true });
    ui.append(bar, editor, box, tag);
    parts = { bar, modes, title, flip, status: statusEl, editor, sel, text, contains, add, cancel, box, tag };
    // the toolbar's own input stops here: not a step, and not seen by the page's bubbling
    // listeners (a page's "click outside closes the menu" must not fire)
    for (const t of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu',
      'keydown', 'keyup', 'keypress', 'beforeinput', 'input', 'focusin', 'focusout', 'wheel', 'dragstart', 'touchstart', 'touchend']) {
      ui.addEventListener(t, e => {
        // a press outside the text box keeps the page's focus (and its open popups)
        if (t === 'mousedown' && !/^(TEXTAREA|INPUT)$/.test(e.target.tagName)) e.preventDefault();
        e.stopPropagation();
      });
    }
    document.documentElement.appendChild(host);
  }

  // picking: the page does not see presses or clicks, the click picks
  const SWALLOW = ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu', 'dragstart', 'touchstart', 'touchend'];
  for (const t of SWALLOW) {
    window.addEventListener(t, e => {
      if (!mode || !e.isTrusted || ours(e)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (t === 'click' && e.button === 0) pick(e.target);
    }, true);
  }
  for (const t of ['pointermove', 'mousemove']) {
    window.addEventListener(t, e => {
      if (!mode || !e.isTrusted) return;
      if (ours(e)) { shown = null; if (parts) parts.box.hidden = parts.tag.hidden = true; return; }
      outline(e.target);
    }, true);
  }
  window.addEventListener('scroll', () => { if (mode && shown && shown.isConnected) place(shown.getBoundingClientRect(), shownSel, false); }, true);
  window.addEventListener('keydown', e => {
    if (!mode || !e.isTrusted || e.key !== 'Escape' || ours(e)) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    setMode(null);
    status('Picking cancelled');
  }, true);
  // (at document start there is no <body> yet: wait for the page)
  const ready = () => document.readyState !== 'loading' || !!document.body;
  if (ready()) mount();
  else document.addEventListener('DOMContentLoaded', mount);
  // a page that removes the toolbar (or replaces <html>) gets it back
  if (window.top === window && window.MutationObserver) {
    const back = () => {
      if (!host) return;
      const html = document.documentElement;
      if (html && host.parentNode !== html) html.appendChild(host);
      if (html && html !== watched) { watched = html; mo.observe(html, { childList: true }); }
    };
    let watched = null;
    const mo = new MutationObserver(back);
    mo.observe(document, { childList: true });
    if (ready()) back();
    else document.addEventListener('DOMContentLoaded', back);
  }

  // the recorder's own listeners skip the toolbar
  const on = (type, fn) => document.addEventListener(type, e => { if (!ours(e)) fn(e); }, true);
  on('click', onClick);
  on('dblclick', onDblClick);
  on('contextmenu', onContextMenu);
  on('change', onChange);
  on('input', onInput);
  on('keydown', onKey);
  // both families: a page that cancels pointerdown gets no mouse events, and an old one no pointer events
  for (const t of ['pointerdown', 'mousedown']) on(t, onDown);
  for (const t of ['pointermove', 'mousemove']) on(t, onMove);
  for (const t of ['pointerup', 'mouseup']) on(t, onUp);
  on('pointercancel', () => { press = null; });
  on('dragstart', onDragStart);
  on('drop', onDrop);
  on('dragend', () => { html5 = null; });
  // a closed file chooser without a choice (`cancel` does not bubble; capture still sees it)
  on('cancel', e => { if (chooser && chooser.el === e.target) chooser = null; });
  const picker = window.HTMLInputElement && HTMLInputElement.prototype.showPicker;
  if (picker) {
    HTMLInputElement.prototype.showPicker = function () {
      if (isFile(this)) scriptOpened(this);
      return picker.apply(this, arguments);
    };
  }
  // `ui()` and `pick()` are for tests; a page could reach the binding directly anyway
  window.__pneumaticRecorder = { bestSelector, isSecret, log: [], ui: () => ui, pick: m => setMode(m || null), picking: () => mode };
})();
