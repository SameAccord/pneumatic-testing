// Installed before any page script (Page.addScriptToEvaluateOnNewDocument). Watches the
// WebSockets a Blazor Server app opens for its SignalR circuit and records whether the SignalR
// handshake finished, so tests can wait for "circuit connected" instead of guessing with sleeps.
// It wraps WebSocket in a subclass, so `instanceof WebSocket` and the constants still work.
(() => {
  if (window.__pneumaticBlazor || typeof window.WebSocket !== 'function') return;
  const st = { sockets: 0, open: 0, connected: false, handshakes: 0, closes: 0, lastCloseCode: null, since: null };
  Object.defineProperty(window, '__pneumaticBlazor', { value: st, configurable: true, enumerable: false });
  // the open circuit sockets, so a resilience drill can drop them (src/resilience/fault.rs)
  const live = [];
  Object.defineProperty(window, '__pneumaticBlazorSockets', { value: live, configurable: true, enumerable: false });
  const pattern = /_blazor|signalr|hub/i;
  const Base = window.WebSocket;
  class PneumaticWebSocket extends Base {
    constructor(url, protocols) {
      if (protocols === undefined) super(url); else super(url, protocols);
      let u = '';
      try { u = String(url); } catch (e) { u = ''; }
      if (!pattern.test(u)) return;
      st.sockets++;
      live.push(this);
      let handshake = false;
      this.addEventListener('open', () => { st.open++; });
      // SignalR's handshake reply is JSON followed by the record separator 0x1e ({}\x1e on
      // success, {"error":...}\x1e on failure). Blazor Server uses the binary MessagePack
      // protocol, and then the reply comes in a binary frame (an ArrayBuffer, or a Blob if the
      // page changed binaryType), so read those as UTF-8 too.
      const check = text => {
        if (handshake || typeof text !== 'string') return;
        const end = text.indexOf('\u001e');
        if (end < 0) return;
        let ok = false;
        try { const j = JSON.parse(text.slice(0, end)); ok = !!j && typeof j === 'object' && !j.error; } catch (e) { ok = false; }
        if (ok) { handshake = true; st.handshakes++; st.connected = true; st.since = Date.now(); }
      };
      const decode = bytes => {
        const end = bytes.indexOf(0x1e);
        if (end < 0) return null;
        try { return new TextDecoder().decode(bytes.subarray(0, end + 1)); } catch (e) { return null; }
      };
      this.addEventListener('message', ev => {
        if (handshake) return;
        const d = ev.data;
        if (typeof d === 'string') { check(d); return; }
        try {
          if (d instanceof ArrayBuffer) { check(decode(new Uint8Array(d))); return; }
          if (ArrayBuffer.isView(d)) { check(decode(new Uint8Array(d.buffer, d.byteOffset, d.byteLength))); return; }
          if (typeof Blob === 'function' && d instanceof Blob) {
            d.arrayBuffer().then(b => check(decode(new Uint8Array(b)))).catch(() => {});
          }
        } catch (e) { /* not a frame we can read */ }
      });
      this.addEventListener('close', ev => {
        const i = live.indexOf(this);
        if (i >= 0) live.splice(i, 1);
        st.closes++;
        st.lastCloseCode = ev.code;
        if (handshake) { st.connected = false; st.since = Date.now(); }
      });
    }
  }
  window.WebSocket = PneumaticWebSocket;
})();
