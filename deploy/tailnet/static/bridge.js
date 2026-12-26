/* Desktop IPC adapter. All data and playback requests remain on this origin. */
(() => {
  'use strict';
  const lib = window.MuninnLib;
  const host = document.querySelector('#content');
  const view = document.createElement('canvas');
  view.id = 'youtube-viewport';
  view.tabIndex = 0;
  view.setAttribute('aria-label', 'YouTube on Muninn server');
  view.hidden = true;
  host.prepend(view);
  const ctx = view.getContext('2d', {alpha:false});
  const keyboard = document.createElement('input');
  keyboard.id = 'youtube-keyboard';
  keyboard.tabIndex = -1;
  keyboard.autocomplete = 'off';
  keyboard.setAttribute('aria-label', 'Type in YouTube');
  host.append(keyboard);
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
  let active = null, shown = false, drawing = false, timer, lastInput = Date.now();
  function schedule(ms = 0) {
    clearTimeout(timer);
    if (shown && active && !document.hidden) timer = setTimeout(draw, ms);
  }
  async function draw() {
    if (drawing || !shown || !active || document.hidden) return;
    drawing = true;
    const id = active;
    const w = view.clientWidth, h = view.clientHeight;
    const idle = Date.now() - lastInput;
    let delay = idle < 1800 ? 100 : idle < 10000 ? 500 : 2500;
    try {
      const response = await fetch('/frame?' + new URLSearchParams({id,w,h}), {cache:'no-store'});
      if (!response.ok || response.status === 204) return;
      const frame = await createImageBitmap(await response.blob());
      if (shown && active === id) {
        if (view.width !== frame.width || view.height !== frame.height) {
          view.width = frame.width;
          view.height = frame.height;
        }
        ctx.drawImage(frame, 0, 0);
      }
      frame.close();
    } catch { delay = 1500; }
    finally { drawing = false; schedule(delay); }
  }
  document.addEventListener('visibilitychange', () => schedule());
  let pending = Promise.resolve();
  function input(kind, data) {
    const id = active;
    if (!shown || !id) return;
    lastInput = Date.now();
    pending = pending.then(() => active === id && shown && call('input', {id,kind,...data}))
      .then(editing => {
        if (kind === 'click' && !editing) keyboard.blur();
        schedule();
      }).catch(() => schedule(500));
  }
  function position(event) {
    const box = view.getBoundingClientRect();
    return {x:Math.floor((event.clientX-box.left)*view.width/box.width),
      y:Math.floor((event.clientY-box.top)*view.height/box.height)};
  }
  view.addEventListener('click', event => {
    if (event.pointerType === 'touch') keyboard.focus({preventScroll:true});
    else view.focus();
    input('click',position(event));
  });
  let scroll = 0, wheelTimer;
  function wheel(point, dy) {
    scroll += dy;
    if (!wheelTimer) wheelTimer = setTimeout(() => {
      input('scroll',{...point,dy:Math.round(scroll)});
      scroll = 0; wheelTimer = null;
    },70);
  }
  view.addEventListener('wheel', e => {
    e.preventDefault(); wheel(position(e),e.deltaY * (e.deltaMode === 1 ? 18 : 1));
  },{passive:false});
  let previous;
  view.addEventListener('touchstart', e => { previous = position(e.touches[0]); });
  view.addEventListener('touchmove', e => {
    e.preventDefault();
    const point = position(e.touches[0]);
    wheel(point,previous.y-point.y); previous = point;
  },{passive:false});
  keyboard.addEventListener('input', () => {
    if (keyboard.value) input('text',{text:keyboard.value});
    keyboard.value = '';
  });
  for (const element of [view,keyboard]) {
    element.addEventListener('keydown', e => {
      if (e.isComposing || e.metaKey || e.ctrlKey || e.altKey) return;
      const key = e.key;
      if (key.length === 1 && element === keyboard) return;
      if (key.length === 1) input('text',{text:key});
      else if (/^(Enter|Tab|Backspace|Delete|Escape|Arrow(Up|Down|Left|Right)|Home|End|PageUp|PageDown)$/.test(key))
        input('key',{key});
      else return;
      e.preventDefault(); e.stopPropagation();
    });
    element.addEventListener('paste', e => {
      e.preventDefault(); input('text',{text:e.clipboardData.getData('text').slice(0,2048)});
    });
  }
  window.__TAURI_INTERNALS__ = {async invoke(name,args) {
    switch (name) {
      case 'app_boot': return {token:'tailnet',platform:'linux',version:'0.2.39'};
      case 'trust_status': return {state:'trusted'};
      case 'layout': view.style.top = Math.max(0,args.y-host.getBoundingClientRect().top)+'px';
        view.style.height = args.h+'px'; schedule(); return;
      case 'native_visible':
        shown = args.visible;
        view.hidden = !shown;
        if (!shown) keyboard.blur();
        schedule(); return;
      case 'tabs_state': {
        const state = await call(name,args);
        if (state.active !== active) {
          active = state.active;
          ctx.clearRect(0,0,view.width,view.height);
          schedule();
        }
        return state;
      }
      case 'updater_status': case 'updater_check':
        return {state:'unavailable',reason:'This version is updated on the server.'};
      case 'youtube_session_status': return {state:'unknown'};
      case 'signin_popup': return window.Muninn.newTab('https://www.youtube.com/');
      default:
        if (name.startsWith('tab_')) return call(name,args);
        throw Error('Available in the Mac app only.');
    }
  }};
  if ('serviceWorker' in navigator) navigator.serviceWorker.register('/ui/sw.js');
})();
