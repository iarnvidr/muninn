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
    await M.start();
    // Owner-configured desktop builds only. Publish video fields, never session state.
    if (boot?.mirror_feeds && !window.MuninnMobile) {
      const sent = {}, requested = {};
      async function mirror() {
        try {
          if (M.offline || M.settings?.offline_mode !== false ||
              (await M.invoke('youtube_session_status')).state !== 'present') return;
          for (const kind of ['home','subscriptions']) {
            const feed = await M.api('GET','/api/feeds/latest?kind='+kind).catch(()=>null);
            const stamp = feed?.captured_at || 0;
            if (feed?.items?.length && stamp > (sent[kind] || 0)) {
              const items = feed.items.slice(0,200).map(({video_id,title,channel,channel_id,
                published_text,view_text,duration_seconds}) =>
                ({video_id,title,channel,channel_id,published_text,view_text,duration_seconds}));
              await M.api('POST','/api/social/desktop/'+kind,{captured_at:stamp,items});
              sent[kind] = stamp;
            }
            if (Date.now()-Math.max(stamp, requested[kind] || 0) > 1800000) {
              requested[kind] = Date.now();
              await M.api('POST','/api/feeds/refresh',{kind});
            }
          }
        } catch { /* Retry when the desktop and tailnet are online together. */ }
        finally { setTimeout(mirror,60000); }
      }
      mirror();
    }
    if (window.MuninnMobile) {
      const params = new URLSearchParams(location.search);
      const shared = params.get('share_url') || params.get('share_text') || '';
      const match = shared.match(/https:\/\/(?:[a-z0-9-]+\.)*(instagram|tiktok)\.com\/[^\s]+/i);
      const section = match ? match[1].toLowerCase() : params.get('library');
      if (params.has('share_url') || params.has('share_text')) history.replaceState(history.state,'',location.pathname);
      if (section==='instagram' || section==='tiktok') {
        M.librarySection=section;
        M.page='library';
        M.render();
        if (!match && params.get('feed')==='1') document.querySelector('.social-live')?.click();
        if (match) {
          const field = document.querySelector('.social input[type=url]');
          if (field) field.value=match[0];
        }
      } else if (shared) M.flash('info','Share an Instagram or TikTok link to the social library.');
    }
  })();
})();
