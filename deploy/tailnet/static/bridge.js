/* Desktop IPC adapter. All data and playback requests remain on this origin. */
(() => {
  'use strict';
  const lib = window.MuninnLib;
  const host = document.querySelector('#content');
  const view = document.createElement('section');
  view.id = 'youtube-browse';
  view.className = 'view view-internal';
  view.setAttribute('aria-label', 'Browse YouTube');
  view.hidden = true;
  host.prepend(view);
  const note = document.querySelector('.sidebar-note');
  if (note) note.lastChild.textContent = ' Stored on server';
  // Keep the desktop path validator. Only the validated local path is mapped
  // back onto the HTTPS origin. No desktop API credential enters this page.
  const validate = lib.mediaUrl;
  lib.mediaUrl = (playback, origin) => {
    if (origin !== location.origin) return null;
    const url = validate(playback, 'http://127.0.0.1', 'tailnet');
    if (!url) return null;
    const local = new URL(url);
    return origin + local.pathname;
  };
  lib.withToken = path => path || '';

  async function call(name, args) {
    const response = await fetch('/shell', {method:'POST', cache:'no-store',
      headers:{'Content-Type':'application/json',Authorization:'Bearer tailnet'},
      body:JSON.stringify({name,args})});
    if (!response.ok) throw Error('Muninn server could not complete this action.');
    return response.json();
  }
  let current;
  let session = {state:'unknown',active:false};
  lib.youtubeSessionLabel = value => value?.active ? 'YouTube sign-in is open on the server.' :
    value?.state === 'present' ? 'Signed in on the server. Home and Subscriptions use this session.' :
    value?.state === 'absent' ? 'YouTube is signed out on the server.' : 'YouTube session not yet verified.';
  function signIn() {
    const popup = window.open('/youtube/signin','muninn_youtube_signin','popup,width=840,height=960');
    if (!popup) throw Error('Allow pop-ups to open YouTube sign-in.');
    popup.focus();
  }
  function updateAccount(root) {
    const button = root.querySelector('.yt-account');
    if (!button) return;
    button.textContent = session.active ? 'Sign-in in progress…' :
      session.state === 'present' ? 'Manage account' : 'Sign in to YouTube';
    button.disabled = session.active;
    button.title = lib.youtubeSessionLabel(session);
  }
  const pages = new Map();
  function node(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text) el.textContent = text;
    return el;
  }
  function action(label, run, cls) {
    const btn = node('button',cls,label);
    btn.type = 'button';
    btn.addEventListener('click',run);
    return btn;
  }
  function makePage(tab) {
    const M = window.Muninn;
    const root = node('div','browse-native');
    const header = node('header','browse-native-header');
    const form = node('form','yt-query');
    form.setAttribute('role','search');
    const query = node('input');
    query.type = 'search';
    query.placeholder = 'Search YouTube';
    query.setAttribute('aria-label',query.placeholder);
    query.maxLength = 200;
    query.value = tab.query || '';
    const search = node('button','primary','Search');
    search.type = 'submit';
    form.append(query,search);
    form.addEventListener('submit', event => {
      event.preventDefault();
      const q = query.value.trim();
      if (!q) return;
      query.blur();
      if (/^(?:https?:\/\/)?(?:(?:www|m)\.)?(?:youtube\.com|youtu\.be)\//i.test(q)) {
        M.go(q.replace(/^http:/i,'https:'));
      } else M.go('https://www.youtube.com/results?search_query=' + encodeURIComponent(q));
    });
    header.append(node('h1','h1','YouTube'),form);
    const filters = node('nav','browse-native-filters');
    filters.setAttribute('aria-label','YouTube feeds');
    for (const [kind,label,path] of [['home','Home',''],['subscriptions','Subscriptions','feed/subscriptions']]) {
      const btn = action(label,()=>M.go('https://www.youtube.com/'+path));
      btn.setAttribute('aria-pressed',String(tab.kind === kind));
      filters.append(btn);
    }
    filters.append(action('Sign in to YouTube',()=>{
      try { signIn(); } catch (e) { M.flash('error',e.message); }
    },'yt-account'));
    const title = node('h2','h2',tab.kind === 'search' ? 'Results for “'+tab.query+'”' :
      tab.kind === 'home' ? 'Home' : tab.title);
    const status = node('p','muted');
    status.setAttribute('role','status');
    const heading = node('div','browse-native-section-head');
    heading.append(title,status);
    const grid = node('div','browse-native-grid');
    const more = action('Show more',()=>load(true),'yt-more');
    more.hidden = true;
    root.append(header,filters,heading,grid,more);
    updateAccount(root);

    const seen = new Set();
    function append(items) {
      for (const row of items) {
        const vid = row.video_id;
        if (!/^[\w-]{11}$/.test(vid) || seen.has(vid)) continue;
        seen.add(vid);
        const card = M.videoCard({...row,thumb_url:'/thumb/'+vid}, v=>M.openVideo(v.video_id));
        const img = card.querySelector('img');
        if (img) img.loading = 'lazy';
        const channel = card.querySelector('.vchan');
        const item = node('article','yt-result');
        item.append(card);
        if (channel && row.channel && /^UC[\w-]{22}$/.test(row.channel_id)) {
          const by = action(row.channel,ev=>{
            ev.preventDefault(); ev.stopPropagation(); M.openChannel(row.channel_id);
          },'vchan yt-byline');
          by.title = 'Open '+row.channel;
          // Keep the channel button outside the video's anchor.
          channel.remove();
          item.append(by);
        }
        window.MuninnMobile?.addActions(item,row);
        grid.append(item);
      }
    }
    async function recent() {
      // Signed-out YouTube Home can be empty. Use real saved captures and
      // label the source explicitly, separate from a live recommendation feed.
      const history = await M.api('GET','/api/feeds?limit=30');
      const hit = history.find(f=>f.count && ['search','related','channel'].includes(f.kind));
      if (!hit) return;
      const snapshot = await M.api('GET','/api/feeds/'+hit.id);
      append(snapshot.items || []);
      if (seen.size) {
        title.textContent = hit.kind === 'search' && hit.query ? 'Recent search · '+hit.query : 'Recently captured';
        status.textContent = lib.relTime(hit.captured_at);
      }
    }
    async function load(extend) {
      more.disabled = true;
      status.textContent = extend ? 'Loading more…' : 'Loading videos…';
      try {
        const data = await call('browse',{id:tab.id,navigation:tab.navigation,more:extend});
        if (data.channel) title.textContent = data.channel;
        append(data.items);
        more.hidden = !data.more;
        if (seen.size) {
          const source = data.desktop ? 'From desktop · '+lib.relTime(data.desktop)+' · ' :
            data.cached ? 'Saved capture · ' : '';
          status.textContent = source + seen.size + ' videos';
        } else {
          status.textContent = data.failed ? 'Unable to load YouTube. Use Reload to retry.' :
            tab.kind === 'subscriptions' ? (session.state === 'present' ?
              'No subscription videos found.' : 'Sign in to YouTube to load your subscriptions.') :
            tab.kind === 'home' ? 'No recommendations yet. Search YouTube above.' : 'No videos found.';
          if (tab.kind === 'home' && session.state !== 'present') await recent();
        }
      } catch {
        status.textContent = 'Could not load videos. Use Reload to retry.';
      } finally { more.disabled = false; }
    }
    load(false);
    return {root,navigation:tab.navigation};
  }
  function showBrowse() {
    if (!current?.live || current.face !== 'yt') return;
    const tab = current;
    let page = pages.get(tab.id);
    if (!page || page.navigation !== tab.navigation) {
      page = makePage(tab);
      pages.set(tab.id, page);
    }
    if (view.firstChild === page.root) return;
    if (view.firstChild) view.firstChild.savedScroll = view.scrollTop;
    view.replaceChildren(page.root);
    view.scrollTop = page.root.savedScroll || 0;
  }
  window.__TAURI_INTERNALS__ = {async invoke(name,args) {
    switch (name) {
      case 'app_boot': return {token:'tailnet',platform:'linux',version:'0.2.39'};
      case 'trust_status': return {state:'trusted'};
      case 'layout':
        view.style.top = Math.max(0,args.y-host.getBoundingClientRect().top)+'px';
        return;
      case 'native_visible':
        view.hidden = !args.visible;
        if (args.visible) showBrowse();
        return;
      case 'tabs_state': {
        const state = await call(name,args);
        if (state.youtube) {
          if (state.youtube.epoch !== session.epoch) pages.clear();
          const changed = state.youtube.state !== session.state || state.youtube.active !== session.active;
          session = state.youtube;
          if (changed) for (const page of pages.values()) updateAccount(page.root);
        }
        current = state.tabs.find(tab => tab.id === state.active);
        for (const id of pages.keys()) if (!state.tabs.some(t => t.id === id)) pages.delete(id);
        if (!view.hidden) showBrowse();
        return state;
      }
      case 'updater_status': case 'updater_check':
        return {state:'unavailable',reason:'This version is updated on the server.'};
      case 'youtube_session_status': return call('youtube_session_status');
      case 'signin_popup': return signIn();
      default:
        if (name.startsWith('tab_')) return call(name,args);
        throw Error('Available in the Mac app only.');
    }
  }};
  if ('serviceWorker' in navigator) navigator.serviceWorker.register('/ui/sw.js');
})();
