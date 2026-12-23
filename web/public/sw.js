const CACHE_NAME = 'quantpulse-shell-v4';
const APP_SHELL = [
  '/',
  '/manifest.webmanifest',
  '/icons/apple-touch-icon.png',
  '/icons/icon-192.png',
  '/icons/icon-512.png',
  '/icons/icon-maskable-192.png',
  '/icons/icon-maskable-512.png',
];

const OFFLINE_HTML = `<!doctype html>
<html lang="ru">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
<meta name="theme-color" content="#06080D" />
<title>QuantPulse · Офлайн</title>
<style>
  body { margin: 0; min-height: 100dvh; display: grid; place-items: center; padding: 24px;
    background: #06080d; color: #f5f7fb; font-family: system-ui, -apple-system, sans-serif; }
  .card { max-width: 360px; padding: 24px; border-radius: 24px; text-align: center;
    background: rgba(19, 26, 42, 0.94); border: 1px solid rgba(148, 163, 184, 0.16); }
  h1 { margin: 0 0 8px; font-size: 18px; }
  p { margin: 0 0 18px; font-size: 13px; color: #94a3b8; line-height: 1.5; }
  button { border: none; border-radius: 999px; padding: 12px 22px; min-height: 44px;
    background: #3898ff; color: #fff; font-weight: 700; font-size: 14px; cursor: pointer; }
</style>
</head>
<body>
  <div class="card">
    <h1>Нет связи с сервером QuantPulse</h1>
    <p>Проверьте Wi-Fi, Tailscale или USB adb reverse и повторите подключение.</p>
    <button onclick="location.reload()">Повторить</button>
  </div>
</body>
</html>`;

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) =>
        Promise.allSettled(APP_SHELL.map((url) => cache.add(url)))
      )
      .then(() => self.skipWaiting())
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k)))
      )
      .then(() => self.clients.claim())
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((clients) => {
      for (const client of clients) {
        if ('focus' in client) return client.focus();
      }
      if (self.clients.openWindow) return self.clients.openWindow('/');
      return undefined;
    })
  );
});

function safeCachePut(event, request, response) {
  if (!response || !response.ok) return;
  const copy = response.clone();
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.put(request, copy))
      .catch(() => {})
  );
}

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);
  if (url.origin !== self.location.origin) return;
  if (event.request.method !== 'GET') return;
  if (url.pathname.startsWith('/api/v1/auth/') || url.pathname === '/ws' || url.pathname === '/healthz') return;

  const isNav = event.request.mode === 'navigate' || url.pathname === '/' || url.pathname === '/widget';
  const isLiveApi =
    url.pathname.startsWith('/api/v1/snapshot') || url.pathname.startsWith('/api/v1/widget/');

  // Network-First for navigations (guarantees valid Response even offline or via PWA shortcuts)
  if (isNav) {
    event.respondWith(
      fetch(event.request)
        .then((res) => {
          safeCachePut(event, event.request, res);
          if (url.pathname === '/') safeCachePut(event, new Request('/'), res);
          return res;
        })
        .catch(async () => {
          const exact = await caches.match(event.request, { ignoreSearch: true });
          if (exact) return exact;
          const root = await caches.match('/');
          if (root) return root;
          return new Response(OFFLINE_HTML, {
            status: 503,
            headers: { 'Content-Type': 'text/html; charset=utf-8' },
          });
        })
    );
    return;
  }

  // Network-First for live snapshot/widget API with JSON 503 fallback (never undefined!)
  if (isLiveApi) {
    event.respondWith(
      fetch(event.request)
        .then((res) => {
          safeCachePut(event, event.request, res);
          return res;
        })
        .catch(async () => {
          const cached = await caches.match(event.request);
          if (cached) return cached;
          return new Response(JSON.stringify({ offline: true }), {
            status: 503,
            headers: { 'Content-Type': 'application/json; charset=utf-8' },
          });
        })
    );
    return;
  }

  // Cache-First for immutable hashed Vite assets, icons, and manifest
  if (
    url.pathname.startsWith('/assets/') ||
    url.pathname.startsWith('/icons/') ||
    url.pathname === '/manifest.webmanifest'
  ) {
    event.respondWith(
      caches.match(event.request).then(
        (cached) =>
          cached ||
          fetch(event.request)
            .then((res) => {
              safeCachePut(event, event.request, res);
              return res;
            })
            .catch(() => new Response('', { status: 504 }))
      )
    );
  }
});
