// Page-side helpers for pneumatic. Installed once per document as window.__pneumatic.
// Kept in one file so it can be syntax-checked with `node --check`.
(() => {
  if (window.__pneumatic && window.__pneumatic.v === '__PNEUMATIC_V__') return window.__pneumatic;

  const refs = new Map(); // "e12" -> WeakRef(element)
  let nextRef = 1;

  // One animation frame, or 100 ms when the page is not painting: a hidden or background
  // window (a WebKitGTK window under Xvfb, an opener behind its pop-up) stops
  // requestAnimationFrame, and a check must never wait on it forever.
  function nextFrame() {
    return new Promise(r => {
      let done = false;
      const go = () => { if (!done) { done = true; r(); } };
      if (typeof requestAnimationFrame === 'function') requestAnimationFrame(go);
      setTimeout(go, 100);
    });
  }

  // ---- frames and shadow DOM ----
  // Elements in same-origin iframes and open shadow roots are reached from here: the helpers
  // below work on any document, and positions are turned into top-level viewport coordinates.
  function styleOf(el) { return ((el.ownerDocument && el.ownerDocument.defaultView) || window).getComputedStyle(el); }
  // Every open shadow host under root (a document, element or shadow root), nested ones too.
  function shadowHosts(root) {
    const hosts = [];
    const visit = r => { for (const el of r.querySelectorAll('*')) if (el.shadowRoot) { hosts.push(el); visit(el.shadowRoot); } };
    visit(root);
    return hosts;
  }
  // root.querySelectorAll(css), also inside open shadow roots (as Playwright's CSS engine).
  function deepQuery(root, css) {
    const out = Array.from(root.querySelectorAll(css));
    const hosts = shadowHosts(root);
    if (root.shadowRoot) hosts.unshift(root);
    if (!hosts.length) return out;
    const seen = new Set(out);
    for (const h of hosts) for (const el of h.shadowRoot.querySelectorAll(css)) if (!seen.has(el)) { seen.add(el); out.push(el); }
    return out;
  }
  // Is el root itself or inside it, crossing shadow boundaries (not frames)?
  function deepContains(root, el) {
    for (let n = el; n; n = n.parentNode || n.host) if (n === root) return true;
    return false;
  }
  // The element at a point, looking inside open shadow roots.
  function deepElementFromPoint(doc, x, y) {
    let e = doc.elementFromPoint(x, y);
    while (e && e.shadowRoot) {
      const inner = e.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === e) break;
      e = inner;
    }
    return e;
  }
  // The iframes an element sits in, outermost first (empty in the top document).
  function frameChain(el) {
    const out = [];
    let w = el.ownerDocument && el.ownerDocument.defaultView;
    while (w && w !== window && w.frameElement) { out.unshift(w.frameElement); w = w.frameElement.ownerDocument.defaultView; }
    return out;
  }
  // Where the element's own viewport starts, in top-level viewport coordinates.
  function frameOffset(el) {
    let x = 0, y = 0;
    for (const f of frameChain(el)) {
      const r = f.getBoundingClientRect(), cs = styleOf(f);
      x += r.x + f.clientLeft + parseFloat(cs.paddingLeft || 0);
      y += r.y + f.clientTop + parseFloat(cs.paddingTop || 0);
    }
    return { x, y };
  }
  // A frame's document, or why it can't be searched.
  function enterFrame(f) {
    if (!f || !/^(IFRAME|FRAME)$/.test(f.tagName)) throw new Error('enter-frame needs an <iframe> before it, got ' + (f ? f.tagName.toLowerCase() : 'nothing'));
    let d = null;
    try { d = f.contentDocument; } catch (e) { d = null; }
    // The driver catches this marker and goes on in the frame's own context (src/frames.rs).
    if (!d) throw new Error(CROSS + ': the frame ' + (f.id ? '#' + f.id : f.src || '') + ' is from another origin; the driver searches it (Tab actions and assertions), page scripts cannot');
    return d;
  }
  const CROSS = 'pneumatic:cross-origin-frame';

  // ---- cross-origin frames (driven from src/frames.rs) ----
  // Walk a chain up to its first enter-frame into a frame from another origin. Returns
  // {cross: false} when the whole chain can be searched here, else {cross: true, prefix, rest}:
  // prefix finds the iframe in this document, rest is searched in the frame's own context.
  // The iframe is kept for hopElement(). scroll: bring the iframe into view; focus: focus it
  // (and the frames around it) so keys typed later reach the frame.
  let hopEl = null;
  function crossHop(selector, scroll, focus) {
    hopEl = null;
    const parts = splitChain(selector);
    for (let i = 0; i < parts.length; i++) {
      if (parts[i] !== 'enter-frame' || i === 0) continue;
      const before = parts.slice(0, i).join(' >> ');
      const f = queryAll(before)[0];
      if (!f || !/^(IFRAME|FRAME)$/.test(f.tagName)) return { cross: false };
      let d = null;
      try { d = f.contentDocument; } catch (e) { d = null; }
      if (d) continue;
      if (scroll) {
        for (const g of frameChain(f)) g.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
        f.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      }
      if (focus) { for (const g of frameChain(f)) g.focus(); f.focus(); }
      hopEl = f;
      return { cross: true, prefix: before, rest: parts.slice(i + 1).join(' >> ') };
    }
    return { cross: false };
  }
  function hopElement() { return hopEl; }
  // A point (x, y) in the viewport of the frame `prefix` finds, in this document's top-level
  // viewport: {ok, x, y, dx, dy}. hit: the point must land on that frame (nothing covers it).
  function frameBox(prefix, x, y, hit) {
    const f = queryAll(prefix)[0];
    if (!f) return { ok: false, reason: 'the frame is gone' };
    const r = f.getBoundingClientRect(), cs = styleOf(f), off = frameOffset(f);
    const dx = off.x + r.x + f.clientLeft + parseFloat(cs.paddingLeft || 0);
    const dy = off.y + r.y + f.clientTop + parseFloat(cs.paddingTop || 0);
    const out = { ok: true, x: x + dx, y: y + dy, dx, dy };
    if (hit) {
      const chain = frameChain(f);
      const outer = chain.length ? chain[0] : f;
      const topHit = deepElementFromPoint(document, out.x, out.y);
      if (topHit !== outer) {
        return { ok: false, reason: 'another element covers the frame the element is in: ' + (topHit ? topHit.tagName.toLowerCase() + (topHit.id ? '#' + topHit.id : '') : 'nothing') };
      }
    }
    return out;
  }
  function docOf(n) { return n.nodeType === 9 ? n : (n.ownerDocument || document); }

  function isVisible(el) {
    if (!el || !el.isConnected) return false;
    const style = styleOf(el);
    if (style.visibility === 'hidden' || style.visibility === 'collapse') return false;
    if (style.display === 'none') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }

  function isEnabled(el) {
    if (el.disabled) return false;
    if (el.closest('fieldset[disabled]')) return false;
    if (el.getAttribute('aria-disabled') === 'true') return false;
    return true;
  }

  function isEditable(el) {
    if (!isEnabled(el)) return false;
    if (el.readOnly) return false;
    if (el.isContentEditable) return true;
    const tag = el.tagName;
    if (tag === 'TEXTAREA' || tag === 'SELECT') return true;
    if (tag === 'INPUT') {
      const t = (el.type || 'text').toLowerCase();
      return !['button', 'submit', 'reset', 'checkbox', 'radio', 'file', 'image', 'hidden', 'range', 'color'].includes(t);
    }
    return false;
  }

  function normalize(s) { return (s || '').replace(/\s+/g, ' ').trim(); }

  // Text matcher for locators: "Save" (case-insensitive contains), "\"Save\"" (exact, quotes
  // escaped as \"), or "/sa+ve/i" (regular expression).
  function matcher(raw) {
    let want = (raw || '').trim();
    if (want.length >= 2 && want.startsWith('"') && want.endsWith('"')) {
      const exact = normalize(want.slice(1, -1).replace(/\\(["\\])/g, '$1'));
      return s => normalize(s) === exact;
    }
    const re = /^\/(.*)\/([a-z]*)$/.exec(want);
    if (re) { const r = new RegExp(re[1], re[2]); return s => r.test(normalize(s)); }
    want = normalize(want).toLowerCase();
    return s => normalize(s).toLowerCase().includes(want);
  }

  // Accessible label text for label= (aria-label, aria-labelledby, <label>); not placeholder.
  function labelText(el) {
    const out = [];
    const al = el.getAttribute('aria-label');
    if (al) out.push(al);
    const lb = el.getAttribute('aria-labelledby');
    if (lb) out.push(lb.split(/\s+/).map(id => byId(el, id)).filter(Boolean).map(n => n.textContent).join(' '));
    if (el.labels && el.labels.length) out.push(labelOf(el));
    return out.map(normalize).filter(Boolean);
  }

  // aria-labelledby ids resolve in the element's own tree (shadow root or document)
  function byId(el, id) {
    const root = el.getRootNode ? el.getRootNode() : document;
    return (root.getElementById ? root.getElementById(id) : null) || docOf(el).getElementById(id);
  }

  // Every element under root (default: the page body), inside open shadow roots too, in
  // document order with a host's shadow content right after the host.
  function allElements(root) {
    const doc = root ? docOf(root) : document;
    const start = !root || root.nodeType === 9 ? (doc.body || doc.documentElement) : root;
    const out = [];
    const visit = r => { for (const el of r.querySelectorAll('*')) { out.push(el); if (el.shadowRoot) visit(el.shadowRoot); } };
    if (start) visit(start);
    return out;
  }

  // ---- ARIA states, as Playwright's getByRole options and aria snapshots read them ----
  // Roles that have each state (WAI-ARIA 1.2); asking a role for a state it cannot have is an
  // error, as in Playwright, so a typo does not silently match nothing.
  const CHECKED_ROLES = ['checkbox', 'menuitemcheckbox', 'option', 'radio', 'switch', 'menuitemradio', 'treeitem'];
  const PRESSED_ROLES = ['button'];
  const SELECTED_ROLES = ['gridcell', 'option', 'row', 'tab', 'columnheader', 'rowheader', 'treeitem'];
  // true, false or 'mixed'; null when the element has no checked state
  function ariaChecked(el, role) {
    role = role || roleOf(el);
    if (el.tagName === 'INPUT' && ['checkbox', 'radio'].includes((el.type || '').toLowerCase())) {
      if (el.type.toLowerCase() === 'checkbox' && el.indeterminate) return 'mixed';
      return !!el.checked;
    }
    if (!CHECKED_ROLES.includes(role)) return null;
    const a = (el.getAttribute('aria-checked') || '').toLowerCase();
    if (a === 'true') return true;
    if (a === 'mixed') return 'mixed';
    return false;
  }
  function ariaPressed(el, role) {
    role = role || roleOf(el);
    if (!PRESSED_ROLES.includes(role)) return null;
    const a = (el.getAttribute('aria-pressed') || '').toLowerCase();
    if (a === 'true') return true;
    if (a === 'mixed') return 'mixed';
    return false;
  }
  // null when the element does not expand (no aria-expanded); <summary> follows its <details>
  function ariaExpanded(el) {
    const a = (el.getAttribute('aria-expanded') || '').toLowerCase();
    if (a === 'true') return true;
    if (a === 'false') return false;
    if (el.tagName === 'SUMMARY' && el.parentElement && el.parentElement.tagName === 'DETAILS') return !!el.parentElement.open;
    return null;
  }
  function ariaSelected(el, role) {
    role = role || roleOf(el);
    if (el.tagName === 'OPTION') return !!el.selected;
    if (!SELECTED_ROLES.includes(role)) return null;
    return (el.getAttribute('aria-selected') || '').toLowerCase() === 'true';
  }
  // native disabled (also from a disabled <fieldset> or <optgroup>), or aria-disabled on the
  // element or an ancestor
  function ariaDisabled(el) {
    if (el.disabled === true) return true;
    if (['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'OPTION', 'OPTGROUP'].includes(el.tagName)) {
      const fs = el.closest('fieldset[disabled]');
      if (fs) {
        // the first <legend>'s contents stay enabled
        const legend = Array.from(fs.children).find(c => c.tagName === 'LEGEND');
        if (!legend || !legend.contains(el)) return true;
      }
      if (el.tagName === 'OPTION' && el.closest('optgroup[disabled]')) return true;
    }
    return !!el.closest('[aria-disabled="true"]');
  }
  // [checked], [checked=true|false|mixed]... -> true | false | 'mixed'
  function stateValue(k, v) {
    if (v === undefined) return true;
    const s = v.trim().replace(/^"(.*)"$/, '$1').toLowerCase();
    if (s === 'true' || s === '') return true;
    if (s === 'false') return false;
    if (s === 'mixed' && (k === 'checked' || k === 'pressed')) return 'mixed';
    throw new Error('role option ' + k + ' takes true or false' + (k === 'checked' || k === 'pressed' ? ' or mixed' : '') + ', not ' + v);
  }

  // role=button[name="Save"][exact][level=2][pressed][checked=mixed][expanded=false][selected][disabled]:
  // implicit or explicit ARIA role, accessible name and ARIA states (Playwright's getByRole options).
  function byRole(spec, root) {
    const m = /^([a-zA-Z-]+)((?:\[(?:"(?:[^"\\]|\\.)*"|\\.|[^\]"\\])*\])*)$/.exec(spec.trim());
    if (!m) throw new Error('role selector looks like role=button[name="Save"]');
    const role = m[1].toLowerCase();
    let name = null, exact = false, level = null, includeHidden = false;
    const states = {};
    const attrRe = /\[\s*([a-z-]+)\s*(?:=\s*("(?:[^"\\]|\\.)*"|\/(?:[^\/\\]|\\.)*\/[a-z]*|[^\]]*))?\s*\]/gi;
    let a;
    while ((a = attrRe.exec(m[2]))) {
      const k = a[1].toLowerCase(), v = a[2];
      if (k === 'name') name = v === undefined ? '' : v.trim();
      else if (k === 'exact') exact = true;
      else if (k === 'level') level = parseInt(v, 10);
      else if (k === 'include-hidden') includeHidden = true;
      else if (['checked', 'pressed', 'expanded', 'selected', 'disabled'].includes(k)) states[k] = stateValue(k, v);
      else throw new Error('unknown role option ' + k);
    }
    const only = (k, roles) => {
      if (k in states && !roles.includes(role)) throw new Error('"' + k + '" is only supported for roles ' + roles.join(', ') + ', not ' + role);
    };
    only('checked', CHECKED_ROLES);
    only('pressed', PRESSED_ROLES);
    only('selected', SELECTED_ROLES);
    if (name !== null && exact && !name.startsWith('"') && !name.startsWith('/')) name = '"' + name + '"';
    const test = name === null ? null : matcher(name);
    return allElements(root).filter(el => {
      if (roleOf(el) !== role) return false;
      if (!includeHidden && (el.closest('[aria-hidden="true"]') || !isVisible(el))) return false;
      if (level !== null) {
        const lv = el.getAttribute('aria-level') || (/^H([1-6])$/.exec(el.tagName) || [])[1];
        if (parseInt(lv, 10) !== level) return false;
      }
      if ('checked' in states && ariaChecked(el, role) !== states.checked) return false;
      if ('pressed' in states && ariaPressed(el, role) !== states.pressed) return false;
      // an element that does not expand is neither expanded nor collapsed, as in Playwright
      if ('expanded' in states && ariaExpanded(el) !== states.expanded) return false;
      if ('selected' in states && ariaSelected(el, role) !== states.selected) return false;
      if ('disabled' in states && ariaDisabled(el) !== states.disabled) return false;
      return !test || test(nameOf(el, role) || '');
    });
  }

  function byLabel(raw, root) {
    const test = matcher(raw);
    return allElements(root).filter(el => labelText(el).some(test));
  }

  function byAttr(attrs, raw, root) {
    const test = matcher(raw);
    return allElements(root).filter(el => attrs.some(a => el.hasAttribute(a) && test(el.getAttribute(a))));
  }

  // Split "a >> b" on top-level >> (not inside quotes, brackets or /regex/).
  function splitChain(sel) {
    const parts = [];
    let cur = '', q = null, depth = 0;
    for (let i = 0; i < sel.length; i++) {
      const c = sel[i];
      if (q) {
        cur += c;
        if (c === '\\' && i + 1 < sel.length) { cur += sel[++i]; continue; }
        if (c === q) q = null;
        continue;
      }
      if (c === '"' || c === "'") { q = c; cur += c; continue; }
      if (c === '[' || c === '(') depth++;
      if (c === ']' || c === ')') depth = Math.max(0, depth - 1);
      if (depth === 0 && c === '>' && sel[i + 1] === '>') { parts.push(cur.trim()); cur = ''; i++; continue; }
      cur += c;
    }
    parts.push(cur.trim());
    return parts.filter(s => s.length);
  }

  const ENGINES = ['role=', 'label=', 'placeholder=', 'testid=', 'alt=', 'title=', 'ref=', 'xpath=', 'text=', 'ocr=', '//'];
  function isCss(s) { return !ENGINES.some(e => s.startsWith(e)); }
  function textOf(el) { return el.innerText !== undefined ? el.innerText : el.textContent; }

  // Chained selectors, like Playwright: "#form >> role=button[name=Save]" searches inside the
  // first part's matches; "nth=0" / "nth=-1" pick one match; "has-text=Paid" keeps matches whose
  // text contains Paid; "visible=true" keeps visible ones; "#pay >> enter-frame >> #card"
  // searches inside the iframe #pay (one from another origin through the driver, see crossHop). CSS and the other engines look inside open
  // shadow roots.
  function queryAll(selector) {
    const parts = splitChain(selector);
    if (parts.length <= 1) return queryBase(selector.trim());
    let cur = null;
    for (const s of parts) {
      let m;
      if ((m = /^nth=(-?\d+)$/.exec(s))) {
        const arr = cur || [];
        const i = parseInt(m[1], 10);
        const el = i < 0 ? arr[arr.length + i] : arr[i];
        cur = el ? [el] : [];
      } else if (s.startsWith('has-text=')) {
        const test = matcher(s.slice(9));
        cur = (cur || []).filter(e => test(textOf(e)));
      } else if (s === 'visible=true' || s === 'visible=false') {
        const want = s === 'visible=true';
        cur = (cur || []).filter(e => isVisible(e) === want);
      } else if (s === 'enter-frame') {
        if (cur === null) throw new Error('enter-frame must follow the iframe selector, as in "#pay >> enter-frame >> #card"');
        cur = cur.slice(0, 1).map(enterFrame);
      } else if (cur === null) {
        cur = queryBase(s);
      } else if (isCss(s)) {
        const seen = new Set();
        cur = cur.flatMap(r => deepQuery(r, s)).filter(e => !seen.has(e) && seen.add(e));
      } else {
        const roots = cur;
        const docs = Array.from(new Set(roots.map(docOf)));
        cur = docs.flatMap(d => queryBase(s, d)).filter(el => roots.some(r => r !== el && deepContains(r, el)));
      }
    }
    return cur || [];
  }

  // Selector forms: CSS (default), "text=Save" (case-insensitive contains, smallest visible
  // match), "text=\"Save\"" (exact), "xpath=//button", "ref=e12" (from snapshot()),
  // "role=button[name=\"Search\"]", "label=Email", "placeholder=Email", "testid=search-button".
  function queryBase(selector, root) {
    const doc = root ? docOf(root) : document;
    // "ocr=" is text read off the screen by the driver: there is no element to find here
    if (selector.startsWith('ocr=')) throw new Error('"' + selector + '" is text read off the screen, with no element behind it: ocr= works with click, hover, drag, wait_for and expect, not with this action');
    if (selector.startsWith('role=')) return byRole(selector.slice(5), root);
    if (selector.startsWith('label=')) return byLabel(selector.slice(6), root);
    if (selector.startsWith('placeholder=')) return byAttr(['placeholder'], selector.slice(12), root);
    if (selector.startsWith('testid=')) return byAttr(['data-testid', 'data-test-id', 'data-test'], selector.slice(7), root);
    if (selector.startsWith('alt=')) return byAttr(['alt'], selector.slice(4), root);
    if (selector.startsWith('title=')) return byAttr(['title'], selector.slice(6), root);
    if (selector.startsWith('ref=')) {
      const w = refs.get(selector.slice(4));
      const el = w && w.deref();
      return el && el.isConnected ? [el] : [];
    }
    if (selector.startsWith('xpath=') || selector.startsWith('//')) {
      const xp = selector.startsWith('xpath=') ? selector.slice(6) : selector;
      const res = doc.evaluate(xp, doc, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
      const out = [];
      for (let i = 0; i < res.snapshotLength; i++) {
        const n = res.snapshotItem(i);
        if (n.nodeType === 1) out.push(n);
      }
      return out;
    }
    if (selector.startsWith('text=')) {
      let want = selector.slice(5);
      let exact = false;
      if (want.length >= 2 && want.startsWith('"') && want.endsWith('"')) { want = want.slice(1, -1); exact = true; }
      want = normalize(want);
      const lower = want.toLowerCase();
      const matches = [];
      const top = doc.body || doc.documentElement;
      for (const el of top ? [top].concat(allElements(doc)) : []) {
        if (el.tagName === 'SCRIPT' || el.tagName === 'STYLE') continue;
        const txt = normalize(el.innerText !== undefined ? el.innerText : el.textContent);
        const val = el.tagName === 'INPUT' && ['button', 'submit', 'reset'].includes((el.type || '').toLowerCase()) ? normalize(el.value) : '';
        const ok = exact ? (txt === want || val === want) : (txt.toLowerCase().includes(lower) || val.toLowerCase().includes(lower));
        if (ok) matches.push(el);
      }
      // keep the deepest matches (drop ancestors of other matches)
      return matches.filter(m => !matches.some(o => o !== m && deepContains(m, o)));
    }
    return deepQuery(doc, selector);
  }

  // Playwright-style actionability check. Returns {ok, reason, x, y, box} where x/y is the
  // viewport point to act on: the center, or `pos` ({x, y} from the element's top-left corner)
  // when given. state: attached | visible | hidden | detached | enabled | editable | stable (measured,
  // no hit test) | stable-click
  async function check(selector, state, scroll, pos) {
    let els;
    try { els = queryAll(selector); } catch (e) { return { ok: false, fatal: true, reason: 'bad selector: ' + e.message }; }
    const el = els.find(isVisible) || els[0];
    if (state === 'detached') return { ok: !el, reason: el ? 'still attached' : '', count: els.length };
    if (state === 'hidden') return { ok: !el || !isVisible(el), reason: 'still visible', count: els.length };
    if (!el) return { ok: false, reason: 'no element matches', count: 0 };
    if (state === 'attached') return { ok: true, count: els.length };
    if (!isVisible(el)) return { ok: false, reason: 'element is not visible', count: els.length };
    if (state === 'visible') return { ok: true, count: els.length };
    if (!isEnabled(el)) return { ok: false, reason: 'element is disabled', count: els.length };
    if (state === 'enabled') return { ok: true, count: els.length };
    if (state === 'editable' && !isEditable(el)) return { ok: false, reason: 'element is not editable', count: els.length };
    if (scroll) {
      for (const f of frameChain(el)) f.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    }
    // stable: same box across two animation frames. Only pointer actions wait for it (as in
    // Playwright): typing needs the element visible, enabled and editable, not still, and two
    // frames are 33 ms in the headless shell.
    const a = el.getBoundingClientRect();
    if (state === 'stable' || state === 'stable-click') {
      await nextFrame(); await nextFrame();
    }
    const b = el.getBoundingClientRect();
    if (a.x !== b.x || a.y !== b.y || a.width !== b.width || a.height !== b.height) {
      return { ok: false, reason: 'element is moving (animating)', count: els.length };
    }
    // lx/ly in the element's own viewport; x/y in the top-level one (frames add their offset)
    const lx = pos ? b.x + pos.x : b.x + b.width / 2;
    const ly = pos ? b.y + pos.y : b.y + b.height / 2;
    const off = frameOffset(el);
    const x = lx + off.x, y = ly + off.y;
    const box = { x: b.x + off.x, y: b.y + off.y, width: b.width, height: b.height };
    if (state === 'stable-click') {
      // receives events: whatever is at the point must be the element or inside it (and, for an
      // element in a frame, the top-level point must land on that frame)
      const chain = frameChain(el);
      if (chain.length) {
        const topHit = deepElementFromPoint(document, x, y);
        if (topHit !== chain[0]) {
          return { ok: false, reason: 'another element covers the frame the element is in: ' + (topHit ? topHit.tagName.toLowerCase() + (topHit.id ? '#' + topHit.id : '') : 'nothing'), count: els.length };
        }
      }
      const hit = deepElementFromPoint(el.ownerDocument, lx, ly);
      if (!hit || !(hit === el || deepContains(el, hit) || (hit.closest('label') && hit.closest('label').control === el))) {
        const desc = hit ? hit.tagName.toLowerCase() + (hit.id ? '#' + hit.id : '') + (hit.className && typeof hit.className === 'string' ? '.' + hit.className.trim().split(/\s+/).join('.') : '') : 'nothing';
        const where = pos ? ' at (' + Math.round(pos.x) + ', ' + Math.round(pos.y) + ') in the element' : '';
        return { ok: false, reason: 'another element would receive the click' + where + ': ' + desc, count: els.length };
      }
    }
    return { ok: true, x, y, box, count: els.length };
  }

  // HTML5 drag and drop: was a drag started since armDrag()? The driver asks after each mouse
  // move with the left button down, and only then waits for the browser's intercepted drag.
  function armDrag() {
    window.__pneumaticDragStarted = false;
    if (!window.__pneumaticDragArmed) {
      window.__pneumaticDragArmed = true;
      window.addEventListener('dragstart', () => { window.__pneumaticDragStarted = true; }, true);
    }
    return true;
  }
  function dragStarted() { return window.__pneumaticDragStarted === true; }

  function first(selector) {
    const els = queryAll(selector);
    return els.find(isVisible) || els[0] || null;
  }

  function focusAndClear(selector) {
    const el = first(selector);
    if (!el) return false;
    // keys go to the focused frame: focus each frame on the way in first
    for (const f of frameChain(el)) f.focus();
    el.focus();
    if (el.isContentEditable) {
      const range = docOf(el).createRange();
      range.selectNodeContents(el);
      const sel = docOf(el).defaultView.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
    } else if ('select' in el) {
      el.select();
    }
    return true;
  }

  function fireChange(selector) {
    const el = first(selector);
    if (!el) return false;
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }

  function selectOption(selector, values) {
    const el = first(selector);
    if (!el || el.tagName !== 'SELECT') return { ok: false, reason: 'not a <select>' };
    const want = new Set(values);
    let found = 0;
    for (const o of el.options) {
      const hit = want.has(o.value) || want.has(normalize(o.label)) || want.has(normalize(o.text));
      o.selected = hit;
      if (hit) found++;
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { ok: found > 0, reason: found ? '' : 'no option matched' };
  }

  // ---- accessibility-style snapshot with refs (like Playwright MCP's browser_snapshot) ----
  const IMPLICIT = {
    A: el => el.hasAttribute('href') ? 'link' : null,
    BUTTON: () => 'button', SELECT: el => el.multiple ? 'listbox' : 'combobox', TEXTAREA: () => 'textbox',
    H1: () => 'heading', H2: () => 'heading', H3: () => 'heading', H4: () => 'heading', H5: () => 'heading', H6: () => 'heading',
    IMG: el => el.getAttribute('alt') === '' ? null : 'img', NAV: () => 'navigation', MAIN: () => 'main',
    HEADER: () => 'banner', FOOTER: () => 'contentinfo', ASIDE: () => 'complementary', FORM: () => 'form',
    TABLE: () => 'table', TR: () => 'row', TH: () => 'columnheader', TD: () => 'cell', UL: () => 'list', OL: () => 'list',
    LI: () => 'listitem', DIALOG: () => 'dialog', LABEL: () => null, OPTION: () => 'option', SUMMARY: () => 'button',
    INPUT: el => {
      const t = (el.type || 'text').toLowerCase();
      if (t === 'hidden') return null;
      if (['button', 'submit', 'reset', 'image'].includes(t)) return 'button';
      if (t === 'checkbox') return 'checkbox';
      if (t === 'radio') return 'radio';
      if (t === 'range') return 'slider';
      if (t === 'number') return 'spinbutton';
      if (t === 'search') return 'searchbox';
      return 'textbox';
    },
  };
  const INTERACTIVE = new Set(['link', 'button', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox', 'listbox',
    'option', 'slider', 'spinbutton', 'switch', 'tab', 'menuitem', 'treeitem']);

  function roleOf(el) {
    const r = el.getAttribute('role');
    if (r) return r.split(/\s+/)[0];
    const f = IMPLICIT[el.tagName];
    return f ? f(el) : null;
  }

  function nameOf(el, role) {
    const al = el.getAttribute('aria-label');
    if (al) return normalize(al);
    const lb = el.getAttribute('aria-labelledby');
    if (lb) {
      const t = lb.split(/\s+/).map(id => byId(el, id)).filter(Boolean).map(n => n.textContent).join(' ');
      if (normalize(t)) return normalize(t);
    }
    if (el.labels && el.labels.length) return normalize(Array.from(el.labels).map(l => l.textContent).join(' '));
    if (el.tagName === 'IMG') return normalize(el.getAttribute('alt') || el.title);
    if (el.tagName === 'INPUT' && ['button', 'submit', 'reset'].includes((el.type || '').toLowerCase())) return normalize(el.value);
    if (['textbox', 'searchbox', 'combobox', 'spinbutton'].includes(role)) return normalize(el.getAttribute('placeholder') || el.title);
    if (['link', 'button', 'heading', 'option', 'cell', 'columnheader', 'listitem', 'tab', 'menuitem', 'checkbox', 'radio'].includes(role)) {
      return normalize(el.innerText || el.textContent).slice(0, 100);
    }
    return normalize(el.title);
  }

  // A field's value for an outline, which ends up in traces and in an agent's transcript: of a
  // password only its length.
  function shownValue(el, quote) {
    const v = String(el.value);
    return isSecret(el, '') ? '(' + v.length + ' characters)' : quote(v.slice(0, 100));
  }

  function snapshot(maxLines) {
    refs.clear();
    nextRef = 1;
    const lines = [];
    const q = s => JSON.stringify(s);
    function walk(node, depth) {
      if (lines.length >= maxLines) return;
      for (const child of node.childNodes) {
        if (lines.length >= maxLines) return;
        if (child.nodeType === 3) {
          const t = normalize(child.textContent);
          if (t && node.nodeType === 1 && !roleOf(node)) lines.push('  '.repeat(depth) + '- text: ' + q(t.slice(0, 200)));
          continue;
        }
        if (child.nodeType !== 1) continue;
        const el = child;
        if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'svg', 'SVG'].includes(el.tagName)) continue;
        if (el.getAttribute('aria-hidden') === 'true') continue;
        if (!isVisible(el) && el.tagName !== 'OPTION') {
          // display:contents and zero-size wrappers can still hold visible children
          if (styleOf(el).display !== 'contents' && el.getClientRects().length === 0) continue;
        }
        if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
          let d = null;
          try { d = el.contentDocument; } catch (e) { d = null; }
          const label = el.title || el.name || el.id || '';
          if (!d || !d.body) {
            // its content is not in the outline, but selectors reach it through the driver
            let how = '';
            try { how = '; selectors reach it: ' + bestSelector(el) + ' >> enter-frame >> ...'; } catch (e) { how = ''; }
            lines.push('  '.repeat(depth) + '- iframe' + (label ? ' ' + q(label) : '') + ' (another origin: not shown' + how + ')');
            continue;
          }
          lines.push('  '.repeat(depth) + '- iframe' + (label ? ' ' + q(label) : ''));
          walk(d.body, depth + 1);
          continue;
        }
        if (el.shadowRoot) walk(el.shadowRoot, depth);
        const role = roleOf(el);
        if (!role) { walk(el, depth); continue; }
        const name = nameOf(el, role);
        let line = '  '.repeat(depth) + '- ' + role + (name ? ' ' + q(name) : '');
        if (role === 'heading') line += ' [level=' + (el.getAttribute('aria-level') || el.tagName.slice(1)) + ']';
        if (el.checked) line += ' [checked]';
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') line += ' [disabled]';
        if (el.getAttribute('aria-expanded')) line += ' [expanded=' + el.getAttribute('aria-expanded') + ']';
        if (['textbox', 'searchbox', 'spinbutton', 'combobox'].includes(role) && el.value) line += ' [value=' + shownValue(el, q) + ']';
        if (INTERACTIVE.has(role) || role === 'heading' || role === 'dialog' || role === 'cell' || role === 'row') {
          const id = 'e' + (nextRef++);
          refs.set(id, new WeakRef(el));
          line += ' [ref=' + id + ']';
        }
        lines.push(line);
        // leaf-like roles: their text is already the name
        if (['link', 'button', 'heading', 'option', 'textbox', 'searchbox', 'img', 'checkbox', 'radio'].includes(role)) continue;
        walk(el, depth + 1);
      }
    }
    walk(document.body || document.documentElement, 0);
    if (lines.length >= maxLines) lines.push('- (snapshot truncated at ' + maxLines + ' lines)');
    return '- page: ' + q(document.title) + '\n- url: ' + q(location.href) + '\n' + lines.join('\n');
  }

  // ---- accessibility tree for aria snapshots (Playwright's toMatchAriaSnapshot) ----
  // The first match of selector and what is under it, as nodes {role, name, states...,
  // children: [node | "text"]}. Elements with no role (div, span, p...) are see-through: their
  // children join the parent's. Hidden and aria-hidden content is left out. The driver renders
  // and compares the tree (src/aria.rs).
  const TRANSPARENT_ROLES = new Set(['generic', 'presentation', 'none']);
  const VALUE_ROLES = new Set(['textbox', 'searchbox', 'combobox', 'spinbutton', 'slider']);
  function ariaTree(selector) {
    const els = queryAll(selector);
    if (!els.length) return { count: 0, nodes: [] };
    const out = [];
    ariaVisit(els[0], out);
    return { count: els.length, nodes: ariaMerge(out) };
  }
  function ariaMerge(list) {
    const out = [];
    for (const c of list) {
      if (typeof c === 'string') {
        const t = normalize(c);
        if (!t) continue;
        if (typeof out[out.length - 1] === 'string') out[out.length - 1] += ' ' + t;
        else out.push(t);
      } else out.push(c);
    }
    return out;
  }
  function ariaKids(node, out) {
    if (node.shadowRoot) { for (const c of node.shadowRoot.childNodes) ariaVisit(c, out); return; }
    if (node.tagName === 'SLOT') {
      const assigned = node.assignedNodes ? node.assignedNodes({ flatten: true }) : [];
      for (const c of assigned.length ? assigned : node.childNodes) ariaVisit(c, out);
      return;
    }
    for (const c of node.childNodes) ariaVisit(c, out);
  }
  function ariaVisit(n, out) {
    if (n.nodeType === 3) { out.push(n.textContent); return; }
    if (n.nodeType !== 1) return;
    const el = n;
    if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'TITLE', 'META', 'LINK'].includes(el.tagName)) return;
    if (el.getAttribute('aria-hidden') === 'true') return;
    if (!['OPTION', 'OPTGROUP', 'SLOT'].includes(el.tagName) && !isVisible(el)) {
      // display:contents and zero-size wrappers can still hold visible children
      const st = styleOf(el);
      if (st.display === 'none' || st.visibility === 'hidden' || (st.display !== 'contents' && el.getClientRects().length === 0)) return;
    }
    if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
      let d = null;
      try { d = el.contentDocument; } catch (e) { d = null; }
      const node = { role: 'iframe', name: normalize(el.title || el.name || ''), children: [] };
      if (d && d.body) ariaKids(d.body, node.children);
      node.children = ariaMerge(node.children);
      out.push(node);
      return;
    }
    const role = roleOf(el);
    if (!role || TRANSPARENT_ROLES.has(role)) {
      // block elements separate their words from the neighbours'
      out.push(' ');
      ariaKids(el, out);
      out.push(' ');
      return;
    }
    // a list item is named by its author only (WAI-ARIA), not by its text
    const authorNamed = el.hasAttribute('aria-label') || el.hasAttribute('aria-labelledby');
    const node = { role, name: role === 'listitem' && !authorNamed ? '' : (nameOf(el, role) || '') };
    const lv = el.getAttribute('aria-level') || (role === 'heading' ? (/^H([1-6])$/.exec(el.tagName) || [])[1] : null);
    if (lv && !isNaN(parseInt(lv, 10))) node.level = parseInt(lv, 10);
    // states the element really has: every checkbox is checked or not, but a plain button is
    // not "not pressed" and a table row is not "not selected"
    const checked = ariaChecked(el, role);
    if (checked !== null && (checked !== false || ['checkbox', 'radio', 'switch', 'menuitemcheckbox', 'menuitemradio'].includes(role) || el.hasAttribute('aria-checked'))) node.checked = checked;
    const pressed = ariaPressed(el, role);
    if (pressed !== null && el.hasAttribute('aria-pressed')) node.pressed = pressed;
    const expanded = ariaExpanded(el);
    if (expanded !== null) node.expanded = expanded;
    const selected = ariaSelected(el, role);
    if (selected !== null && (selected || el.tagName === 'OPTION' || role === 'tab' || el.hasAttribute('aria-selected'))) node.selected = selected;
    if (ariaDisabled(el)) node.disabled = true;
    const kids = [];
    if (el.tagName === 'SELECT') {
      for (const o of el.querySelectorAll('option')) ariaVisit(o, kids);
    } else if (VALUE_ROLES.has(role) && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA')) {
      if (el.value) kids.push(isSecret(el, '') ? '(' + el.value.length + ' characters)' : String(el.value));
    } else if (role !== 'img' && el.tagName !== 'INPUT') {
      ariaKids(el, kids);
    }
    node.children = ariaMerge(kids);
    // a name that came from the content: the text child adds nothing
    if (node.children.length === 1 && typeof node.children[0] === 'string' && node.children[0] === node.name) node.children = [];
    out.push(node);
  }

  // ---- passive security facts read from the DOM (no requests are made) ----
  function securityFacts() {
    const pw = Array.from(document.querySelectorAll('input[type=password]')).map(el => ({
      name: el.name || el.id || '',
      autocomplete: (el.getAttribute('autocomplete') || '').toLowerCase(),
      formAutocomplete: el.form ? (el.form.getAttribute('autocomplete') || '').toLowerCase() : '',
      formAction: el.form ? (el.form.getAttribute('action') || '') : '',
      formMethod: el.form ? (el.form.getAttribute('method') || 'get').toLowerCase() : '',
    }));
    const forms = Array.from(document.forms).map(f => ({
      action: f.action || '', method: (f.getAttribute('method') || 'get').toLowerCase(),
    }));
    const metaCsp = Array.from(document.querySelectorAll('meta[http-equiv]'))
      .filter(m => m.httpEquiv.toLowerCase() === 'content-security-policy').map(m => m.content);
    const blankNoOpener = Array.from(document.querySelectorAll('a[target=_blank]'))
      .filter(a => !/noopener|noreferrer/i.test(a.rel || '')).length;
    let storageKeys = [];
    try {
      for (const s of [localStorage, sessionStorage]) for (let i = 0; i < s.length; i++) storageKeys.push(s.key(i));
    } catch (e) { /* storage disabled */ }
    const inlineHandlers = document.querySelectorAll('[onclick],[onload],[onerror],[onmouseover],[onsubmit]').length;
    return { url: location.href, origin: location.origin, isSecureContext: window.isSecureContext, password: pw, forms, metaCsp,
      blankNoOpener, storageKeys, inlineHandlers };
  }

  // ---- shared helpers for the data scans ----
  const SKIP_TAGS = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'svg', 'SVG', 'HEAD']);

  // Short, readable CSS path for reports: "#result > span.dob", "table#activity tr:nth-of-type(4) > td"
  function cssPath(el) {
    const parts = [];
    let n = el;
    while (n && n.nodeType === 1 && parts.length < 5) {
      if (n.id) { parts.unshift('#' + n.id); break; }
      let p = n.tagName.toLowerCase();
      const cls = (typeof n.className === 'string' ? n.className : '').trim().split(/\s+/).filter(Boolean).slice(0, 2);
      if (cls.length) p += '.' + cls.join('.');
      const par = n.parentElement;
      if (par) {
        const same = Array.from(par.children).filter(c => c.tagName === n.tagName);
        if (same.length > 1) p += ':nth-of-type(' + (same.indexOf(n) + 1) + ')';
      }
      parts.unshift(p);
      n = par;
    }
    return parts.join(' > ');
  }

  // Label for a form control or a value element, best effort.
  function labelOf(el) {
    const al = el.getAttribute('aria-label');
    if (al) return normalize(al);
    const lb = el.getAttribute('aria-labelledby');
    if (lb) {
      const t = lb.split(/\s+/).map(id => document.getElementById(id)).filter(Boolean).map(n => n.textContent).join(' ');
      if (normalize(t)) return normalize(t);
    }
    if (el.labels && el.labels.length) {
      // a wrapping <label> also contains the control's own text; drop it
      const t = Array.from(el.labels).map(l => {
        const c = l.cloneNode(true);
        c.querySelectorAll('input,select,textarea').forEach(x => x.remove());
        return c.textContent;
      }).join(' ');
      if (normalize(t)) return normalize(t).replace(/[:*]\s*$/, '');
    }
    return normalize(el.getAttribute('placeholder') || el.getAttribute('title') || el.name || el.id || '');
  }

  function storageItems() {
    const out = [];
    try {
      for (const [area, s] of [['localStorage', localStorage], ['sessionStorage', sessionStorage]]) {
        for (let i = 0; i < s.length; i++) { const k = s.key(i); out.push({ area, key: k, text: String(s.getItem(k) || '').slice(0, 20000) }); }
      }
    } catch (e) { /* storage disabled */ }
    return out;
  }

  // Everything a personal-data scan reads from the DOM: visible text, hidden values, attributes,
  // web storage. Capped so a huge page cannot blow up the result.
  function sensitiveSources(maxChars) {
    maxChars = maxChars || 500000;
    let used = 0;
    const visible = [], hidden = [], attributes = [];
    const take = (arr, o) => { if (used >= maxChars) return; used += o.text.length; arr.push(o); };
    const ATTRS = ['value', 'title', 'alt', 'aria-label', 'placeholder', 'href', 'src', 'content'];
    const all = document.body ? document.body.querySelectorAll('*') : [];
    for (const el of all) {
      if (used >= maxChars) break;
      if (SKIP_TAGS.has(el.tagName) || el.closest('script,style,template')) continue;
      const vis = isVisible(el);
      let own = '';
      for (const c of el.childNodes) if (c.nodeType === 3) own += c.textContent;
      own = normalize(own);
      if (own) {
        if (vis) take(visible, { loc: cssPath(el), text: own.slice(0, 2000) });
        else if (!el.parentElement || isVisible(el.parentElement) || el.parentElement === document.body)
          take(hidden, { loc: cssPath(el), text: normalize(el.textContent).slice(0, 2000) });
      }
      if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'hidden') {
        if (el.value) take(hidden, { loc: cssPath(el) + ' (hidden input' + (el.name ? ' ' + el.name : '') + ')', text: String(el.value).slice(0, 2000) });
        continue;
      }
      if ((el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') && el.value && (el.type || '').toLowerCase() !== 'password') {
        take(vis ? visible : hidden, { loc: cssPath(el) + ' (field ' + (labelOf(el) || '') + ')', text: String(el.value).slice(0, 2000) });
      }
      for (const a of el.attributes) {
        const n = a.name.toLowerCase();
        if (!(n.startsWith('data-') || ATTRS.includes(n)) || !a.value) continue;
        if (n === 'value' && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA')) continue;
        take(attributes, { loc: cssPath(el) + ' [' + n + ']', name: n, text: a.value.slice(0, 2000) });
      }
    }
    return { url: location.href, visible, hidden, attributes, storage: storageItems(), truncated: used >= maxChars };
  }

  // What a person can see: visible text plus field values (for the over-sharing check).
  function pageText() {
    let t = document.body ? (document.body.innerText || document.body.textContent || '') : '';
    for (const el of document.querySelectorAll('input,textarea,select')) {
      if ((el.type || '').toLowerCase() === 'hidden' || !isVisible(el)) continue;
      if (el.tagName === 'SELECT') t += '\n' + Array.from(el.selectedOptions).map(o => o.textContent).join(' ');
      else if ((el.type || '').toLowerCase() !== 'password') t += '\n' + (el.value || '');
    }
    return t;
  }

  // Visible label/value pairs, form fields, headings and tables of the page, as data.
  function inventory(opts) {
    opts = opts || {};
    const maxRows = opts.maxRows || 50;
    const fields = [], pairs = [], tables = [];
    for (const el of document.querySelectorAll('input,select,textarea')) {
      const type = (el.type || el.tagName).toLowerCase();
      if (['hidden', 'submit', 'button', 'reset', 'image'].includes(type) || !isVisible(el)) continue;
      let value;
      if (type === 'password') value = el.value ? '(set)' : '';
      else if (type === 'checkbox' || type === 'radio') value = el.checked ? 'checked' : 'unchecked';
      else if (el.tagName === 'SELECT') value = Array.from(el.selectedOptions).map(o => normalize(o.textContent)).join(', ');
      else value = String(el.value || '');
      fields.push({ label: labelOf(el), kind: type, value, disabled: !!el.disabled, required: !!el.required });
    }
    for (const dl of document.querySelectorAll('dl')) {
      if (!isVisible(dl)) continue;
      let dt = null;
      for (const c of dl.children) {
        if (c.tagName === 'DT') dt = normalize(c.textContent).replace(/:$/, '');
        else if (c.tagName === 'DD' && dt) pairs.push({ label: dt, value: normalize(c.innerText || c.textContent) });
      }
    }
    // "Label: value" in one element, or a label element followed by a value element
    for (const el of document.body ? document.body.querySelectorAll('*') : []) {
      if (SKIP_TAGS.has(el.tagName) || ['DT', 'DD', 'LABEL', 'OPTION', 'TD', 'TH', 'BUTTON', 'A'].includes(el.tagName)) continue;
      if (el.children.length > 0 || !isVisible(el)) continue;
      const t = normalize(el.textContent);
      if (!t || t.length > 200) continue;
      const m = t.match(/^([^:]{1,40}):\s*(.+)$/);
      if (m) { pairs.push({ label: m[1].trim(), value: m[2].trim() }); continue; }
      const lm = t.match(/^([^:]{1,40}):$/);
      if (lm) {
        let sib = el.nextElementSibling;
        if (sib && isVisible(sib)) pairs.push({ label: lm[1].trim(), value: normalize(sib.innerText || sib.textContent) });
      }
    }
    for (const tb of document.querySelectorAll('table')) {
      if (!isVisible(tb)) continue;
      let headers = Array.from(tb.querySelectorAll('thead th')).map(h => normalize(h.textContent));
      const trs = Array.from(tb.querySelectorAll('tbody tr')).length ? Array.from(tb.querySelectorAll('tbody tr')) : Array.from(tb.querySelectorAll('tr'));
      if (!headers.length && trs.length && trs[0].querySelector('th')) headers = Array.from(trs.shift().children).map(h => normalize(h.textContent));
      const rows = trs.slice(0, maxRows).map(tr => Array.from(tr.children).map(td => normalize(td.innerText || td.textContent)));
      tables.push({ name: tb.id || normalize((tb.caption || {}).textContent || '') || cssPath(tb), headers, rows, rowCount: trs.length });
    }
    const headings = Array.from(document.querySelectorAll('h1,h2,h3,h4,[role=heading]')).filter(isVisible).map(h => normalize(h.textContent));
    const buttons = Array.from(document.querySelectorAll('button,[role=button],input[type=submit],input[type=button]')).filter(isVisible)
      .map(b => normalize(b.innerText || b.value || b.getAttribute('aria-label') || ''));
    const links = Array.from(document.querySelectorAll('a[href]')).filter(isVisible).length;
    return { url: location.href, title: document.title, headings, fields, pairs, tables, buttons, links };
  }

  // Describe what a selector matches, and give each match a ref usable with click/type.
  function locate(selector, max) {
    const els = queryAll(selector);
    const items = els.slice(0, max === undefined ? 10 : max).map(el => {
      const ref = 'e' + (nextRef++);
      refs.set(ref, new WeakRef(el));
      const role = roleOf(el) || el.tagName.toLowerCase();
      return { ref, role, name: nameOf(el, role) || normalize(el.innerText || el.value || '').slice(0, 80), visible: isVisible(el), enabled: isEnabled(el) };
    });
    return { count: els.length, items };
  }

  // Blazor readiness as seen from the page. The circuit part needs blazor_hook.js.
  function blazorState() {
    const hook = window.__pneumaticBlazor || null;
    const modal = document.getElementById('components-reconnect-modal');
    let reconnect = false;
    if (modal) {
      const cls = modal.className && typeof modal.className === 'string' ? modal.className : '';
      reconnect = /components-reconnect-(show|failed|rejected|retrying|paused)/.test(cls) || (modal.tagName === 'DIALOG' && modal.open) || false;
    }
    // Blazor shows the banner by setting an inline display style. Until the app's stylesheet
    // (which hides it) has applied, the bare <div> looks visible, so without that inline style
    // it only counts once the page has fully loaded.
    const err = document.getElementById('blazor-error-ui');
    const turnedOn = !!(err && err.style && err.style.display && err.style.display !== 'none');
    const errorShown = !!(err && isVisible(err) && (turnedOn || document.readyState === 'complete'));
    return {
      blazor: typeof window.Blazor !== 'undefined',
      hooked: !!hook,
      sockets: hook ? hook.sockets : 0,
      connected: hook ? hook.connected : false,
      handshakes: hook ? hook.handshakes : 0,
      closes: hook ? hook.closes : 0,
      reconnect,
      errorShown,
      errorText: errorShown ? normalize(err.innerText || err.textContent || "").slice(0, 200) : '',
      readyState: document.readyState,
    };
  }

  // State of a selector right now, without waiting: what expect() assertions poll.
  function probe(selector, attr) {
    let els;
    try { els = queryAll(selector); } catch (e) { return { error: 'bad selector: ' + e.message }; }
    const el = els.find(isVisible) || els[0] || null;
    const out = {
      count: els.length,
      texts: els.map(e => normalize(textOf(e))),
      attached: !!el,
    };
    if (el) {
      out.visible = isVisible(el);
      out.enabled = isEnabled(el);
      out.editable = isEditable(el);
      out.checked = el.checked === true || el.getAttribute('aria-checked') === 'true';
      out.focused = ((el.getRootNode && el.getRootNode().activeElement) || docOf(el).activeElement) === el;
      out.text = normalize(textOf(el));
      out.value = 'value' in el ? String(el.value) : null;
      out.values = el.tagName === 'SELECT' ? Array.from(el.selectedOptions).map(o => o.value) : null;
      if (attr) out.attr = el.hasAttribute(attr) ? el.getAttribute(attr) : null;
      out.classes = typeof el.className === 'string' ? el.className.trim().split(/\s+/).filter(Boolean) : [];
    }
    return out;
  }

  // Screenshot helpers: cover the given selectors with solid boxes, freeze animations and the
  // caret, so screenshots compare reliably. Returns how many elements were masked.
  function prepareScreenshot(maskSelectors, color, hideCaret, stopAnimations) {
    unprepareScreenshot();
    const root = document.createElement('div');
    root.id = '__pneumatic_shot';
    root.style.cssText = 'position:absolute;left:0;top:0;width:0;height:0;z-index:2147483647;pointer-events:none';
    let n = 0;
    for (const sel of maskSelectors || []) {
      let els = [];
      try { els = queryAll(sel); } catch (e) { els = []; }
      for (const el of els) {
        if (!isVisible(el)) continue;
        const r = el.getBoundingClientRect();
        const box = document.createElement('div');
        box.style.cssText = `position:absolute;left:${r.left + scrollX}px;top:${r.top + scrollY}px;width:${r.width}px;height:${r.height}px;background:${color || '#FF00FF'}`;
        root.appendChild(box);
        n++;
      }
    }
    const css = [];
    if (hideCaret) css.push('*,*::before,*::after{caret-color:transparent !important}');
    if (stopAnimations) css.push('*,*::before,*::after{animation-duration:0s !important;animation-delay:0s !important;transition-duration:0s !important;transition-delay:0s !important;scroll-behavior:auto !important}');
    if (css.length) {
      const st = document.createElement('style');
      st.id = '__pneumatic_shot_style';
      st.textContent = css.join('\n');
      (document.head || document.documentElement).appendChild(st);
    }
    (document.body || document.documentElement).appendChild(root);
    return n;
  }
  // How many visible elements each mask selector covers (strict masks check this first).
  function maskCounts(maskSelectors) {
    return (maskSelectors || []).map(sel => {
      let els = [];
      try { els = queryAll(sel); } catch (e) { els = []; }
      return els.filter(el => isVisible(el)).length;
    });
  }
  // Before a visual check: web fonts loaded and two frames painted. Bounded, never throws.
  async function settleForShot() {
    const wait = ms => new Promise(r => setTimeout(r, ms));
    try {
      if (document.fonts && document.fonts.ready) await Promise.race([document.fonts.ready, wait(3000)]);
    } catch (e) { /* no font API */ }
    const frame = nextFrame;
    await Promise.race([frame().then(frame), wait(500)]);
    return { fonts: document.fonts ? document.fonts.status : 'none' };
  }
  function unprepareScreenshot() {
    for (const id of ['__pneumatic_shot', '__pneumatic_shot_style']) {
      const e = document.getElementById(id);
      if (e) e.remove();
    }
    return true;
  }


  // ---------- columns, layout, IndexedDB, downloads ----------

  // Cell text as shown: HTML indentation (ASCII whitespace runs) collapses like the browser
  // does, but non-breaking and zero-width spaces stay so format checks can see them.
  function cellText(el) {
    const ctl = el.querySelector && el.querySelector('input:not([type=hidden]), textarea, select');
    if (ctl && normalize(el.textContent) === '') {
      const v = ctl.tagName === 'SELECT' ? (ctl.selectedOptions[0] ? ctl.selectedOptions[0].text : '') : ctl.value;
      return { raw: v == null ? '' : String(v), field: true };
    }
    return { raw: (el.textContent || '').replace(/[ \t\n\r\f]+/g, ' ').replace(/^ +| +$/g, ''), field: false };
  }

  function gridRows(table) {
    if (table.tagName === 'TABLE') {
      const all = Array.from(table.rows);
      let head = table.tHead && table.tHead.rows.length ? table.tHead.rows[table.tHead.rows.length - 1] : null;
      if (!head && all.length && all[0].querySelector('th') && !all[0].querySelector('td')) head = all[0];
      const body = all.filter(r => r !== head && !(table.tHead && table.tHead.contains(r)) && !(table.tFoot && table.tFoot.contains(r)));
      const cells = r => Array.from(r.cells);
      return { head: head ? cells(head) : null, body: body.map(cells) };
    }
    const rows = Array.from(table.querySelectorAll('[role=row]'));
    const cellSel = '[role=gridcell],[role=cell],[role=columnheader],[role=rowheader]';
    let head = rows.find(r => r.querySelector('[role=columnheader]')) || null;
    const body = rows.filter(r => r !== head && !r.querySelector('[role=columnheader]'));
    const cells = r => Array.from(r.querySelectorAll(cellSel)).filter(c => c.closest('[role=row]') === r);
    return { head: head ? cells(head) : null, body: body.map(cells) };
  }

  // visual column index of each cell (colspan aware)
  function spans(cells) {
    let x = 0;
    return cells.map(c => { const at = x; x += Math.max(1, parseInt(c.getAttribute && c.getAttribute('colspan') || c.colSpan || 1, 10) || 1); return at; });
  }

  // One column of a table or ARIA grid: {header, headers, cells: [{row, raw, loc, field}]}.
  // `col` is a 1-based number, header text (case-insensitive, contains) or "quoted" exact.
  // With no col, every element matching `selector` is one value.
  function column(selector, col) {
    if (col === null || col === undefined || col === '') {
      const els = queryAll(selector);
      return { header: '', headers: [], cells: els.map((el, i) => {
        const t = ('value' in el && ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName)) ? { raw: String(el.value), field: true } : cellText(el);
        return { row: i + 1, raw: t.raw, loc: cssPath(el), field: t.field };
      }) };
    }
    const table = first(selector);
    if (!table) throw new Error('no table matches ' + selector);
    const g = gridRows(table);
    const heads = g.head ? g.head.map(c => normalize(c.textContent)) : [];
    const headAt = g.head ? spans(g.head) : [];
    let idx = -1;
    const s = String(col).trim();
    if (/^\d+$/.test(s)) idx = parseInt(s, 10) - 1;
    else {
      const exact = /^".*"$/.test(s);
      const want = exact ? s.slice(1, -1) : s.toLowerCase();
      const hi = heads.findIndex(h => exact ? h === want : h.toLowerCase() === want);
      const hj = hi >= 0 ? hi : (exact ? -1 : heads.findIndex(h => h.toLowerCase().includes(want)));
      if (hj < 0) throw new Error('no column "' + s + '" in ' + selector + ' (headers: ' + heads.map(h => JSON.stringify(h)).join(', ') + ')');
      idx = headAt[hj];
    }
    const out = [];
    g.body.forEach((cells, r) => {
      const at = spans(cells);
      const k = at.findIndex((a, i) => a <= idx && idx < a + (at[i + 1] !== undefined ? at[i + 1] - a : 1));
      const c = k >= 0 ? cells[k] : null;
      if (!c) { out.push({ row: r + 1, raw: '', loc: cssPath(cells[0] || table), field: false }); return; }
      const t = cellText(c);
      out.push({ row: r + 1, raw: t.raw, loc: cssPath(c), field: t.field });
    });
    const hk = headAt.indexOf(idx);
    return { header: hk >= 0 ? heads[hk] : String(idx + 1), headers: heads, cells: out };
  }

  // A whole table or ARIA grid: {headers, rows: [{row, loc, cells: [raw...]}]}, one cell per
  // header column (colspan aware). Without a header row, columns are named 1, 2, 3...
  function grid(selector, max) {
    const table = first(selector);
    if (!table) throw new Error('no table matches ' + selector);
    const g = gridRows(table);
    const limit = max || 5000;
    let heads = g.head ? g.head.map(c => normalize(c.textContent)) : [];
    let headAt = g.head ? spans(g.head) : [];
    if (!g.head) {
      const n = g.body.reduce((m, r) => Math.max(m, r.length), 0);
      heads = Array.from({ length: n }, (_, i) => String(i + 1));
      headAt = heads.map((_, i) => i);
    }
    const rows = [];
    g.body.slice(0, limit).forEach((cells, r) => {
      if (!cells.length) return;
      const at = spans(cells);
      const out = headAt.map(idx => {
        const k = at.findIndex((a, i) => a <= idx && idx < (at[i + 1] !== undefined ? at[i + 1] : a + 1));
        return k >= 0 ? cellText(cells[k]).raw : '';
      });
      rows.push({ row: r + 1, loc: cssPath(cells[0].closest('tr,[role=row]') || cells[0]), cells: out });
    });
    return { headers: heads, rows, total: g.body.length };
  }

  // Boxes, visibility and clipping for the layout checks.
  function layoutFacts(selectors) {
    const rect = r => ({ x: r.left, y: r.top, w: r.width, h: r.height });
    const out = { viewport: { x: 0, y: 0, w: window.innerWidth, h: window.innerHeight }, elements: {} };
    for (const sel of selectors) {
      out.elements[sel] = queryAll(sel).slice(0, 50).map(el => {
        const r = el.getBoundingClientRect();
        const st = getComputedStyle(el);
        let clipped = null;
        for (let a = el.parentElement; a && a !== document.documentElement; a = a.parentElement) {
          const as = getComputedStyle(a);
          if (as.overflow === 'visible' && as.overflowX === 'visible' && as.overflowY === 'visible') continue;
          const ar = a.getBoundingClientRect();
          if (r.left < ar.left - 1 || r.top < ar.top - 1 || r.right > ar.right + 1 || r.bottom > ar.bottom + 1) { clipped = cssPath(a); break; }
        }
        const clips = st.overflow !== 'visible' || st.textOverflow === 'ellipsis';
        const textOverflow = clips && (el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1);
        return { rect: rect(r), visible: isVisible(el) && parseFloat(st.opacity || '1') > 0, clipped_by: clipped, text_overflow: !!textOverflow, path: cssPath(el) };
      });
    }
    return out;
  }

  // Read-only dump of IndexedDB: [{db, store, key, text}], at most `max` records. Lists
  // databases first, so it never creates one.
  async function indexedDbDump(max) {
    if (!window.indexedDB || !indexedDB.databases) return [];
    const out = [];
    // the real setTimeout: a paused fake clock (src/js/clock.js) would never end the wait
    const realSetTimeout = (globalThis[Symbol.for('pneumatic.clock.real')] || {}).setTimeout || setTimeout;
    const withTimeout = (p, ms) => Promise.race([p, new Promise(res => realSetTimeout(() => res(null), ms))]);
    const dbs = (await withTimeout(indexedDB.databases(), 3000)) || [];
    for (const info of dbs) {
      if (out.length >= max || !info.name) continue;
      const db = await withTimeout(new Promise(res => {
        const req = indexedDB.open(info.name);
        req.onupgradeneeded = () => { req.transaction.abort(); res(null); };
        req.onsuccess = () => res(req.result);
        req.onerror = () => res(null);
      }), 3000);
      if (!db) continue;
      try {
        for (const store of Array.from(db.objectStoreNames)) {
          if (out.length >= max) break;
          const left = max - out.length;
          const rows = await withTimeout(new Promise(res => {
            try {
              const os = db.transaction(store, 'readonly').objectStore(store);
              const keys = os.getAllKeys(null, left);
              const vals = os.getAll(null, left);
              vals.onsuccess = () => res(vals.result.map((v, i) => [keys.result ? keys.result[i] : i, v]));
              vals.onerror = () => res([]);
            } catch (e) { res([]); }
          }), 3000) || [];
          for (const [k, v] of rows) {
            let text;
            try { text = typeof v === 'string' ? v : JSON.stringify(v); } catch (e) { text = String(v); }
            out.push({ db: info.name, store, key: typeof k === 'string' ? k : JSON.stringify(k), text: (text || '').slice(0, 20000) });
          }
        }
      } finally { db.close(); }
    }
    return out;
  }

  // Address a link or button points to (for fetching a PDF without a download).
  function hrefOf(selector) {
    const el = first(selector);
    if (!el) return null;
    const a = el.closest('a[href]') || el;
    return a.href || a.getAttribute('href') || a.getAttribute('data-href') || a.getAttribute('src') || null;
  }

  // Fetch with the page's cookies; body as base64.
  async function fetchBase64(url) {
    const r = await fetch(url, { credentials: 'include' });
    const buf = new Uint8Array(await r.arrayBuffer());
    let bin = '';
    for (let i = 0; i < buf.length; i += 0x8000) bin += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
    return { status: r.status, url: r.url, type: r.headers.get('content-type') || '', disposition: r.headers.get('content-disposition') || '', b64: btoa(bin) };
  }

  // ---- stable selectors, element fingerprints and locator healing ----

  // The most stable selector that finds this element and nothing else (like Playwright codegen):
  // test id, role + accessible name, label, placeholder, short unique text, id, name attribute,
  // then a CSS path, with an index as the last resort. Used by the recorder and by pneumatic-mcp to
  // turn an agent's `ref=e12` into something a test can keep. `noText`: for an assertion about
  // the element's own text, skip selectors built from that text (they would fail as "not
  // found" instead of "wrong text" when the text changes).
  function bestSelector(el, noText) {
    const chain = frameChain(el);
    // an element in a frame: the frame's own selector, then enter-frame, then one for the element
    const prefix = chain.length ? bestSelector(chain[chain.length - 1]) + ' >> enter-frame >> ' : '';
    return prefix + bestInDocument(el, noText, prefix);
  }

  function bestInDocument(el, noText, prefix) {
    const q = s => JSON.stringify(s);
    const unique = sel => {
      try { const m = queryAll(prefix + sel); return m.length === 1 && m[0] === el; } catch (e) { return false; }
    };
    const tid = el.getAttribute('data-testid') || el.getAttribute('data-test-id') || el.getAttribute('data-test');
    if (tid) {
      const s = 'testid=' + q(tid);
      if (unique(s)) return s;
    }
    const ownText = normalize(textOf(el));
    const role = roleOf(el);
    if (role) {
      const name = nameOf(el, role);
      if (name && name.length <= 80 && !(noText && name === ownText)) {
        const s = 'role=' + role + '[name=' + q(name) + ']';
        if (unique(s)) return s;
      }
    }
    if (/^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName)) {
      const lab = labelText(el)[0];
      if (lab) {
        const s = 'label=' + q(lab);
        if (unique(s)) return s;
      }
      const ph = el.getAttribute('placeholder');
      if (ph) {
        const s = 'placeholder=' + q(ph);
        if (unique(s)) return s;
      }
    }
    if (!noText && ownText && ownText.length <= 40 && !/^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName)) {
      const s = 'text=' + q(ownText);
      if (unique(s)) return s;
    }
    if (el.id && /^[A-Za-z][\w-]*$/.test(el.id) && unique('#' + el.id)) return '#' + el.id;
    const name = el.getAttribute('name');
    if (name && /^[\w.-]+$/.test(name)) {
      const s = el.tagName.toLowerCase() + '[name="' + name + '"]';
      if (unique(s)) return s;
    }
    const path = cssPath(el);
    if (unique(path)) return path;
    const all = queryAll(prefix + path);
    return path + ' >> nth=' + Math.max(0, all.indexOf(el));
  }

  // A field whose value must never be written into a test: passwords, one-time codes, card
  // fields, or a value that looks like personal data.
  const SECRET_VALUES = [/\b\d{3}-\d{2}-\d{4}\b/, /\b(?:\d[ -]?){13,19}\b/, /[^@\s]+@[^@\s]+\.[a-z]{2,}/i];
  function isSecret(el, value) {
    const t = (el.type || '').toLowerCase();
    const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
    if (t === 'password' || /password|one-time-code|cc-/.test(ac)) return true;
    return SECRET_VALUES.some(r => r.test(value || ''));
  }

  // What identifies an element, kept next to a recorded selector so a healer can find the
  // element again after the page changes. Never includes a field's value.
  function fingerprint(el) {
    const fp = { tag: el.tagName.toLowerCase() };
    const role = roleOf(el);
    if (role) {
      fp.role = role;
      const name = nameOf(el, role);
      if (name) fp.name = name.slice(0, 100);
    }
    const tid = el.getAttribute('data-testid') || el.getAttribute('data-test-id') || el.getAttribute('data-test');
    if (tid) fp.testid = tid;
    if (el.id) fp.id = el.id;
    const nameAttr = el.getAttribute('name');
    if (nameAttr) fp.nameAttr = nameAttr;
    if (/^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName)) {
      const lab = labelText(el)[0];
      if (lab) fp.label = lab.slice(0, 100);
      const ph = el.getAttribute('placeholder');
      if (ph) fp.placeholder = ph;
      if (el.tagName === 'INPUT') fp.type = (el.type || 'text').toLowerCase();
    } else {
      const t = normalize(textOf(el));
      if (t && t.length <= 80) fp.text = t;
    }
    // where a link goes is part of what it is: a redesign that moves the top navigation into
    // a sidebar renames ids and classes, but Reports still goes to the reports page. Kept as the
    // feature inventory keeps it: the path, with ids replaced by `:id`.
    if (role === 'link' && el.getAttribute('href')) {
      try {
        const u = new URL(el.getAttribute('href'), location.href);
        if (/^https?:$/.test(u.protocol)) fp.to = (u.origin === location.origin ? '' : u.origin) + pathKey(u);
      } catch (e) { /* not a URL */ }
    }
    return fp;
  }

  // The element a selector acts on (first visible match), with a stable selector and its
  // fingerprint. `count` 0 when nothing matches. `noText` as for bestSelector.
  function describe(selector, noText) {
    const els = queryAll(selector);
    const el = els.find(isVisible) || els[0];
    if (!el) return { count: 0 };
    return { count: els.length, selector: bestSelector(el, !!noText), fingerprint: fingerprint(el), secret: isSecret(el, '') };
  }

  // What a selector string says about the element it wanted: role and name, label, text, test
  // id, id, name attribute... Used when no fingerprint was saved with the test.
  function selectorHints(selector) {
    const parts = splitChain(selector);
    let s = '';
    for (let i = parts.length - 1; i >= 0; i--) {
      if (!/^(nth=|visible=|has-text=)/.test(parts[i])) { s = parts[i]; break; }
    }
    const unq = v => {
      v = (v || '').trim();
      if (v.length >= 2 && v[0] === '"' && v.endsWith('"')) return v.slice(1, -1).replace(/\\(["\\])/g, '$1');
      const re = /^\/(.*)\/[a-z]*$/.exec(v);
      return re ? re[1] : v;
    };
    const fp = {};
    let m;
    if ((m = /^role=([a-zA-Z-]+)(.*)$/.exec(s))) {
      fp.role = m[1].toLowerCase();
      const n = /\[\s*name\s*=\s*("(?:[^"\\]|\\.)*"|[^\]]*)\]/i.exec(m[2]);
      if (n) fp.name = unq(n[1]);
    } else if (s.startsWith('label=')) fp.label = unq(s.slice(6));
    else if (s.startsWith('placeholder=')) fp.placeholder = unq(s.slice(12));
    else if (s.startsWith('testid=')) fp.testid = unq(s.slice(7));
    else if (s.startsWith('text=')) fp.text = unq(s.slice(5));
    else if (s.startsWith('alt=') || s.startsWith('title=')) fp.name = unq(s.slice(s.indexOf('=') + 1));
    else if (s && !s.startsWith('ref=') && !s.startsWith('xpath=') && !s.startsWith('//')) {
      // CSS: read the last compound selector (after the last combinator outside brackets)
      let depth = 0, start = 0;
      for (let i = 0; i < s.length; i++) {
        const c = s[i];
        if (c === '[' || c === '(') depth++;
        else if (c === ']' || c === ')') depth = Math.max(0, depth - 1);
        else if (depth === 0 && (c === ' ' || c === '>' || c === '+' || c === '~')) start = i + 1;
      }
      const last = s.slice(start).trim();
      const tag = /^[a-zA-Z][\w-]*/.exec(last);
      if (tag) fp.tag = tag[0].toLowerCase();
      const id = /#([\w-]+)/.exec(last);
      if (id) fp.id = id[1];
      const attr = name => {
        const r = new RegExp('\\[\\s*' + name + '\\s*[~|^$*]?=\\s*(?:"([^"]*)"|\'([^\']*)\'|([^\\]\\s]*))\\s*\\]', 'i').exec(last);
        return r ? (r[1] !== undefined ? r[1] : r[2] !== undefined ? r[2] : r[3]) : null;
      };
      const tid = attr('data-testid') || attr('data-test-id') || attr('data-test');
      if (tid) fp.testid = tid;
      const nameAttr = attr('name');
      if (nameAttr) fp.nameAttr = nameAttr;
      const ph = attr('placeholder');
      if (ph) fp.placeholder = ph;
      const al = attr('aria-label');
      if (al) fp.name = al;
      const type = attr('type');
      if (type) fp.type = type.toLowerCase();
    }
    return fp;
  }

  // 0..1: how alike two short texts are (exact, one inside the other, shared words).
  function similarity(a, b) {
    a = normalize(a).toLowerCase();
    b = normalize(b).toLowerCase();
    if (!a || !b) return 0;
    if (a === b) return 1;
    let best = 0;
    if (a.includes(b) || b.includes(a)) {
      best = 0.6 + 0.4 * Math.min(a.length, b.length) / Math.max(a.length, b.length);
    }
    const words = s => new Set(s.split(/[^\p{L}\p{N}]+/u).filter(Boolean));
    const ta = words(a), tb = words(b);
    let inter = 0;
    for (const t of ta) if (tb.has(t)) inter++;
    const union = ta.size + tb.size - inter;
    if (union > 0) best = Math.max(best, 0.9 * inter / union);
    return best;
  }

  const ROLE_FAMILIES = [['button', 'link', 'menuitem', 'tab'], ['textbox', 'searchbox', 'combobox', 'spinbutton'], ['checkbox', 'radio', 'switch']];
  function roleSimilarity(a, b) {
    if (!a || !b) return 0;
    if (a === b) return 1;
    return ROLE_FAMILIES.some(f => f.includes(a) && f.includes(b)) ? 0.5 : 0;
  }

  const HEAL_WEIGHTS = { testid: 5, name: 4, id: 3, label: 3, text: 3, to: 3, role: 2, nameAttr: 2, placeholder: 2, type: 1, tag: 1 };
  const IDENTITY = ['testid', 'name', 'id', 'label', 'text', 'to', 'nameAttr', 'placeholder'];

  // Score one element against a fingerprint: weighted share of the fields that still match.
  function healScore(want, el) {
    const have = fingerprint(el);
    let got = 0, total = 0, identity = 0;
    const why = [];
    // a button's text, or a field's label or placeholder, is often its accessible name too:
    // count that once, so one rename is not two misses
    const sameAsName = k => k !== 'name' && want.name && /^(text|label|placeholder)$/.test(k) &&
      normalize(want[k]).toLowerCase() === normalize(want.name).toLowerCase();
    for (const [k, w] of Object.entries(HEAL_WEIGHTS)) {
      if (!want[k] || sameAsName(k)) continue;
      total += w;
      let s;
      if (k === 'role') s = roleSimilarity(want.role, have.role);
      else if (k === 'tag' || k === 'type' || k === 'testid' || k === 'nameAttr') s = want[k] === have[k] ? 1 : similarity(want[k], have[k]) * 0.6;
      // a link's target counts only when it is the same page: paths share most of their words
      else if (k === 'to') s = want.to === have.to ? 1 : 0;
      else if (k === 'name') s = Math.max(similarity(want.name, have.name), similarity(want.name, have.label), similarity(want.name, have.text));
      else if (k === 'label') s = Math.max(similarity(want.label, have.label), similarity(want.label, have.name), similarity(want.label, have.placeholder));
      else if (k === 'text') s = Math.max(similarity(want.text, have.text), similarity(want.text, have.name));
      else s = similarity(want[k], have[k]);
      if (s > 0) {
        got += w * s;
        why.push(s === 1 ? k : k + ' ~' + s.toFixed(2));
        if (IDENTITY.includes(k)) identity++;
      }
    }
    return { score: total ? got / total : 0, identity, why, have };
  }

  // Elements that may be what a broken selector meant, best first. `want` is the fingerprint
  // saved with the test; without one, the selector itself says what to look for.
  function heal(selector, want, max) {
    let count = 0;
    try { count = queryAll(selector).length; } catch (e) { count = -1; }
    const hints = want && Object.keys(want).length ? want : selectorHints(selector);
    if (!Object.keys(hints).some(k => IDENTITY.includes(k))) {
      return { count, hints, candidates: [], note: 'the selector says nothing about the element to look for (a ref, xpath or bare CSS); give a fingerprint' };
    }
    const sel = 'a,button,input,select,textarea,summary,label,option,h1,h2,h3,h4,h5,h6,[role],[data-testid],[data-test-id],[data-test],[tabindex],[onclick],[contenteditable]';
    const pool = new Set(Array.from(document.querySelectorAll(sel)));
    if (hints.tag) for (const el of document.querySelectorAll(hints.tag)) pool.add(el);
    if (hints.text && !hints.role) {
      // plain text targets: short leaf-ish elements too
      for (const el of document.querySelectorAll('span,div,td,th,li,p,dt,dd,strong,em,b')) {
        if (pool.size > 5000) break;
        if (el.children.length <= 3 && normalize(textOf(el)).length <= 80) pool.add(el);
      }
    }
    const out = [];
    let seen = 0;
    for (const el of pool) {
      if (++seen > 5000) break;
      if (!isVisible(el)) continue;
      const r = healScore(hints, el);
      if (r.identity === 0 || r.score < 0.3) continue;
      out.push({ el, score: r.score, why: r.why, have: r.have });
    }
    out.sort((a, b) => b.score - a.score);
    const candidates = out.slice(0, max || 5).map(c => ({
      selector: bestSelector(c.el),
      score: Math.round(c.score * 100) / 100,
      role: c.have.role || c.have.tag,
      name: c.have.name || c.have.label || c.have.text || '',
      why: c.why,
    }));
    return { count, hints, candidates };
  }

  // The features a page offers, for a feature inventory: buttons, links, fields, tabs, menu
  // items, headings and forms, by role and accessible name, with the stable attributes a test
  // could use. Never includes a field's value. Controls repeated in table or list rows (an Edit
  // link on every row) are kept once with `rows: true`; one-off row text (a record's name) is
  // data, not a feature, and is left out. Same-origin link targets are kept as paths with ids
  // replaced by `:id`, so a flow from page to page can be followed.
  const FEATURE_ROLES = new Set(['button', 'link', 'textbox', 'searchbox', 'combobox', 'listbox', 'spinbutton', 'checkbox',
    'radio', 'switch', 'slider', 'tab', 'menuitem', 'heading', 'form', 'dialog']);
  function pathKey(u) {
    return u.pathname.replace(/\/(\d+|[0-9a-f]{8}-[0-9a-f-]{27,}|[0-9a-f]{24,})(?=\/|$)/gi, '/:id').replace(/\/+$/, '') || '/';
  }
  function features(opts) {
    opts = opts || {};
    const max = opts.max || 1500;
    const out = [];
    const seen = new Set();
    const inRows = new Map();
    const sel = 'a[href],button,input,select,textarea,summary,form,h1,h2,h3,dialog[open],[role],[data-testid],[data-test-id],[data-test]';
    for (const el of document.querySelectorAll(sel)) {
      if (out.length >= max) break;
      if (el.tagName !== 'FORM' && !isVisible(el)) continue;
      const role = roleOf(el);
      if (!role || !FEATURE_ROLES.has(role)) continue;
      const f = { role };
      let name = role === 'form'
        ? (el.getAttribute('aria-label') || el.getAttribute('name') || el.id || normalize((el.querySelector('h1,h2,h3,h4,legend') || {}).textContent || ''))
        : nameOf(el, role);
      name = normalize(name).slice(0, 100);
      if (name) f.name = name;
      const tid = el.getAttribute('data-testid') || el.getAttribute('data-test-id') || el.getAttribute('data-test');
      if (tid) f.testid = tid;
      if (el.id && !/\d{3,}|^[a-f0-9-]{16,}$/i.test(el.id)) f.id = el.id;
      const na = el.getAttribute('name');
      if (na && role !== 'form') f.nameAttr = na;
      if (/^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName)) {
        const lab = labelText(el)[0];
        if (lab) f.label = normalize(lab).slice(0, 100);
        const ph = el.getAttribute('placeholder');
        if (ph) f.placeholder = ph.slice(0, 100);
        if (el.tagName === 'INPUT') f.type = (el.type || 'text').toLowerCase();
        if (el.required) f.required = true;
      }
      if (role === 'heading') f.level = Number((/^H(\d)$/.exec(el.tagName) || [0, el.getAttribute('aria-level') || 2])[1]);
      if (role === 'link') {
        try {
          const u = new URL(el.getAttribute('href'), location.href);
          if (u.origin === location.origin) f.to = pathKey(u);
          else f.external = u.host;
        } catch (e) { /* not a URL */ }
      }
      const form = role === 'form' ? null : el.closest('form');
      if (form) {
        const fn = form.getAttribute('aria-label') || form.getAttribute('name') || form.id || normalize((form.querySelector('h1,h2,h3,h4,legend') || {}).textContent || '');
        if (fn) f.form = normalize(fn).slice(0, 100);
      }
      if (!f.name && !f.testid && !f.id && !f.nameAttr && !f.label && !f.placeholder) continue;
      const row = el.closest('tbody tr, [role=row], li');
      if (row && !el.closest('thead, nav, [role=navigation], [role=menu], [role=tablist]') && role !== 'heading' && role !== 'form') {
        // repeated per row: keep a control once if two rows have it, drop row data
        const k = role + '|' + (f.name || '') + '|' + (f.testid || '');
        const r = inRows.get(k);
        if (r) { r.count++; continue; }
        f.rows = true;
        inRows.set(k, { f, count: 1 });
        continue;
      }
      const k = JSON.stringify(f);
      if (seen.has(k)) continue;
      seen.add(k);
      out.push(f);
    }
    for (const { f, count } of inRows.values()) if (count >= 2 && out.length < max) out.push(f);
    let path = '/';
    try { path = pathKey(new URL(location.href)); } catch (e) { /* about:blank */ }
    return { url: location.origin + location.pathname, path, title: document.title, features: out, truncated: out.length >= max };
  }

  const api = { v: '__PNEUMATIC_V__', ariaTree, ariaChecked, ariaPressed, ariaExpanded, ariaSelected, ariaDisabled, crossHop, hopElement, frameBox, deepQuery, frameChain, frameOffset, roleOf, nameOf, labelText, probe, prepareScreenshot, unprepareScreenshot, maskCounts, settleForShot, splitChain, queryBase, locate, blazorState, cssPath, labelOf, storageItems, sensitiveSources, pageText, inventory, queryAll, check, armDrag, dragStarted, first, focusAndClear, fireChange, selectOption, snapshot, securityFacts, isVisible, refs, column, grid, layoutFacts, indexedDbDump, hrefOf, fetchBase64, bestSelector, isSecret, fingerprint, describe, selectorHints, heal, features, pathKey };
  Object.defineProperty(window, '__pneumatic', { value: api, configurable: true, enumerable: false, writable: true });
  return api;
})();
