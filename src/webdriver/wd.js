// Page-side helpers for pneumatic-webdriver. Installed once per document as window.__pneumaticWd, next
// to window.__pneumatic (pneumatic.js), whose `refs` map holds the elements: a WebDriver element id is a
// pneumatic `ref=` selector, so every Tab action (auto-wait, hit test, frames) works on it.
// Kept in one file so it can be syntax-checked with `node --check`.
(() => {
  if (window.__pneumaticWd) return true;
  const EL = 'element-6066-11e4-a52e-4f735466cecf';
  const SHADOW = 'shadow-6066-11e4-a52e-4f735466cecf';
  const WINDOW = 'window-fcc6-11e5-b4f8-330a88ab9d7f';
  const FRAME = 'frame-075b-4da1-b6ba-e579c2d3230a';
  const ids = new WeakMap(); // element -> id
  let next = 0;
  const L = () => window.__pneumatic;

  class Fail extends Error {
    constructor(code, message) { super(message); this.code = code; }
  }

  function rand() { return Math.floor(Math.random() * 0x100000000).toString(16).padStart(8, '0'); }

  // The id of an element (or shadow root), the same one each time it is found.
  function idOf(node) {
    const refs = L().refs;
    let id = ids.get(node);
    if (id) {
      const w = refs.get(id);
      if (w && w.deref() === node) return id;
    }
    id = 'wd-' + rand() + rand() + '-' + (++next);
    ids.set(node, id);
    refs.set(id, new WeakRef(node));
    return id;
  }

  function lookup(id) {
    const w = L().refs.get(id);
    return w ? w.deref() : undefined;
  }

  // The element for an id, or a `stale element reference` error: the id belongs to another
  // document (the page navigated) or the element left the page.
  function need(id) {
    const el = lookup(id);
    if (!el || !el.isConnected || el.nodeType !== 1) {
      throw new Fail('stale element reference', 'element ' + id + ' is no longer attached to the page (it was removed, or the page navigated)');
    }
    return el;
  }

  function needShadow(id) {
    const r = lookup(id);
    if (!r || r.nodeType !== 11 || !r.host || !r.host.isConnected) {
      throw new Fail('detached shadow root', 'shadow root ' + id + ' is no longer attached to the page');
    }
    return r;
  }

  // The document of the current frame: `frames` are the ids of the iframes switched into,
  // outermost first. Only same-origin frames can be reached from the page.
  function ctxDoc(frames) {
    let doc = document;
    for (const f of frames) {
      const el = lookup(f);
      if (!el || !el.isConnected) throw new Fail('no such frame', 'the frame switched to is no longer on the page');
      let d = null;
      try { d = el.contentDocument; } catch (e) { d = null; }
      if (!d) throw new Fail('no such frame', 'cannot enter a cross-origin frame (only same-origin frames are supported)');
      doc = d;
    }
    return doc;
  }

  function text(el) { return (el.innerText !== undefined ? el.innerText : el.textContent) || ''; }

  // Find Element(s): the W3C location strategies.
  function find(frames, rootId, using, value) {
    const doc = ctxDoc(frames);
    let root = doc;
    if (rootId && rootId.shadow) root = needShadow(rootId.shadow);
    else if (rootId) root = need(rootId);
    let els;
    switch (using) {
      case 'css selector':
        try { els = Array.from(root.querySelectorAll(value)); } catch (e) { throw new Fail('invalid selector', 'invalid CSS selector `' + value + '`: ' + e.message); }
        break;
      case 'xpath': {
        if (root.nodeType === 11) throw new Fail('invalid selector', 'XPath is not supported inside a shadow root');
        let r;
        try { r = (root.ownerDocument || root).evaluate(value, root, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null); } catch (e) { throw new Fail('invalid selector', 'invalid XPath `' + value + '`: ' + e.message); }
        els = [];
        for (let i = 0; i < r.snapshotLength; i++) {
          const n = r.snapshotItem(i);
          if (n.nodeType !== 1) throw new Fail('invalid selector', 'the XPath `' + value + '` selects nodes that are not elements');
          els.push(n);
        }
        break;
      }
      case 'link text':
      case 'partial link text': {
        const all = Array.from(root.querySelectorAll('a'));
        els = all.filter(a => {
          const t = text(a).trim();
          return using === 'link text' ? t === value : t.includes(value);
        });
        break;
      }
      case 'tag name':
        els = Array.from(root.querySelectorAll('*')).filter(e => e.localName === value.toLowerCase() || e.tagName === value);
        break;
      default:
        throw new Fail('invalid argument', 'unknown location strategy `' + using + '`');
    }
    return els.map(idOf);
  }

  function active(frames) {
    const doc = ctxDoc(frames);
    const el = doc.activeElement || doc.body;
    if (!el) throw new Fail('no such element', 'no element has focus');
    return idOf(el);
  }

  function shadow(id) {
    const el = need(id);
    if (!el.shadowRoot) throw new Fail('no such shadow root', 'the element has no open shadow root');
    return { [SHADOW]: idOf(el.shadowRoot) };
  }

  const BOOLEAN_ATTRS = new Set(['allowfullscreen', 'allowpaymentrequest', 'allowusermedia', 'async', 'autofocus', 'autoplay', 'checked', 'compact', 'complete', 'controls', 'declare', 'default', 'defaultchecked', 'defaultselected', 'defer', 'disabled', 'ended', 'formnovalidate', 'hidden', 'indeterminate', 'iscontenteditable', 'ismap', 'itemscope', 'loop', 'multiple', 'muted', 'nohref', 'nomodule', 'noresize', 'noshade', 'novalidate', 'nowrap', 'open', 'paused', 'playsinline', 'pubdate', 'readonly', 'required', 'reversed', 'scoped', 'seamless', 'seeking', 'selected', 'truespeed', 'typemustmatch', 'willvalidate']);

  function attribute(id, name) {
    const el = need(id);
    if (BOOLEAN_ATTRS.has(name.toLowerCase())) return el.hasAttribute(name) ? 'true' : null;
    return el.getAttribute(name);
  }

  function property(id, name) { return ser(need(id)[name], new Set()); }

  function css(id, name) {
    const el = need(id);
    return el.ownerDocument.defaultView.getComputedStyle(el).getPropertyValue(name);
  }

  function visible(el) { return L().isVisible(el); }

  function elementText(id) {
    const el = need(id);
    if (!visible(el)) return '';
    return text(el).replace(/[ \t ]+\n/g, '\n').replace(/\n[ \t ]+/g, '\n').trim();
  }

  function tag(id) { return need(id).localName || need(id).tagName.toLowerCase(); }

  function rect(id) {
    const el = need(id);
    const r = el.getBoundingClientRect();
    const win = el.ownerDocument.defaultView;
    return { x: r.left + win.scrollX, y: r.top + win.scrollY, width: r.width, height: r.height };
  }

  function enabled(id) {
    const el = need(id);
    try { return !el.matches(':disabled'); } catch (e) { return true; }
  }

  function selected(id) {
    const el = need(id);
    if (el.tagName === 'OPTION') return !!el.selected;
    if (el.tagName === 'INPUT' && ['checkbox', 'radio'].includes((el.type || '').toLowerCase())) return !!el.checked;
    return false;
  }

  function displayed(id) { return visible(need(id)); }

  function role(id) { return L().roleOf(need(id)) || ''; }

  function label(id) {
    const el = need(id);
    return L().nameOf(el, L().roleOf(el)) || '';
  }

  // Element Click on an <option>: select it the way a person would with the list, without a
  // mouse event (options in a closed <select> have no box to click).
  function optionClick(id) {
    const el = need(id);
    if (el.tagName !== 'OPTION') return false;
    const sel = el.closest('select');
    if (!sel) return false;
    if (sel.disabled || el.disabled) throw new Fail('element not interactable', 'the option or its list is disabled');
    if (sel.multiple) el.selected = !el.selected;
    else if (!el.selected) el.selected = true;
    else return true;
    sel.dispatchEvent(new Event('input', { bubbles: true }));
    sel.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }

  // What Element Send Keys needs to know before it waits on the element.
  function keysTarget(id) {
    const el = need(id);
    const file = el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'file';
    const editable = el.isContentEditable || el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !file);
    return { file, multiple: !!el.multiple, editable };
  }

  // Focus the element (and the frames it is in) for typing. A field that did not have focus
  // gets its caret at the end, so keys are appended like in chromedriver.
  function focusForKeys(id) {
    const el = need(id);
    for (const f of L().frameChain(el)) f.focus();
    const doc = el.ownerDocument;
    if (doc.activeElement === el) return true;
    el.focus();
    try {
      if (typeof el.setSelectionRange === 'function' && typeof el.value === 'string') {
        el.setSelectionRange(el.value.length, el.value.length);
      } else if (el.isContentEditable) {
        const r = doc.createRange();
        r.selectNodeContents(el);
        r.collapse(false);
        const s = doc.defaultView.getSelection();
        s.removeAllRanges();
        s.addRange(r);
      }
    } catch (e) { /* email and number inputs have no selection API */ }
    return true;
  }

  // Element Clear on an editable element: empty it and fire input and change.
  function clearable(id) {
    const el = need(id);
    if (el.isContentEditable) return 'contenteditable';
    const ok = el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !['button', 'checkbox', 'radio', 'image', 'reset', 'submit', 'hidden'].includes((el.type || '').toLowerCase()));
    if (!ok) throw new Fail('invalid element state', 'element <' + el.localName + '> cannot be cleared: it is not editable');
    if (el.readOnly) throw new Fail('invalid element state', 'element is read-only');
    if (el.disabled) throw new Fail('invalid element state', 'element is disabled');
    return 'field';
  }

  function clear(id) {
    const el = need(id);
    if (clearable(id) === 'contenteditable') {
      if (el.innerHTML === '') return true;
      el.innerHTML = '';
    } else if (el.tagName === 'INPUT' && el.type === 'file') {
      el.value = '';
    } else {
      if (el.value === '') return true;
      el.value = '';
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }

  // The center of an element in the top-level viewport, scrolled into view first (Actions).
  function center(id) {
    const el = need(id);
    for (const f of L().frameChain(el)) f.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    const r = el.getBoundingClientRect();
    const off = L().frameOffset(el);
    return { x: r.left + off.x + r.width / 2, y: r.top + off.y + r.height / 2 };
  }

  function isFrame(id) {
    const el = need(id);
    if (el.tagName !== 'IFRAME' && el.tagName !== 'FRAME') throw new Fail('no such frame', 'element <' + el.localName + '> is not a frame');
    return id;
  }

  function frameAt(frames, index) {
    const doc = ctxDoc(frames);
    const all = Array.from(doc.querySelectorAll('iframe, frame'));
    const el = all[index];
    if (!el) throw new Fail('no such frame', 'there is no frame number ' + index + ' (' + all.length + ' on the page)');
    return idOf(el);
  }

  function source(frames) {
    const doc = ctxDoc(frames);
    const dt = doc.doctype ? new XMLSerializer().serializeToString(doc.doctype) : '';
    return dt + (doc.documentElement ? doc.documentElement.outerHTML : '');
  }

  // ---- script arguments and results (the spec's JSON clone) ----
  function isElement(v) { return v && typeof v === 'object' && v.nodeType === 1 && typeof v.tagName === 'string'; }

  function ser(v, seen) {
    if (v === undefined || v === null) return null;
    const t = typeof v;
    if (t === 'number') return Number.isFinite(v) ? v : null;
    if (t === 'boolean' || t === 'string') return v;
    if (t === 'bigint') return v.toString();
    if (t === 'function' || t === 'symbol') return null;
    if (isElement(v)) return { [EL]: idOf(v) };
    if (v.nodeType === 11 && v.host) return { [SHADOW]: idOf(v) };
    if (v.nodeType === 9) return v.documentElement ? { [EL]: idOf(v.documentElement) } : null;
    if (v.window === v) return v === window ? { [WINDOW]: 'current' } : { [FRAME]: 'frame' };
    if (seen.has(v)) throw new Fail('javascript error', 'the script returned a cyclic object');
    seen.add(v);
    try {
      if (Array.isArray(v) || (typeof v.length === 'number' && typeof v.item === 'function')) {
        return Array.from(v, x => ser(x, seen));
      }
      if (typeof v.toJSON === 'function') return ser(v.toJSON(), seen);
      const out = {};
      for (const k of Object.keys(v)) out[k] = ser(v[k], seen);
      return out;
    } finally {
      seen.delete(v);
    }
  }

  function deser(v) {
    if (Array.isArray(v)) return v.map(deser);
    if (v && typeof v === 'object') {
      if (typeof v[EL] === 'string') return need(v[EL]);
      if (typeof v[SHADOW] === 'string') return needShadow(v[SHADOW]);
      const out = {};
      for (const k of Object.keys(v)) out[k] = deser(v[k]);
      return out;
    }
    return v;
  }

  // Execute Script / Execute Async Script. `fn` is the script compiled as a function body in
  // the top document; inside a frame it is compiled again in the frame's own window from `src`.
  async function exec(frames, fn, src, args, isAsync, timeoutMs) {
    const doc = ctxDoc(frames);
    let f = fn;
    if (frames.length) f = new doc.defaultView.Function(src);
    const a = deser(args || []);
    let p;
    if (isAsync) {
      p = new Promise((resolve, reject) => {
        a.push(resolve);
        try { f.apply(null, a); } catch (e) { reject(e); }
      });
    } else {
      p = new Promise((resolve, reject) => {
        try { resolve(f.apply(null, a)); } catch (e) { reject(e); }
      });
    }
    if (timeoutMs !== null && timeoutMs !== undefined) {
      let timer;
      const late = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Fail('script timeout', 'the script did not finish within ' + timeoutMs + ' ms')), timeoutMs);
      });
      try { p = await Promise.race([p, late]); } finally { clearTimeout(timer); }
      return ser(p, new Set());
    }
    return ser(await p, new Set());
  }

  // Every call from the server goes through run(): {ok, value} or {error, message}.
  async function run(thunk) {
    try {
      return { ok: true, value: await thunk() };
    } catch (e) {
      if (e instanceof Fail) return { error: e.code, message: e.message };
      const msg = e && (e.stack || e.message) ? String(e.stack || e.message) : String(e);
      return { error: 'javascript error', message: msg };
    }
  }

  window.__pneumaticWd = { run, find, active, shadow, attribute, property, css, elementText, tag, rect, enabled, selected, displayed, role, label, optionClick, keysTarget, focusForKeys, clearable, clear, center, isFrame, frameAt, source, exec, need };
  return true;
})()
