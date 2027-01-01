/* Muninn UI start-up: pick the token (app_boot, URL hash or session), load the
 * development mock only for ?mock=1 outside the app, then start the shell. */
(function () {
  'use strict';
  const M = window.Muninn;

  function loadScript(src) {
    return new Promise((resolve, reject) => {
      const s = document.createElement('script');
      s.src = src;
      s.onload = resolve;
      s.onerror = () => reject(new Error('could not load ' + src));
      document.head.append(s);
    });
  }

  function hashToken() {
    const m = /(?:^#|&)token=([^&]*)/.exec(location.hash);
    return m ? decodeURIComponent(m[1]) : null;
  }

  (async function main() {
    const fromHash = hashToken();
    if (fromHash) {
      try { sessionStorage.setItem('muninn.token', fromHash); } catch (e) { /* ignore */ }
      history.replaceState(null, '', location.pathname + location.search);   // the token does not stay in the URL
    }
    // The mock exists only for plain-browser testing; the real app never loads it.
    if (!window.__TAURI_INTERNALS__ && /[?&]mock=1(&|$)/.test(location.search)) {
      try { await loadScript('/ui/mock.js'); } catch (e) { console.error(e); }
    }
    let boot = null;
    try { boot = await M.invoke('app_boot'); } catch (e) { /* not in the app */ }
    let stored = null;
    try { stored = sessionStorage.getItem('muninn.token'); } catch (e) { /* ignore */ }
    M.token = (boot && boot.token) || fromHash || stored;
    M.boot = boot;
    if (!M.token) M.flash('error', 'No access token. Open Muninn from the app.', 60000);
    // The Social viewer has its own data source. Mount it while the initial
    // YouTube tab-state request is in flight, even if that service is slow.
    const started = M.start();
    if (boot?.social_origin || M.token==='tailnet') {
      let warmedAt = 0;
      const warmFeeds = () => {
        if (document.hidden || M.offline || M.settings?.offline_mode || Date.now()-warmedAt < 60000) return;
        warmedAt = Date.now();
        M.api('POST','/api/social/warm',{}).catch(()=>{});
      };
      document.addEventListener('visibilitychange',warmFeeds);
      document.querySelector('#sidebar [data-page=social]')?.addEventListener('pointerenter',warmFeeds);
      started.then(warmFeeds,()=>{});
    }
    if (window.MuninnMobile || M.token==='tailnet') {
      const params = new URLSearchParams(location.search);
      const shared = params.get('share_url') || params.get('share_text') || '';
      const link = shared.match(/https:\/\/[^\s]+/i)?.[0];
      const section = params.get('library');
      const providers=['instagram','tiktok','youtube'];
      const feed=params.get('feed')==='1'?section:params.get('feed');
      if (params.has('share_url') || params.has('share_text')) history.replaceState(history.state,'',location.pathname);
      if (shared || params.has('video') || params.has('post')) {
        const target = shared ? link : location.href;
        await started;
        if (!target || !await M.openMediaLink(target)) M.flash('info','Unsupported media link.');
      } else if (providers.includes(feed)) {
        M.socialStart=feed;
        M.page='social';
        M.render();
      } else if (['all','social',...providers].includes(section)) {
        // Old Social library bookmarks open the same workspace as Library.
        M.librarySection='videos';
        M.page='library';
        M.render();
      }
    }
    await started;
  })();
})();
