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
      const match = shared.match(/https:\/\/(?:[a-z0-9-]+\.)*(instagram|tiktok)\.com\/[^\s]+/i);
      const section = match ? match[1].toLowerCase() : params.get('library');
      if (params.has('share_url') || params.has('share_text')) history.replaceState(history.state,'',location.pathname);
      if (section==='social' || section==='instagram' || section==='tiktok') {
        const saved = params.get('post');
        if (!shared && /^[a-f0-9]{32}$/.test(saved || '')) M.socialPost = saved;
        const feed = section!=='social' && !M.socialPost && !match && params.get('feed')==='1';
        const inline=section==='social' && params.get('tab')==='library';
        if (inline) M.socialStart='library';
        else if (feed) M.socialStart=section;
        else M.librarySection='social';
        M.page=feed || inline ? 'social' : 'library';
        M.render();
        if (match) {
          const field = document.querySelector('.social input[type=url]');
          if (field) field.value=match[0];
        }
      } else if (shared) M.flash('info','Share an Instagram or TikTok link to the social library.');
    }
    await started;
  })();
})();
