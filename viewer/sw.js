const CACHE_NAME = "__CACHE_NAME__";
const PRECACHE_URLS = __PRECACHE_URLS__;

const INDEX_URL = new URL("./index.html", self.registration.scope).href;
const PRECACHE_SET = new Set(PRECACHE_URLS.map((u) => new URL(u, self.registration.scope).href));

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      const cache = await caches.open(CACHE_NAME);
      for (const rel of PRECACHE_URLS) {
        const url = new URL(rel, self.registration.scope).href;
        // Bypass HTTP cache (e.g. GitHub Pages' 10-minute max-age) so updates always fetch fresh files
        const response = await fetch(new Request(url, { cache: "no-cache" }));
        if (!response.ok || response.redirected) {
          throw new Error(`Failed to precache ${rel}: HTTP ${response.status}`);
        }
        await cache.put(url, response);
      }
      await self.skipWaiting();
    })()
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      const keys = await caches.keys();
      await Promise.all(
        keys
          .filter((key) => key.startsWith("jpfe-") && key !== CACHE_NAME)
          .map((key) => caches.delete(key))
      );
      await self.clients.claim();
    })()
  );
});

self.addEventListener("fetch", (event) => {
  if (event.request.method !== "GET") {
    return;
  }
  const url = new URL(event.request.url);
  if (url.origin !== self.location.origin) {
    return;
  }
  if (event.request.mode === "navigate") {
    // Serve cached index.html immediately (keeping query string intact for Dropbox OAuth redirects)
    event.respondWith(
      (async () => {
        const cache = await caches.open(CACHE_NAME);
        return (await cache.match(INDEX_URL)) || fetch(event.request);
      })()
    );
    return;
  }
  if (PRECACHE_SET.has(url.href)) {
    event.respondWith(
      (async () => {
        const cache = await caches.open(CACHE_NAME);
        return (await cache.match(url.href)) || fetch(event.request);
      })()
    );
  }
});
