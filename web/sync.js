// Live board state over /api/events (src/stream.rs): the whole state once, then only changes.
// The link to a phone breaks often (screen off, Wi-Fi ↔ mobile data, tunnels), so: silence is noticed
// after 10 s, a new stream resumes from the last version, and retries come fast (0, 250 ms … 2 s).
// No DOM here; app.js draws. The clock and EventSource can be replaced for tests.
(() => {
  const SLOW_MS = 10000, DEAD_MS = 16000; // the server says something at least every 4 s
  const HELLO_MS = 8000, FIRST_MS = 45000; // connect; then the first (whole) state on a slow link
  const HIDDEN_MS = 20000; // phones: a page in the background lets go of the link

  // See diff() in src/stream.rs. Returns a new value and shares the unchanged parts with `old`.
  function patch(old, p) {
    if ("=" in p) return p["="];
    if (p.k) {
      const by = new Map(old.map((v) => [v[p.k], v]));
      for (const id in p.i) by.set(id, patch(by.get(id), p.i[id]));
      return (p.n || old.map((v) => v[p.k])).map((id) => by.get(id));
    }
    const out = { ...old };
    for (const k in p.o) out[k] = patch(out[k], p.o[k]);
    for (const k of p.x || []) delete out[k];
    return out;
  }

  // onState(state) after every change; onStatus("connecting" | "live" | "slow" | "down");
  // onTalk(name) when the watched agent's conversation grew.
  // onFail() when a stream could not be opened (the caller may ask /api/state why).
  function create({ onState, onStatus, onFail, onTalk, onWatch, mobile = () => false, env = {} }) {
    const now = env.now || Date.now, later = env.setTimeout || setTimeout.bind(window), drop = env.clearTimeout || clearTimeout.bind(window);
    const ES = env.EventSource || window.EventSource;
    let es = null, id = null, state = null, status = "", last = 0, openedAt = 0, hello = false, first = false, fails = 0, retry = 0, hiddenAt = null, stopped = true;
    // the chat on screen: named when a stream opens, told to the server (onWatch) when it changes
    const sid = `${now().toString(36)}${Math.random().toString(36).slice(2, 12)}`;
    let watched = null, told = null;
    function tell() { if (hello && watched !== told) { told = watched; onWatch?.(sid, watched); } }
    const set = (s) => { if (s !== status) { status = s; onStatus?.(s); } };
    const close = () => { es?.close(); es = null; };
    function open() {
      drop(retry); retry = 0; close();
      if (stopped) return;
      hello = first = false; openedAt = last = now();
      if (status !== "down") set("connecting");
      const me = es = new ES(`/api/events?sid=${sid}${id ? `&since=${encodeURIComponent(id)}` : ""}${watched ? `&watch=${encodeURIComponent(watched)}` : ""}`);
      told = watched;
      const on = (name, f) => me.addEventListener(name, (ev) => { if (me !== es) return; last = now(); f(ev.data); if (first) { fails = 0; set("live"); } });
      on("hello", (d) => { hello = true; tell(); if (state && JSON.parse(d).resume) first = true; }); // the server knows our version: changes follow
      on("talk", (d) => { const { agent } = JSON.parse(d); if (agent === watched) onTalk?.(agent); });
      on("hb", () => { first = true; });
      on("full", (d) => { const m = JSON.parse(d); id = m.id; state = m.state; first = true; onState(state); });
      on("patch", (d) => {
        const m = JSON.parse(d);
        if (m.base !== id || !state) { id = null; return lost(); } // a gap: start over with the whole state
        state = patch(state, m.p); id = m.id; first = true; onState(state);
      });
      me.onerror = () => { if (me === es) lost(); };
    }
    function lost() {
      const opened = hello;
      close();
      if (stopped || retry) return;
      fails++;
      if (!opened || fails > 1) set("down"); else set("connecting");
      if (!opened) onFail?.();
      const wait = opened && fails === 1 ? 0 : Math.min(2000, 125 * 2 ** Math.min(fails, 5));
      retry = later(() => { retry = 0; open(); }, wait);
    }
    // Called about once a second (timers of a sleeping page stop: the first tick afterwards sees the gap).
    function tick() {
      if (stopped || !es) return;
      const t = now(), quiet = t - last;
      if (!hello) { if (t - openedAt > HELLO_MS) lost(); }
      else if (!first) { if (t - openedAt > FIRST_MS) lost(); }
      else if (quiet > DEAD_MS) lost();
      else if (quiet > SLOW_MS) set("slow");
      if (hiddenAt != null && mobile() && t - hiddenAt > HIDDEN_MS) { stopped = true; close(); set("paused"); }
    }
    return {
      start(saved) { if (saved?.id && saved.state) { id = saved.id; state = saved.state; } stopped = false; open(); },
      // The network changed or the page came back: do not wait for a timer or a dead socket.
      wake(force = false) {
        if (!stopped && !force && es && hello && now() - last < 6000) return;
        stopped = false; fails = 0; open();
      },
      hidden(h) { hiddenAt = h ? now() : null; },
      watch(name) { watched = name || null; tell(); },
      tick,
      live: () => status === "live",
      status: () => status,
      saved: () => (id && state ? { id, state } : null),
      forget() { id = state = null; },
      stop() { stopped = true; drop(retry); retry = 0; close(); },
    };
  }
  window.AdashSync = { patch, create };
})();
