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
      signal:name === 'tabs_state' ? AbortSignal.timeout?.(4000) : undefined,
      headers:{'Content-Type':'application/json',Authorization:'Bearer tailnet'},
      body:JSON.stringify({name,args})});
    if (!response.ok) throw Error('Muninn server could not complete this action.');
    return response.json();
  }
  let current, openedState, tabRead = 0;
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
  function showBrowse() {
    if (!current?.live || current.face !== 'yt') return;
    const tab = current;
    let page = pages.get(tab.id);
    if (!page || page.navigation !== tab.navigation) {
      page = window.Muninn.makeBrowseCards(tab, {
        capture:args=>call('browse',args), signIn, updateAccount, session:()=>session
      });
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
      case 'tab_new': {
        // The shared UI calls tabs_state immediately after opening a tab.
        // Consume this response once so Play needn't wait for another round trip.
        const result = await call(name,{...args,include_state:true});
        if (!result?.state) return result;
        openedState = result.state;
        return result.id;
      }
      case 'tabs_state': {
        const generation = ++tabRead;
        const snapshot = openedState;
        openedState = null;
        const state = snapshot || await call(name,args);
        if (generation !== tabRead) return null;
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
        if (name.startsWith('tab_')) {
          openedState = null;
          return call(name,args);
        }
        throw Error('Available in the Mac app only.');
    }
  }};
  if ('serviceWorker' in navigator) navigator.serviceWorker.register('/ui/sw.js');
})();
