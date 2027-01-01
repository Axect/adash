// adash service worker: keeps the app shell of one build (API is always network), shows Web Push notifications.
// The server fills in the build, so a new build is a new worker with a new cache.
const SHELL = "adash-shell-__BUILD__";
const SHELL_FILES = ["/", "/sync.js", "/i18n.js", "/app.js", "/style.css", "/profiles.js", "/profiles.css", "/flows.js", "/flows.css", "/organize.js", "/organize.css", "/worker-groups.js", "/worker-groups.css", "/evidence.js", "/evidence.css", "/quickflow.js", "/quickflow.css", "/suggestion.js", "/suggestion.css", "/plan-card.js", "/plan-card.css", "/chat-plans.js", "/operations.css", "/manifest.webmanifest", "/vendor/markdown-it.umd.min.js", "/vendor/katex.min.js", "/vendor/katex.min.css", "/vendor/texmath.js", "/icons/icon-192.png", "/icons/favicon.svg"];
// On the machine itself the network costs nothing: always the current files, the cache only when adash is down.
const LOCAL = /^(127\.0\.0\.1|localhost)$/.test(self.location.hostname);

// A response that went through a redirect (the device cookie is set by one) cannot answer a page load: copy it.
async function store(cache, path) {
  const r = await fetch(new Request(path, { cache: "no-cache" }));
  if (!r.ok) throw new Error(`${path}: ${r.status}`);
  await cache.put(path, r.redirected ? new Response(await r.blob(), { headers: r.headers }) : r);
}
self.addEventListener("install", (e) => {
  e.waitUntil(caches.open(SHELL).then((c) => Promise.all(SHELL_FILES.map((f) => store(c, f)))).then(() => self.skipWaiting()));
});
self.addEventListener("activate", (e) => {
  e.waitUntil(caches.keys().then((ks) => Promise.all(ks.filter((k) => k.startsWith("adash-shell-") && k !== SHELL).map((k) => caches.delete(k)))).then(() => self.clients.claim()));
});
// Phones: the shell comes from this build's cache at once (one matching set of files); a new build installs in the
// background and the page reloads into it. Fonts and mermaid join the cache when first used. /api/*: never cached.
self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url), path = url.pathname === "/index.html" ? "/" : url.pathname;
  if (e.request.method !== "GET" || url.origin !== self.location.origin || path.startsWith("/api/") || path === "/sw.js") return;
  const shell = SHELL_FILES.includes(path), vendor = path.startsWith("/vendor/");
  if (!shell && !vendor) return;
  e.respondWith((async () => {
    const c = await caches.open(SHELL);
    if (LOCAL) return fetch(e.request).catch(async () => (await c.match(path)) || Response.error());
    const hit = await c.match(path);
    if (hit) return hit;
    const r = await fetch(e.request);
    if (r.ok && !r.redirected) e.waitUntil(c.put(path, r.clone()));
    return r;
  })());
});

// Push payload: {title, body, agent?, tag?}. Clicking opens that agent's chat.
self.addEventListener("push", (e) => {
  let d = {};
  try { d = e.data ? e.data.json() : {}; } catch { d = { title: "adash", body: e.data ? e.data.text() : "" }; }
  e.waitUntil(self.registration.showNotification(d.title || "adash", {
    body: d.body || "", tag: d.tag || d.agent || undefined, icon: "/icons/icon-192.png", badge: "/icons/maskable-192.png",
    data: { url: d.agent ? `/?agent=${encodeURIComponent(d.agent)}` : "/" },
  }));
});
self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const url = e.notification.data?.url || "/";
  e.waitUntil(self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((cs) => {
    for (const c of cs) if (new URL(c.url).origin === self.location.origin) { c.postMessage({ open: url }); return c.focus(); }
    return self.clients.openWindow(url);
  }));
});
