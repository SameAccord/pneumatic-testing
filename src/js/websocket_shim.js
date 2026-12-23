// WebSocket interception for pneumatic (src/websocket.rs). Installed before the page's own
// scripts (Page.addScriptToEvaluateOnNewDocument). The DevTools protocol cannot pause or answer
// WebSocket traffic, so sockets whose URL a route matches are replaced in the page: the page
// gets a stand-in with the WebSocket API, and its traffic goes to the driver through the
// binding __pneumaticWsBind; the driver answers by calling __pneumaticWsDeliver. A route that
// connects to the server makes the stand-in open the real socket here, in the page, so cookies,
// Windows sign-in and the Origin header are the browser's own.
// __PATTERNS__ is replaced with [[source, flags], ...] by the driver.
(() => {
  const PATTERNS = __PATTERNS__;
  const g = window;
  const compile = ps => ps.map(([s, f]) => { try { return new RegExp(s, f); } catch (e) { return /./; } });
  if (g.__pneumaticWsState) { g.__pneumaticWsState.res = compile(PATTERNS); return; }
  const Native = g.WebSocket;
  if (!Native) return;
  const state = { res: compile(PATTERNS) };
  Object.defineProperty(g, '__pneumaticWsState', { value: state, enumerable: false });
  const sockets = new Map();
  const prefix = Math.random().toString(36).slice(2, 8);
  let next = 1;
  const up = msg => {
    try { g.__pneumaticWsBind(JSON.stringify(msg)); } catch (e) { /* driver gone */ }
  };
  const routed = url => {
    const bare = url.split('#')[0];
    const noQuery = bare.split('?')[0];
    return state.res.some(r => { r.lastIndex = 0; if (r.test(bare)) return true; r.lastIndex = 0; return r.test(noQuery); });
  };
  const toB64 = bytes => {
    let s = '';
    for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return btoa(s);
  };
  const fromB64 = b64 => {
    const bin = atob(b64);
    const u = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
    return u;
  };
  // what to send up for a page's send(data) or a server message
  const encode = async data => {
    if (typeof data === 'string') return { text: data };
    if (data instanceof Blob) return { b64: toB64(new Uint8Array(await data.arrayBuffer())) };
    if (data instanceof ArrayBuffer) return { b64: toB64(new Uint8Array(data)) };
    if (ArrayBuffer.isView(data)) return { b64: toB64(new Uint8Array(data.buffer, data.byteOffset, data.byteLength)) };
    return { text: String(data) };
  };
  const resolve = url => {
    const u = new URL(String(url), location.href);
    if (u.protocol === 'http:') u.protocol = 'ws:';
    else if (u.protocol === 'https:') u.protocol = 'wss:';
    if (u.protocol !== 'ws:' && u.protocol !== 'wss:') {
      throw new DOMException("Failed to construct 'WebSocket': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '" + u.protocol + "' is not allowed.", 'SyntaxError');
    }
    if (u.hash) throw new DOMException("Failed to construct 'WebSocket': The URL contains a fragment identifier ('" + u.hash + "'). Fragment identifiers are not allowed in WebSocket URLs.", 'SyntaxError');
    return u.href;
  };

  class RoutedWebSocket extends EventTarget {
    constructor(url, protocols) {
      super();
      this._id = prefix + '-' + (next++);
      this._url = url;
      this._protocols = protocols === undefined ? [] : (Array.isArray(protocols) ? protocols.map(String) : [String(protocols)]);
      this._readyState = 0;
      this._protocol = '';
      this._binaryType = 'blob';
      this._chain = Promise.resolve();
      this._handlers = {};
      this._real = null;
      sockets.set(this._id, this);
      up({ t: 'open', id: this._id, url, protocols: this._protocols });
    }
    get url() { return this._url; }
    get readyState() { return this._readyState; }
    get protocol() { return this._protocol; }
    get extensions() { return ''; }
    get bufferedAmount() { return 0; }
    get binaryType() { return this._binaryType; }
    set binaryType(v) { if (v === 'blob' || v === 'arraybuffer') this._binaryType = v; }
    send(data) {
      if (this._readyState === 0) throw new DOMException("Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.", 'InvalidStateError');
      if (this._readyState !== 1) return;
      // a Blob is read asynchronously: keep the order the page sent in
      this._chain = this._chain.then(async () => up(Object.assign({ t: 'send', id: this._id }, await encode(data))));
    }
    close(code, reason) {
      if (code !== undefined && code !== 1000 && !(code >= 3000 && code <= 4999)) {
        throw new DOMException("Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. " + code + ' is neither.', 'InvalidAccessError');
      }
      if (this._readyState >= 2) return;
      this._readyState = 2;
      this._chain = this._chain.then(() => up({ t: 'close', id: this._id, code: code === undefined ? null : code, reason: reason === undefined ? '' : String(reason) }));
    }
  }
  for (const k of ['open', 'message', 'error', 'close']) {
    Object.defineProperty(RoutedWebSocket.prototype, 'on' + k, {
      get() { return this._handlers[k] || null; },
      set(f) {
        if (this._handlers[k]) this.removeEventListener(k, this._handlers[k]);
        this._handlers[k] = typeof f === 'function' ? f : null;
        if (this._handlers[k]) this.addEventListener(k, this._handlers[k]);
      },
      configurable: true, enumerable: true,
    });
  }
  const CONSTS = { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 };
  for (const [k, v] of Object.entries(CONSTS)) {
    Object.defineProperty(RoutedWebSocket.prototype, k, { value: v, enumerable: true });
  }
  // `ws instanceof WebSocket` stays true for routed sockets
  Object.setPrototypeOf(RoutedWebSocket.prototype, Native.prototype);

  const fire = (ws, type, init) => {
    let ev;
    if (type === 'message') ev = new MessageEvent('message', init);
    else if (type === 'close') ev = new CloseEvent('close', init);
    else ev = new Event(type);
    ws.dispatchEvent(ev);
  };
  const data = (ws, m) => {
    if (m.text !== undefined && m.text !== null) return m.text;
    const bytes = fromB64(m.b64 || '');
    return ws._binaryType === 'arraybuffer' ? bytes.buffer : new Blob([bytes]);
  };
  const realSend = (real, m) => {
    if (!real || real.readyState !== 1) return;
    if (m.text !== undefined && m.text !== null) real.send(m.text);
    else real.send(fromB64(m.b64 || ''));
  };

  // the driver's commands for one socket
  Object.defineProperty(g, '__pneumaticWsDeliver', {
    enumerable: false,
    value: (id, cmd) => {
      const ws = sockets.get(id);
      if (!ws) return false;
      switch (cmd.t) {
        case 'open':
          if (ws._readyState !== 0) return true;
          ws._readyState = 1;
          ws._protocol = cmd.protocol || '';
          fire(ws, 'open');
          return true;
        case 'message':
          if (ws._readyState !== 1) return true;
          fire(ws, 'message', { data: data(ws, cmd), origin: new URL(ws._url).origin });
          return true;
        case 'error':
          fire(ws, 'error');
          return true;
        case 'close':
          if (ws._readyState === 3) return true;
          ws._readyState = 3;
          sockets.delete(id);
          if (ws._real && ws._real.readyState < 2) { try { ws._real.close(); } catch (e) { /* closing */ } }
          fire(ws, 'close', { code: cmd.code || 1005, reason: cmd.reason || '', wasClean: cmd.clean !== false });
          return true;
        case 'connect': {
          if (ws._real) return true;
          const real = new Native(ws._url, ws._protocols);
          real.binaryType = 'arraybuffer';
          ws._real = real;
          let chain = Promise.resolve();
          real.onopen = () => up({ t: 'server-open', id, protocol: real.protocol });
          real.onmessage = e => { chain = chain.then(async () => up(Object.assign({ t: 'server-message', id }, await encode(e.data)))); };
          real.onerror = () => up({ t: 'server-error', id });
          real.onclose = e => { chain = chain.then(() => up({ t: 'server-close', id, code: e.code, reason: e.reason, clean: e.wasClean })); };
          return true;
        }
        case 'server-send':
          realSend(ws._real, cmd);
          return true;
        case 'server-close':
          if (ws._real && ws._real.readyState < 2) {
            const c = cmd.code;
            try { ws._real.close(c === 1000 || (c >= 3000 && c <= 4999) ? c : undefined, cmd.reason || undefined); } catch (e) { ws._real.close(); }
          }
          return true;
        default:
          return false;
      }
    },
  });

  function WebSocket(url, protocols) {
    if (!new.target) throw new TypeError("Failed to construct 'WebSocket': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
    const abs = resolve(url);
    if (!routed(abs)) return protocols === undefined ? new Native(url) : new Native(url, protocols);
    return new RoutedWebSocket(abs, protocols);
  }
  WebSocket.prototype = Native.prototype;
  for (const [k, v] of Object.entries(CONSTS)) Object.defineProperty(WebSocket, k, { value: v, enumerable: true });
  Object.defineProperty(WebSocket, 'toString', { value: () => 'function WebSocket() { [native code] }' });
  g.WebSocket = WebSocket;
})();
