// Cache only the desktop shell. Account windows, owner data and playback stay online.
const build = '__BUILD__';
const cacheName = 'muninn-desktop-'+build;
const shell = new Set(['', 'style.css', 'bridge.css', 'mobile.css', 'raven.png', 'icon-192.png','icon-512.png',
  'manifest.webmanifest', ...['lib','bridge','mobile','app','queue','comments','watch','updates','pages',
  'feed-graph','browse-custom','browse-cards','desktop-cards','organize','channels','search','boot'].map(f=>f+'.js')]
  .map(f=>'/ui/'+f+(/\.(js|css)$/.test(f)?'?v='+build:'')));
self.addEventListener('install', event => event.waitUntil((async () => {
  const cache = await caches.open(cacheName);
  await cache.addAll([...shell].map(path=>new Request(path,{redirect:'error',cache:'reload'})));
})()));
self.addEventListener('activate', event => event.waitUntil((async () => {
  for (const key of await caches.keys()) if (key.startsWith('muninn-desktop-') && key !== cacheName)
    await caches.delete(key);
  await self.clients.claim();
})()));
self.addEventListener('fetch', event => {
  const url = new URL(event.request.url);
  if (event.request.method === 'GET' && url.origin === self.location.origin && shell.has(url.pathname+url.search))
    event.respondWith((async()=>{
      const response=await fetch(event.request).catch(()=>null);
      if(response && response.status<500)return response;
      // Only fixed shell files can use an offline copy. Login redirects
      // and authorization failures must still reach the browser.
      return await caches.match(event.request) || response || Response.error();
    })());
});
