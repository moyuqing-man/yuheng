/* 玉衡手机端 Service Worker：只缓存 /m 壳文件与主界面静态资源，API 一律走网络（本地局域网直连，不缓存审批数据） */
const CACHE = 'yuheng-m-v4';
const SHELL = [
  '/m/', '/m/manifest.webmanifest', '/m/icon.svg',
  '/ui/app/index.html', '/ui/app/main.js', '/ui/app/firmware.js', '/ui/app/firmware.css',
  '/ui/app/styles/tokens.css', '/ui/app/styles/base.css', '/ui/app/styles/components.css', '/ui/app/styles/views.css',
  '/ui/app/core/api.js', '/ui/app/core/store.js', '/ui/app/core/dom.js', '/ui/app/core/format.js',
];

self.addEventListener('install', (e) => {
  e.waitUntil(caches.open(CACHE).then((c) => c.addAll(SHELL)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', (e) => {
  e.waitUntil(
    caches.keys().then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== 'GET') return;
  // API 与一次性链接请求永不缓存
  if (url.pathname.startsWith('/m/api/')) return;
  e.respondWith(
    fetch(e.request)
      .then((res) => {
        if (res && res.ok && SHELL.includes(url.pathname)) {
          const copy = res.clone();
          caches.open(CACHE).then((c) => c.put(e.request, copy)).catch(() => {});
        }
        return res;
      })
      .catch(() => caches.match(e.request).then((hit) => hit || caches.match('/m/')))
  );
});
