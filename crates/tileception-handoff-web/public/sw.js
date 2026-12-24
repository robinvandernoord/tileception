// Lets the installed app open without reaching web.tileception.space, since
// target machines are on the local network. Fetches every file fresh when
// the site responds so updates appear on the next load, and falls back to
// the cached copy when offline or on a server error.

const CACHE = "tileception-web";
// The page itself, fetched when the service worker is installed.
const SHELL = [
  "./",
  "index.html",
  "style.css",
  "desk.css",
  "ui.js",
  "client.js",
  "report.js",
  "liveness.js",
  "keys.js",
  "pkg/tileception_handoff_web.js",
  "pkg/tileception_handoff_web_bg.wasm",
  "manifest.webmanifest",
  "icons/icon-192.png",
  "icons/icon-512.png",
  "icons/favicon.svg",
];
// How long to wait for the site before using the cached copy, in ms.
const PATIENCE = 4000;

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) =>
        cache.addAll(
          SHELL.map((path) => new Request(path, { cache: "reload" })),
        ),
      )
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (
    request.method !== "GET" ||
    new URL(request.url).origin !== self.location.origin
  ) {
    return;
  }
  event.respondWith(fresh(request));
});

async function fresh(request) {
  const cache = await caches.open(CACHE);
  const network = fetch(request, { cache: "no-cache" }).then((response) => {
    if (response.ok) {
      cache.put(request, response.clone());
    }
    return response;
  });
  const late = new Promise((resolve) => setTimeout(resolve, PATIENCE));
  try {
    const answer = await Promise.race([network, late]);
    if (answer && answer.status < 500) {
      return answer;
    }
  } catch {
    // Offline: the cache below.
  }
  const kept = await cache.match(request, { ignoreSearch: true });
  return kept ?? network;
}
