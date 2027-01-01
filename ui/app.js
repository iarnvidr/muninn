/* Muninn UI shell: tab strip, toolbar, sidebar, the content-area view switch,
 * native web view layout reporting, status area, Restore view.
 * Plain classic scripts, no build step. Other files extend window.Muninn:
 *   watch.js (Watch view), pages.js (internal pages), boot.js (start-up). */
(function () {
  'use strict';
  const L = window.MuninnLib;
  const M = window.Muninn = {
    L,
    token: null,
    origin: location.origin,
    isMock: false,
    page: null,                       // internal page name, or null = Browse
    tabs: { rev: -1, active: null, warm: 3, list: [] },
    setup: null, tools: null, trust: null, offline: false,
    pages: {},                        // filled by pages.js: name -> { title, mount(el), unmount() }
    organization: { tab_groups: {}, collections: {}, tags: {} },
    settings: {},
  };
  M.tabIndicator = 'icons';
  M.workspaceEdge='side';
  M.joinMenus=false;
  try {
    const saved=JSON.parse(localStorage.getItem('muninn.workspace'));
    if(saved?.edge==='top') M.workspaceEdge='top';
    M.joinMenus=saved?.joined===true;
  } catch {}
  M.menuLayout=()=>{
    const edge=M.settings.tab_layout==='vertical'?'side':'top';
    return M.workspaceEdge===edge && M.joinMenus?'joined-'+edge:M.workspaceEdge+'-'+edge;
  };
  M.setMenuLayout=async value=>{
    const [menu,tabs]=value.split('-');
    const layout=tabs==='side'?'vertical':'horizontal';
    if(layout!==M.settings.tab_layout)await M.setTabLayout(layout);
    M.workspaceEdge=menu==='joined'?tabs:menu;
    M.joinMenus=menu==='joined';
    try {localStorage.setItem('muninn.workspace',JSON.stringify({edge:M.workspaceEdge,joined:M.joinMenus}));} catch {}
    M.applyAppearance();
  };
  try { if (localStorage.getItem('muninn.tab-indicator') === 'color') M.tabIndicator = 'color'; } catch (_) {}
  M.setTabIndicator = mode => {
    M.tabIndicator = mode === 'color' ? 'color' : 'icons';
    try { localStorage.setItem('muninn.tab-indicator', M.tabIndicator); } catch (_) {}
    M.applyAppearance();
    renderTabs();
  };
  M.applyAppearance = () => {
    const theme=M.settings.theme || 'system', accent=M.settings.accent || 'blue';
    document.documentElement.dataset.theme=theme;
    document.documentElement.dataset.accent=accent;
    const tab_layout=M.settings.tab_layout === 'vertical' ? 'vertical' : 'horizontal';
    const app=document.getElementById('app'), strip=document.getElementById('tabstrip'), toggle=document.getElementById('tab-layout');
    if(app) { app.dataset.tabsLayout=tab_layout; app.dataset.tabIndicator=M.tabIndicator; }
    if(app){
      app.dataset.workspace=M.workspaceEdge;
      app.dataset.menuLayout=M.menuLayout();
      for(const button of document.querySelectorAll('#menu-layout [data-layout]')){
        button.setAttribute('aria-pressed',String(button.dataset.layout===app.dataset.menuLayout));
      }
    }
    M.syncTabsResizer?.();
    strip?.setAttribute('aria-orientation',tab_layout==='vertical'?'vertical':'horizontal');
    if(toggle) {
      const label=tab_layout==='vertical'?'Use horizontal tabs':'Use vertical tabs';
      toggle.setAttribute('aria-pressed',String(tab_layout==='vertical'));
      toggle.setAttribute('aria-label',label); toggle.title=label;
    }
    M.scheduleLayout?.();
    M.updateActiveJump?.();
    try { localStorage.setItem('muninn.appearance',JSON.stringify({theme,accent,tab_layout})); } catch(e) { /* private storage may be disabled */ }
  };
  try { const saved=JSON.parse(localStorage.getItem('muninn.appearance')||'null'); if(saved){M.settings={...M.settings,...saved};M.applyAppearance();} } catch(e) { /* ignore stale preferences */ }

  /* ------------------------------------------------------------------ DOM helpers */

  const $ = (sel, root) => (root || document).querySelector(sel);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));
  const PROPS = new Set(['value', 'checked', 'disabled', 'hidden', 'selected', 'readOnly', 'type', 'min', 'max', 'step']);

  function h(tag, props, ...kids) {
    const e = document.createElement(tag);
    if (props) {
      for (const k of Object.keys(props)) {
        const v = props[k];
        if (v == null || v === false) continue;
        if (k === 'class') e.className = v;
        else if (k === 'text') e.textContent = v;
        else if (k.startsWith('on') && typeof v === 'function') e.addEventListener(k.slice(2), v);
        else if (PROPS.has(k)) e[k] = v;
        else e.setAttribute(k, v === true ? '' : String(v));
      }
    }
    for (const kid of kids.flat()) {
      if (kid == null || kid === false) continue;
      e.append(kid instanceof Node ? kid : String(kid));
    }
    return e;
  }
  function setText(node, s) { s = s == null ? '' : String(s); if (node.textContent !== s) node.textContent = s; }
  function setCls(node, cls) { if (node.className !== cls) node.className = cls; }
  function setHidden(node, hidden) { if (node.hidden !== !!hidden) node.hidden = !!hidden; }
  function setAttr(node, name, value) { if (value == null || value === false) { if (node.hasAttribute(name)) node.removeAttribute(name); } else { const v = value === true ? '' : String(value); if (node.getAttribute(name) !== v) node.setAttribute(name, v); } }
  Object.assign(M, { $, $$, h, setText, setCls, setHidden, setAttr });

  /* ------------------------------------------------------------------ icons */

  const SVG = (inner, fill) => `<svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true" focusable="false" fill="${fill ? 'currentColor' : 'none'}" stroke="${fill ? 'none' : 'currentColor'}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${inner}</svg>`;
  const ICONS = {
    plus: SVG('<path d="M12 5v14M5 12h14"/>'),
    copy: SVG('<rect x="8" y="8" width="11" height="12" rx="2"/><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h3"/>'),
    back: SVG('<path d="M15 18l-6-6 6-6"/>'),
    forward: SVG('<path d="M9 18l6-6-6-6"/>'),
    reload: SVG('<path d="M21 12a9 9 0 1 1-3-6.7"/><path d="M21 3v6h-6"/>'),
    close: SVG('<path d="M7 7l10 10M17 7L7 17"/>'),
    browse: SVG('<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c3.2 3.4 3.2 14.6 0 18M12 3c-3.2 3.4-3.2 14.6 0 18"/>'),
    library: SVG('<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M10 9.5v5l4.5-2.5z"/>'),
    social: SVG('<rect x="6" y="3" width="12" height="18" rx="3"/><path d="M2 7v10M22 7v10M11 9v6l4-3z"/>'),
    instagram: SVG('<rect x="3" y="3" width="18" height="18" rx="5"/><circle cx="12" cy="12" r="4.25"/><circle cx="17.4" cy="6.8" r="1.15" stroke="none" fill="currentColor"/>'),
    tiktok: SVG('<path d="M13.2 2h3.5a5.4 5.4 0 0 0 5.2 5.2v3.5a9 9 0 0 1-5.2-1.6v6.5a6.6 6.6 0 1 1-7.9-6.5v3.6a3.1 3.1 0 1 0 4.4 2.9z"/>',true),
    feeds: SVG('<path d="M4 6h16M4 12h16M4 18h10"/>'),
    rules: SVG('<path d="M3 5h18l-7 8v6l-4 2v-8z"/>'),
    pulse: SVG('<path d="M3 12h4l3-8 4 16 3-8h4"/>'),
    settings: SVG('<path d="M4 7h9M19 7h1M4 17h1M11 17h9"/><circle cx="16" cy="7" r="2.2"/><circle cx="8" cy="17" r="2.2"/>'),
    collapse: SVG('<path d="M15 18l-6-6 6-6"/>'),
    expand: SVG('<path d="M9 18l6-6-6-6"/>'),
    moon: SVG('<path d="M20 13.5A8.5 8.5 0 1 1 10.5 4a6.7 6.7 0 0 0 9.5 9.5z"/>'),
    play: SVG('<path d="M7 4.5v15l12.5-7.5z"/>', true),
    download: SVG('<path d="M12 3v12m-4-4 4 4 4-4M4 17v4h16v-4"/>'),
    music: SVG('<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>'),
    alert: SVG('<path d="M12 9v5M12 17h.01M10.3 3.5 2.8 17h17.4l-8.7-17z"/>'),
    pause: SVG('<path d="M6.5 4.5h4v15h-4zM13.5 4.5h4v15h-4z"/>', true),
    volume: SVG('<path d="M4 9.5v5h4l5 4v-13l-5 4z" fill="currentColor"/><path d="M16.5 8.5a5 5 0 0 1 0 7"/>'),
    mute: SVG('<path d="M4 9.5v5h4l5 4v-13l-5 4z" fill="currentColor"/><path d="M17 9.5l5 5M22 9.5l-5 5"/>'),
    fullscreen: SVG('<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>'),
    pip: SVG('<rect x="3" y="4" width="18" height="16" rx="2"/><rect x="12" y="12" width="7" height="6" rx="1"/>'),
    loop: SVG('<path d="M4 8h13l-3-3M20 16H7l3 3M20 8v4M4 16v-4"/>'),
    theatre: SVG('<rect x="2" y="6" width="20" height="12" rx="1"/>'),
    fit: SVG('<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5M8 12h8"/>'),
    compatibility: SVG('<path d="M5 3h10l4 4v14H5zM15 3v5h4M8 14l2 2 5-5"/>'),
    skipBack: SVG('<path d="M5 8a8 8 0 1 1-1 8M5 3v5h5"/><text x="8" y="16" font-size="8" stroke="none" fill="currentColor">10</text>'),
    skipForward: SVG('<path d="M19 8a8 8 0 1 0 1 8M19 3v5h-5"/><text x="8" y="16" font-size="8" stroke="none" fill="currentColor">10</text>'),
    search: SVG('<circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/>'),
    tabs: SVG('<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16M3 9h6M3 14h6"/>'),
    dot: SVG('<circle cx="12" cy="12" r="4"/>', true),
    channel: SVG('<circle cx="12" cy="8.5" r="3.5"/><path d="M5 20c0-4 3-6 7-6s7 2 7 6"/>'),
  };
  function icon(name) { const s = document.createElement('span'); s.className = 'ico'; s.innerHTML = ICONS[name] || ''; return s; }
  function fillIcons(root) {
    for (const el of $$('[data-icon]', root)) {
      if (el.dataset.iconSet !== el.dataset.icon) { el.innerHTML = ICONS[el.dataset.icon] || ''; el.dataset.iconSet = el.dataset.icon; }
    }
  }
  Object.assign(M, { icon, fillIcons, ICONS });

  /* ------------------------------------------------------------------ Tauri IPC and the service API */

  function invoke(cmd, args) {
    const t = window.__TAURI_INTERNALS__;
    if (!t || !t.invoke) return Promise.reject('Not running inside the Muninn app');
    try { return Promise.resolve(t.invoke(cmd, args)); } catch (e) { return Promise.reject(e); }
  }
  M.invoke = invoke;

  function errText(e) {
    if (e == null) return 'Unknown error';
    if (typeof e === 'string') return e;
    return e.message || String(e);
  }
  M.errText = errText;

  class ApiError extends Error {
    constructor(message, status, data) { super(message); this.status = status; this.data = data; }
  }
  M.ApiError = ApiError;

  async function api(method, path, body, opts) {
    opts = opts || {};
    const headers = { Authorization: 'Bearer ' + (M.token || '') };
    const init = { method, headers };
    if (body !== undefined) { headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    if (opts.keepalive) init.keepalive = true;
    if (opts.signal) init.signal = opts.signal;
    if (opts.priority) init.priority = opts.priority;
    let res;
    try { res = await fetch(path, init); } catch (e) {
      if (opts.signal?.aborted) throw e;
      setOffline(true);
      throw new ApiError('Muninn service not reachable', 0);
    }
    setOffline(false);
    let data = null;
    const text = await res.text();
    try { data = text ? JSON.parse(text) : null; } catch (e) { data = null; }
    if (!res.ok || (data && !Array.isArray(data) && data.ok === false)) {
      throw new ApiError((data && data.error) || res.statusText || ('HTTP ' + res.status), res.status, data);
    }
    return data;
  }
  M.api = api;
  M.url = (path) => L.withToken(path, M.token);

  function setOffline(v) {
    if (M.offline !== v) {
      M.offline = v;
      renderStatus();
      if (!v && M.settings?.offline_mode === false) tabTitles.reconnect();
    }
  }

  /* ------------------------------------------------------------------ confirm dialog */

  M.confirm = function (message, okLabel, danger) {
    return new Promise((resolve) => {
      const d = $('#confirm');
      $('#confirm-msg').textContent = message;
      const ok = $('#confirm-ok');
      ok.textContent = okLabel || 'OK';
      ok.className = danger === false ? 'primary' : 'danger';
      d.returnValue = '';
      const onClose = () => { d.removeEventListener('close', onClose); resolve(d.returnValue === 'ok'); };
      d.addEventListener('close', onClose);
      M.coverNative(true);
      d.addEventListener('close', () => M.coverNative(false), { once: true });
      d.showModal();
      $('#confirm-cancel').focus();
    });
  };

  /* ------------------------------------------------------------------ status area (fixed size) */

  const status = { kind: null, text: '', timer: null, action: null };

  /** A transient message in the toolbar status area. kind: info | error */
  M.flash = function (kind, text, ms) {
    clearTimeout(status.timer);
    status.kind = kind; status.text = text;
    renderStatus();
    status.timer = setTimeout(() => { status.kind = null; status.text = ''; renderStatus(); }, ms || (kind === 'error' ? 7000 : 3500));
  };
  M.flashError = (e) => {
    if (e instanceof ApiError && e.status === 0) return;   // the offline banner says it
    M.api('POST', '/api/logs', { event: 'ui.error', message: errText(e) }).catch(() => {});
    M.flash('error', errText(e));
  };
  window.addEventListener('error', (event) => {
    M.api('POST', '/api/logs', { event: 'ui.unhandled', message: event.message || 'Unhandled script error' }).catch(() => {});
  });
  window.addEventListener('unhandledrejection', (event) => {
    M.api('POST', '/api/logs', { event: 'ui.unhandled', message: errText(event.reason) }).catch(() => {});
  });

  function renderStatus() {
    const el = $('#status');
    let kind = 'none', text = '', action = null, progress = null;
    const banner = L.statusBanner(M.setup, M.trust);
    if (status.kind) { kind = status.kind; text = status.text; }
    else if (M.offline) { kind = 'error'; text = 'Cannot reach the Muninn service. Retrying...'; }
    else if (M.settings?.offline_mode) { kind = 'info'; text = 'Offline mode · cached content only'; action = 'Reconnect'; }
    else if (banner) { kind = banner.kind; text = banner.text; action = banner.action; progress = banner.progress; }
    setAttr(el, 'data-kind', kind);
    setText($('#status-text'), text);
    setAttr($('#status-text'), 'title', text || null);
    const btn = $('#status-action');
    setHidden(btn, !action);
    if (action) setText(btn, action);
    status.action = action ? (M.settings?.offline_mode ? 'reconnect' : banner?.kind) : null;
    if (banner?.kind === 'error' && banner.action === 'settings') status.action = 'settings';
    const fill = $('#status-fill');
    const bar = fill.parentNode;
    const showBar = kind === 'setup' && !status.kind;
    bar.dataset.on = showBar ? '1' : '0';
    bar.dataset.indeterminate = showBar && progress == null ? '1' : '0';
    fill.style.width = progress == null ? '' : Math.round(progress * 100) + '%';
  }

  $('#status-action').addEventListener('click', async () => {
    if (status.action === 'settings') { M.page = 'settings'; M.render(); return; }
    if (status.action === 'reconnect') {
      try { M.settings = await api('PUT', '/api/settings', {offline_mode:false}); tabTitles.reconnect(true); render(); renderStatus(); }
      catch (e) { M.flash('error',errText(e)); }
      return;
    }
    if (status.action !== 'trust' && status.action !== 'error') return;
    M.trust = { state: 'installing' };
    renderStatus();
    try { await invoke('trust_install'); } catch (e) { M.flash('error', 'Could not install trust: ' + errText(e)); }
    pollSystemNow();
  });

  /* ------------------------------------------------------------------ system poll (setup + trust) */

  let sysTimer = null;
  async function pollSystem() {
    clearTimeout(sysTimer);
    try { const r = await api('GET', '/api/setup'); M.setup = r && r.setup; M.tools = r && r.tools; } catch (e) { /* offline banner */ }
    try { M.trust = await invoke('trust_status'); } catch (e) { M.trust = null; }
    try { const offline=M.settings?.offline_mode,developer=L.developerMode(M.settings); M.settings = await api('GET', '/api/settings'); M.applyAppearance(); M.watch?.applySettings(); if(offline!==M.settings.offline_mode||developer!==L.developerMode(M.settings))render(); } catch (e) { /* keep the last playback policy */ }
    await M.refreshOrganization().catch(() => {});
    M.refreshFeatured?.();
    renderStatus();
    const busy = (M.setup && ['installing', 'updating', 'starting'].includes(M.setup.phase)) || (M.trust && M.trust.state === 'installing');
    sysTimer = setTimeout(pollSystem, busy ? 1000 : (M.trust && M.trust.state === 'needed' ? 4000 : 10000));
  }
  function pollSystemNow() { clearTimeout(sysTimer); return pollSystem(); }
  M.pollSystemNow = pollSystemNow;

  /* ------------------------------------------------------------------ tabs */

  function activeTab() { return M.tabs.list.find((t) => t.id === M.tabs.active) || null; }
  M.activeTab = activeTab;
  // Negative ids belong to this window. Native commands only accept server tab ids.
  const postTabs = new Map();
  let nextPostTab = -1;
  function mergedTabs(tabs) {
    return [...(tabs || []), ...postTabs.values()];
  }
  M.openPost = post => {
    const previous = {page:M.page, tab:M.tabs.active};
    let tab = [...postTabs.values()].find(t => t.post.id === post.id);
    if (!tab) {
      tab = {id:nextPostTab--, face:'watch', state:'live', post, url:post.url,
        title:post.caption?.trim().slice(0,100) || post.author || post.platform};
      postTabs.set(tab.id, tab);
      M.tabs.list.push(tab);
    } else tab.post = post;
    M.watchReturns ??= new Map();
    if (previous.page || previous.tab !== tab.id) M.watchReturns.set(tab.id,previous);
    return M.activateTab(tab.id);
  };

  let tabPollTimer = null, tabPolling = false, lastHandoffRev = 0, lastMediaFingerprint = '', lastTitleFingerprint = '';
  let tabRead = 0;
  async function pollTabs() {
    if (tabPolling) return;
    tabPolling = true;
    const generation = ++tabRead;
    clearTimeout(tabPollTimer);
    try {
      const s = await invoke('tabs_state');
      // Desktop app links are consumed by this read, even if a newer poll wins.
      if(s?.player_links?.length) {
        void (async()=>{
          for(const url of s.player_links) {
            if(!await M.openMediaLink(url))M.flash('info','Unsupported media link.');
          }
        })().catch(M.flashError);
      }
      // An explicit open/activate can complete while an older read is in flight.
      if (generation !== tabRead) return;
      const mediaFingerprint = s ? L.tabMediaFingerprint(s.tabs) : '';
      const titleFingerprint = JSON.stringify((s?.tabs || []).map(t => [t.id, t.title, t.saved_title, t.channel, t.channel_title]));
      if (s && s.rev !== M.tabs.rev) {
        if ((s.handoff_rev || 0) > lastHandoffRev) {
          lastHandoffRev = s.handoff_rev;
          if (postTabs.has(M.tabs.active)) M.tabs.active=null;
          M.watch?.prepareBackground(s.active);
          M.page = null;
        }
        M.tabs.rev = s.rev;
        if (!postTabs.has(M.tabs.active))
          M.tabs.active = s.active == null ? null : s.active;
        M.tabs.warm = s.warm_tabs || M.tabs.warm;
        M.tabs.list = mergedTabs(s.tabs);
        lastTitleFingerprint = titleFingerprint;
        lastMediaFingerprint = mediaFingerprint;
        render();
        M.watch?.mediaStateChanged?.(M.tabs.list);
      } else if (s && (mediaFingerprint !== lastMediaFingerprint || titleFingerprint !== lastTitleFingerprint)) {
        // Download progress and eviction do NOT change the browser-tab revision.
        // Refresh just the tab badges, without resetting the active player.
        lastTitleFingerprint = titleFingerprint;
        lastMediaFingerprint = mediaFingerprint;
        M.tabs.list = mergedTabs(s.tabs);
        renderTabs();
        M.watch?.mediaStateChanged?.(M.tabs.list);
      } else if (s) {
        tabTitles.hydrate(M.tabs.list);
      }
    } catch (e) { /* the shell is starting or gone; keep trying */ }
    if (generation !== tabRead) return;
    tabPolling = false;
    tabPollTimer = setTimeout(pollTabs, document.hidden ? 2500 : (activeTab()?.face === 'watch' ? 1200 : 500));
  }
  function refreshTabs() { clearTimeout(tabPollTimer); tabPolling = false; return pollTabs(); }
  M.refreshTabs = refreshTabs;

  async function cmd(name, args) {
    try { const r = await invoke(name, args); await refreshTabs(); return r; }
    catch (e) { M.flash('error', errText(e)); refreshTabs(); return undefined; }
  }

  M.activateTab = async function (id) {
    M.watch?.prepareBackground(id);
    M.page = null;
    if (postTabs.has(id)) { M.tabs.active=id; render(); return; }
    if (id !== M.tabs.active) { M.tabs.active = id; render(); await cmd('tab_activate', { id }); }
    else render();
  };
  M.closeTab = async function (id) {
    M.watch?.closeTab(id);
    const list = M.tabs.list.filter(t => t.id !== id);
    let successor;
    if (id === M.tabs.active) {
      const visible = M.orderedTabs().filter(t => t.id === id || !M.organization.tab_groups[M.tabGroup(t.id)]?.collapsed);
      const index = visible.findIndex(t => t.id === id);
      successor = (visible[index + 1] || visible[index - 1])?.id;
      if (successor == null) {
        const nativeIndex = M.tabs.list.findIndex(t => t.id === id);
        successor = list[Math.min(nativeIndex, list.length - 1)]?.id;
      }
      M.tabs.active = successor ?? null;
    }
    const local = postTabs.delete(id);
    M.watchReturns?.delete(id);
    M.tabs.list = list;
    render();
    if (!local) await cmd('tab_close', { id, successor:postTabs.has(successor)?undefined:successor });
    else if (successor != null && !postTabs.has(successor)) await cmd('tab_activate',{id:successor});
  };
  M.newTab = async function (url) {
    M.watch?.prepareBackground();
    M.page = null;
    if (postTabs.has(M.tabs.active)) M.tabs.active = null;
    const args = url ? { url } : {};
    const id = await cmd('tab_new', args);
    render();
    if (!url) { const a = $('#address'); a.focus(); a.select(); }
    return id;
  };
  M.hibernateTab = async function (id) {
    const t = M.tabs.list.find((x) => x.id === id);
    if (!t) return;
    if (!L.canHibernate(t)) { M.flash('info', t.face === 'watch' ? 'A video tab has nothing to put to sleep' : (t.state === 'restoring' ? 'That tab is waking up' : 'That tab is already asleep')); return; }
    await cmd('tab_hibernate', { id });
    M.flash('info', 'Put to sleep: ' + L.tabTitle(t));
  };
  M.go = async function (input) {
    input = String(input || '').trim();
    if (!input) return;
    if (await M.openMediaLink?.(input)) return;
    if (postTabs.has(M.tabs.active)) return M.newTab(input);
    M.page = null;
    let tab = activeTab();
    let id = tab && tab.id;
    if (!tab) { id = await invoke('tab_new', {}).catch((e) => { M.flash('error', errText(e)); return null; }); if (id == null) return; }
    addrPending = { tabId: id, url: tab ? tab.url : '', until: Date.now() + 4000 };
    render();
    M.watch?.prepareBackground();
    await cmd('tab_go', { id, input });
  };
  /** Local cards preserve the browsing tab and open a dedicated player tab. */
  M.openVideo = async function (videoId, background) {
    if (!videoId) return;
    if (background && activeTab()?.post) {
      const parent=M.tabs.list.find(t=>!t.post);
      if (parent) return cmd('tab_open_video',{id:parent.id,video_id:videoId,background:true});
      background=false;
    }
    if (!background) {const previous={page:M.page,tab:M.tabs.active};const id=await M.newTab('https://www.youtube.com/watch?v='+encodeURIComponent(videoId));M.watchReturns=M.watchReturns||new Map();if(!M.watchReturns.has(id))M.watchReturns.set(id,previous);renderToolbar();return id;}
    let tab = activeTab();
    let id = tab && tab.id;
    if (!tab) { id = await invoke('tab_new', {}).catch((e) => { M.flash('error', errText(e)); return null; }); if (id == null) return; }
    render();
    await cmd('tab_open_video', { id, video_id: videoId, background: !!background });
  };
  M.openChannel = ref => {
    const url = L.channelUrl(ref);
    if (url) return M.newTab(url);
    M.flash('error', 'No YouTube channel link available.');
  };

  /* ---- rendering the tab strip (keyed, so hover/focus survive polls) ---- */

  const tabEls = new Map();
  const groupEls = new Map();
  M.refreshOrganization = async () => {
    const org = await api('GET', '/api/organization');
    if (JSON.stringify(org) !== JSON.stringify(M.organization)) { M.organization = org; renderTabs(); }
    return org;
  };
  M.organize = async (change) => { M.organization = await api('POST', '/api/organization', change); renderTabs(); M.refreshLibraryGroups?.(); return M.organization; };
  M.tabGroup = id => Object.keys(M.organization.tab_groups).find(name=>M.organization.tab_groups[name].tab_ids.includes(String(id))) || '';
  M.orderedTabs = () => {
    const order=M.organization.tab_order || [];
    return M.tabs.list.slice().sort((a,b)=>{const ga=M.tabGroup(a.id),gb=M.tabGroup(b.id);if(ga!==gb)return ga<gb?-1:1;const ids=ga?M.organization.tab_groups[ga].tab_ids:order;const rank=id=>{const i=ids.indexOf(String(id));return i<0?10000+M.tabs.list.findIndex(t=>t.id===id):i;};return rank(a.id)-rank(b.id);});
  };
  M.dragTab = (el,id) => {
    el.draggable=true;
    el.addEventListener('dragstart',event=>{M.draggedTab=String(id);event.dataTransfer.setData('application/x-muninn-tab',String(id));event.dataTransfer.setData('text/plain',String(id));event.dataTransfer.effectAllowed='move';el.classList.add('dragging');document.body.classList.add('tab-dragging');});
    el.addEventListener('dragend',()=>{M.draggedTab=null;el.classList.remove('dragging');document.body.classList.remove('tab-dragging');document.querySelectorAll('.tab-drop-target').forEach(n=>n.classList.remove('tab-drop-target'));});
  };
  M.dropTabs = (el,group,before,done) => {
    el.addEventListener('dragover',event=>{if(!M.draggedTab)return;event.preventDefault();event.stopPropagation();event.dataTransfer.dropEffect='move';el.classList.add('tab-drop-target');});
    el.addEventListener('dragleave',event=>{if(!el.contains(event.relatedTarget))el.classList.remove('tab-drop-target');});
    el.addEventListener('drop',async event=>{const id=M.draggedTab;if(!id)return;event.preventDefault();event.stopPropagation();el.classList.remove('tab-drop-target');M.draggedTab=null;if(String(before?.())===id)return;try{await M.organize({kind:'tab',action:'move',name:typeof group==='function'?group():group,ids:[id],before_id:before?.() || null});done?.();}catch(e){M.flashError(e);}});
  };
  M.dropTabs($('#tab-ungroup'),'');

  function closeSidebarTab(id, focus) {
    const closed = M.closeTab(id);
    const target = () => tabEls.get(M.tabs.active)?.main || $('#tab-new');
    const fallback = target();
    if (focus) fallback?.focus();
    closed.then(() => {
      if (focus && (document.activeElement === fallback || (!fallback?.isConnected && document.activeElement === document.body))) target()?.focus();
    }).catch(M.flashError);
  }

  function buildTab(id) {
    const lead = h('span', { class: 'tab-lead' });
    const title = h('span', { class: 'tab-title' });
    const state = h('span', { class: 'tab-state', hidden: true, 'aria-hidden': 'true', text: 'Zz' });
    const media = h('span', { class: 'tab-media', hidden: true, 'aria-hidden': 'true' });
    const main = h('button', { type: 'button', class: 'tab-main', role: 'tab', onclick: () => M.activateTab(id), onauxclick: (ev) => { if (ev.button === 1) { ev.preventDefault(); M.closeTab(id); } } }, lead, title, media, state);
    const zzz = h('button', { type: 'button', class: 'tab-zzz', tabindex: '-1', onclick: (ev) => { ev.stopPropagation(); M.hibernateTab(id); } });
    zzz.append(icon('moon'));
    const close = h('button', { type: 'button', class: 'tab-close', onclick: (ev) => {
      ev.stopPropagation();
      closeSidebarTab(id, document.activeElement === ev.currentTarget);
    } });
    close.append(icon('close'));
    const el = h('div', { class: 'tab', 'data-id': id, oncontextmenu: (ev) => { ev.preventDefault(); M.hibernateTab(id); } }, main, zzz, close);
    if (!postTabs.has(id)) { M.dragTab(el,id); M.dropTabs(el,()=>M.tabGroup(id),()=>String(id)); }
    return { id, el, main, lead, title, state, media, zzz, close, leadKind: '' };
  }


  const tabTitles = L.tabTitleBackfill({
    local: id => api('GET', '/api/video/' + encodeURIComponent(id)),
    remote: id => api('POST', '/api/video/' + encodeURIComponent(id) + '/metadata'),
    online: () => M.settings?.offline_mode === false && !M.offline,
    changed: renderTabs,
  });

  function renderTabs() {
    const strip = $('#tabstrip');
    const keep = new Set();
    const grouped = new Map();
    for (const [name, group] of Object.entries(M.organization.tab_groups)) for (const id of group.tab_ids) grouped.set(String(id), name);
    const list = M.orderedTabs();
    const nodes = [], added = new Set();
    list.forEach((tab) => {
      const name = grouped.get(String(tab.id));
      const group = name && M.organization.tab_groups[name];
      if (name && !added.has(name)) {
        added.add(name);
        let label = groupEls.get(name);
        if (!label) {
          label = h('button', { class: 'tab-group-label', onclick: () => M.organize({ kind: 'tab_group', action: 'collapse', name, collapsed: !M.organization.tab_groups[name].collapsed }).catch(M.flashError) });
          groupEls.set(name, label);
          M.dropTabs(label,name);
        }
        setText(label, (group.collapsed ? '▸ ' : '▾ ') + name + ' · ' + list.filter((t) => grouped.get(String(t.id)) === name).length);
        setAttr(label, 'aria-expanded', String(!group.collapsed)); nodes.push(label);
      }
      keep.add(tab.id);
      let t = tabEls.get(tab.id);
      if (!t) { t = buildTab(tab.id); tabEls.set(tab.id, t); }
      const active = tab.id === M.tabs.active;
      const title = L.tabTitle(tab, tabTitles.title(tab.video_id));
      setText(t.title, title);
      const sleeping = tab.face === 'yt' && tab.state === 'sleeping';
      const cls = 'tab' + (active ? ' active' : '') + (sleeping ? ' sleeping' : '') + (tab.face === 'watch' ? ' watch' : '') + ((tab.state === 'loading' || tab.state === 'restoring') ? ' busy' : '');
      setCls(t.el, cls);
      setHidden(t.state, !sleeping || M.tabIndicator === 'color');
      const media = L.tabMediaIndicator(tab);
      const showProgress = media?.state === 'downloading' && /%$/.test(media.label);
      setHidden(t.media, !showProgress);
      setAttr(t.lead, 'data-cache', media?.state || null);
      if (media) {
        setCls(t.media, 'tab-media ' + media.state);
        setText(t.media, media.label);
      }
      const stateWord = sleeping ? 'Browser view unloaded; page state cached' : (tab.state === 'restoring' ? 'Waking' : '');
      const mediaWord = media ? media.description : '';
      setAttr(t.el, 'title', L.tabTooltip(title, tab.channel || tab.channel_title || tabTitles.channel(tab.video_id)));
      setAttr(t.main, 'aria-selected', active ? 'true' : 'false');
      setAttr(t.main, 'tabindex', active ? '0' : '-1');
      const runtimeError = M.watch?.errorTab?.() === tab.id;
      const runtimePlaying = M.watch?.playingTab?.() === tab.id;
      setAttr(t.main, 'aria-label', [title, stateWord, mediaWord, runtimeError ? 'Playback error' : runtimePlaying ? 'Playing' : ''].filter(Boolean).join(', '));
      setAttr(t.el, 'data-tab-state', media?.state === 'failed' || tab.state === 'error' || runtimeError ? 'failed'
        : runtimePlaying ? 'playing'
        : media?.state === 'downloading' ? 'downloading'
        : ['missing', 'queued', 'audio'].includes(media?.state) ? 'missing'
        : ['sleeping', 'loading', 'restoring'].includes(tab.state) || media?.state === 'unknown' ? 'unknown' : 'ready');
      const lk = M.tabIndicator === 'color' ? 'none' : L.tabLeadKind(tab);
      if (lk !== t.leadKind) {
        t.leadKind = lk;
        if (lk === 'none') t.lead.replaceChildren();
        else t.lead.replaceChildren(lk === 'spin' ? h('span', { class: 'spinner' }) : icon(lk));
      }
      setHidden(t.zzz, !L.canHibernate(tab));
      setAttr(t.zzz, 'aria-label', 'Put "' + title + '" to sleep');
      setAttr(t.close, 'aria-label', 'Close "' + title + '"');
      setHidden(t.el, !!(group?.collapsed && !active));
      nodes.push(t.el);
    });
    for (const [id, t] of tabEls) if (!keep.has(id)) { t.el.remove(); tabEls.delete(id); }
    if (nodes.length !== strip.children.length || nodes.some((n, i) => strip.children[i] !== n)) strip.replaceChildren(...nodes);
    if (!M.tabs.list.length) strip.dataset.empty = '1'; else delete strip.dataset.empty;
    if (strip.dataset.active !== String(M.tabs.active)) {
      strip.dataset.active = String(M.tabs.active);
      tabEls.get(M.tabs.active)?.el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
    requestAnimationFrame(updateActiveJump);
    tabTitles.hydrate(list);
  }

  M.refreshTabAppearance = renderTabs;
  M.rememberTabChannel = (id, name) => tabTitles.rememberChannel(id, name);

  // Show where the active tab is if a long scrolling list no longer contains it.
  // The jump control is pinned, so scrolling never hides the only way back.
  const activeJump = $('#tab-active-jump');
  function updateActiveJump() {
    const selected = tabEls.get(M.tabs.active)?.el;
    const strip = $('#tabstrip');
    const vertical = $('#app').dataset.tabsLayout === 'vertical';
    const direction = selected && !selected.hidden
      ? L.offscreenTabDirection(strip.getBoundingClientRect(), selected.getBoundingClientRect(), vertical) : null;
    setHidden(activeJump, !direction);
    if (!direction) return;
    const tab = activeTab();
    const title = tab ? L.tabTitle(tab) : 'selected tab';
    const arrow = { up: '↑', down: '↓', left: '←', right: '→' }[direction];
    setText(activeJump, arrow + ' ' + title);
    setAttr(activeJump, 'title', 'Selected tab is ' + direction + ': ' + title + '. Jump to it');
    setAttr(activeJump, 'aria-label', 'Jump to selected tab: ' + title + ' (' + direction + ')');
  }
  M.updateActiveJump = updateActiveJump;
  activeJump.addEventListener('click', () => {
    tabEls.get(M.tabs.active)?.el.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'smooth' });
    requestAnimationFrame(updateActiveJump);
  });
  $('#tabstrip').addEventListener('scroll', () => requestAnimationFrame(updateActiveJump), { passive: true });
  window.addEventListener('resize', () => requestAnimationFrame(updateActiveJump));
  if (window.ResizeObserver) new ResizeObserver(updateActiveJump).observe($('#tabstrip'));

  // Modified tab navigation must not steal unmodified player or page keys.
  $('#tabstrip').addEventListener('keydown', (ev) => {
    if (ev.defaultPrevented || ev.isComposing || !ev.shiftKey || ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const key = ev.key.toLowerCase();
    if (!['h', 'j', 'k', 'l'].includes(key)) return;
    const mains = $$('.tab-main', $('#tabstrip')).filter((n) => !n.parentNode.hidden);
    if (!mains.length) return;
    const activeIndex = mains.findIndex((n) => Number(n.parentNode.dataset.id) === M.tabs.active);
    const i = activeIndex < 0 ? mains.indexOf(document.activeElement) : activeIndex;
    if (i < 0) return;
    ev.preventDefault();
    const delta = key === 'h' || key === 'k' ? -1 : 1;
    const next = mains[(i + delta + mains.length) % mains.length];
    next.focus(); M.activateTab(Number(next.parentNode.dataset.id));
  });
  $('#tab-new').addEventListener('click', () => M.newTab());
  M.setTabLayout = async function (layout) {
    const button=$('#tab-layout'); button.disabled=true;
    try { M.settings=await M.api('PUT','/api/settings',{tab_layout:layout}); M.applyAppearance(); }
    finally { button.disabled=false; }
  };
  $('#tab-layout').addEventListener('click', () => M.setTabLayout(M.settings.tab_layout==='vertical'?'horizontal':'vertical').catch(M.flashError));
  $('#search-open').addEventListener('click', () => M.openSearch());
  $('#empty-new').addEventListener('click', () => M.newTab());

  /* ------------------------------------------------------------------ toolbar and address bar */

  const addr = $('#address');
  let addrDirty = false, addrPending = null;
  $('#copy-tab-url').addEventListener('click', async()=>{
    // Copy the actual open tab URL, never uncommitted address-bar text.
    const url=L.addressText(activeTab());
    if(!/^https?:\/\//i.test(url))return;
    try{await navigator.clipboard.writeText(url);M.flash('info','Copied tab URL');}
    catch(error){M.flashError(error);}
  });

  function syncAddress(force) {
    if (!force && document.activeElement === addr && addrDirty) return;
    const tab = activeTab();
    if (addrPending) {
      if (tab && tab.id === addrPending.tabId && tab.url === addrPending.url && Date.now() < addrPending.until) return;
      addrPending = null;
    }
    const text = L.addressText(tab);
    if (addr.value !== text) addr.value = text;
  }
  addr.addEventListener('input', () => { addrDirty = true; });
  addr.addEventListener('focus', () => { addrDirty = false; setTimeout(() => addr.select(), 0); });
  addr.addEventListener('blur', () => { addrDirty = false; syncAddress(); });
  addr.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape') { addrDirty = false; syncAddress(true); addr.select(); }
  });
  $('#address-form').addEventListener('submit', (ev) => {
    ev.preventDefault();
    const v = addr.value.trim();
    if (!v) return;
    addrDirty = false;
    addr.blur();
    if (/^(https?:\/\/|(?:www\.|m\.)?youtube\.com\/|youtu\.be\/)/i.test(v) || L.mediaLink(v)) M.go(v);
    else M.openSearch(v);
  });

  function navAction(name) {
    const tab = activeTab();
    if(M.page){
      if(name==='tab_reload'){M.pages[mountedPage]?.unmount();mountedPage=null;views.internal.replaceChildren();renderView();}
      else if(name==='tab_back' && tab)M.activateTab(tab.id);
      return;
    }
    if (!tab) return;
    if(tab.face==='watch'&&name==='tab_back'){
      const previous=M.watchReturns?.get(tab.id);
      if(previous?.page){M.watch.prepareBackground();M.page=previous.page;render();return;}
      if(tab.post && M.tabs.list.some(t=>t.id===previous?.tab)) return M.activateTab(previous.tab);
      const browse=M.tabs.list.find(t=>t.id===(previous?.tab||M.lastBrowseTab)&&t.face!=='watch')||M.tabs.list.find(t=>t.face!=='watch');
      if(browse)M.activateTab(browse.id);else M.newTab();return;
    }
    M.page = null;
    if (name === 'tab_reload' && tab.post) { M.postPlayer?.restart(); return; }
    if (name === 'tab_reload' && tab.face === 'watch') { render(); if (M.watch) M.watch.retry(); return; }
    render();
    if (name === 'tab_back' || name === 'tab_forward') M.watch?.prepareBackground();
    if(name==='tab_reload')M.desktopCards?.invalidate(tab);
    cmd(name, { id: tab.id });
  }
  $('#nav-back').addEventListener('click', () => navAction('tab_back'));
  $('#nav-forward').addEventListener('click', () => navAction('tab_forward'));
  $('#nav-reload').addEventListener('click', () => navAction('tab_reload'));

  function renderToolbar() {
    const tab = activeTab();
    const browsing=!M.page&&tab?.face!=='watch',player=!M.page&&tab?.face==='watch';
    $('#address-form').hidden=!browsing;$('#view-context').hidden=browsing;
    setText($('#view-context'),M.page?M.pages[M.page]?.title||M.page:'Player · '+(tab?.title||''));
    $('#nav-back').disabled=!tab||(browsing&&!tab.can_back);
    const backTitle=browsing?'Back (Cmd+[)':player?'Return to previous view':'Return to tab';
    setAttr($('#nav-back'),'title',backTitle);setAttr($('#nav-back'),'aria-label',backTitle);
    $('#nav-forward').hidden=!browsing;
    $('#nav-forward').disabled = !tab || !tab.can_forward;
    $('#nav-reload').disabled = !tab && !M.page;
    const reloadTitle=browsing?'Reload (Cmd+R)':player?'Restart playback':'Refresh '+(M.pages[M.page]?.title||'page');
    setAttr($('#nav-reload'),'title',reloadTitle);setAttr($('#nav-reload'),'aria-label',reloadTitle);
    addr.disabled = false;
    $('#copy-tab-url').disabled = !/^https?:\/\//i.test(L.addressText(tab));
    syncAddress();
  }

  /* ------------------------------------------------------------------ sidebar */

  const collapsedKey = 'muninn.sidebar.collapsed';
  function setSidebar(collapsed, persist) {
    const app = $('#app');
    app.dataset.sidebar = collapsed ? 'collapsed' : 'expanded';
    const t = $('#side-toggle');
    t.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
    const label = collapsed ? 'Expand sidebar' : 'Collapse sidebar';
    for (const b of $$('#sidebar [data-page]')) {
      if (b.dataset.page === 'player' || b.dataset.page === 'browse') continue;
      b.title = collapsed ? ($('.side-label', b)?.textContent || b.dataset.page) : '';
    }
    t.title = label; t.setAttribute('aria-label', label);
    setText($('.side-label', t), collapsed ? 'Expand' : 'Collapse');
    const ico = $('.side-icon', t);
    ico.dataset.icon = collapsed ? 'expand' : 'collapse';
    fillIcons(t);
    if (persist) { try { localStorage.setItem(collapsedKey, collapsed ? '1' : '0'); } catch (e) { /* ignore */ } }
    scheduleLayout();
  }
  $('#side-toggle').addEventListener('click', () => setSidebar($('#app').dataset.sidebar !== 'collapsed', true));
  function onSidebarClick(b) {
    M.watch?.prepareBackground();
    const p = b.dataset.page;
    if (p===M.page && M.pages[p]?.showFeed) {
      M.pages[p].showFeed();
      return;
    }
    if (p==='browse') {
      if(M.settings.browse_mode==='muninn') { M.page='browse_custom';render();return; }
      const tab=M.tabs.list.find(t=>t.id===M.lastBrowseTab && t.face!=='watch') || M.tabs.list.find(t=>t.face!=='watch');
      if(tab) M.activateTab(tab.id); else M.newTab('https://www.youtube.com/');
      return;
    }
    if(p==='player') {
      const tab=(activeTab()?.face==='watch' && activeTab()) || M.tabs.list.find(t=>t.id===M.watch?.state()?.tabId) || M.tabs.list.find(t=>t.face==='watch');
      if(tab) M.activateTab(tab.id); else M.flash('info','Open a video from Library or YouTube to start playing.');
      return;
    }
    M.page = L.resolvePage(p === 'browse' ? null : p, M.settings);
    render();
  }
  for (const b of $$('#sidebar [data-page]')) b.addEventListener('click', () => onSidebarClick(b));
  // The wordmark is a real Browse shortcut, not inert branding.
  $('#muninn-home').addEventListener('click', () => onSidebarClick($('#sidebar [data-page="browse"]')));
  /* Diagnostics is a developer-mode page: its button exists only while the mode is on. */
// Diagnostics is reachable only from Settings; developer mode never adds a rail item.
  function syncDeveloperNav() {
    $('#sidebar [data-page="diagnostics"]')?.remove();
  }
  M.syncDeveloperNav = syncDeveloperNav;
  function renderSidebar() {
    syncDeveloperNav();
    const tab=activeTab();
    if(tab?.face!=='watch' && tab) M.lastBrowseTab=tab.id;
    for (const b of $$('#sidebar [data-page]')) {
      const on = (M.page==='browse_custom'?'browse':(M.page || (tab?.face==='watch'?'player':'browse'))) === b.dataset.page;
      setAttr(b, 'aria-current', on ? 'page' : null);
    }
    $('#app').dataset.pageOpen = M.page ? '1' : '0';
  }

  /* ------------------------------------------------------------------ layout + native view visibility */

  const content = $('#content');
  const hero=h('section',{class:'favourite-hero',hidden:true,'aria-label':'New from your favourites'});
  const heroCards=h('div',{class:'favourite-carousel'});
  const moveHero=direction=>heroCards.scrollBy({left:direction*Math.max(280,heroCards.clientWidth*0.8),behavior:matchMedia('(prefers-reduced-motion: reduce)').matches?'instant':'smooth'});
  hero.append(h('header',null,h('div',null,h('h2',{text:'New from your favourites'}),h('span',{class:'muted',text:'Picked from your favourite channel groups'})),h('div',{class:'actions'},h('button',{'aria-label':'Previous favourite videos',onclick:()=>moveHero(-1)},M.icon('back')),h('button',{'aria-label':'Next favourite videos',onclick:()=>moveHero(1)},M.icon('forward')))),heroCards);
  content.prepend(hero);
  let featuredItems=[],featuredSignature='',featuredLoading=false,featuredAt=0;
  function renderFeatured(){
    const tab=activeTab();
    const visible=!M.page&&tab?.face!=='watch'&&!!tab&&(tab.kind==='home'||/^https:\/\/(www\.)?youtube\.com\/?(?:\?.*)?$/.test(tab.url||''))&&M.settings?.favourite_carousel!==false&&featuredItems.length>0;
    setHidden(hero,!visible);
    const height=visible?hero.getBoundingClientRect().height:0;
    views.restore.style.top=height+'px';
    M.desktopCards?.layout(height);
    scheduleLayout();
  }
  M.refreshFeatured=async function(force=false){
    if(featuredLoading||(!force&&Date.now()-featuredAt<15000))return;
    featuredLoading=true;
    try{
      const result=await api('GET','/api/featured'),items=result.items||[],signature=JSON.stringify(items);
      featuredItems=items;featuredAt=Date.now();
      if(signature!==featuredSignature){featuredSignature=signature;heroCards.replaceChildren(...items.map(item=>M.videoCard(item,v=>M.openVideo(v.video_id))));}
      renderFeatured();
    }catch(e){/* keep cached featured cards if the local service restarts */}
    finally{featuredLoading=false;}
  };
  let lastRect = null, lastVisible = null, layoutRaf = 0;

  function sendLayout(force) {
    const r = L.roundRect(content.getBoundingClientRect());
    if(!hero.hidden){const height=Math.ceil(hero.getBoundingClientRect().height);r.y+=height;r.h=Math.max(1,r.h-height);}
    if (!force && L.sameRect(r, lastRect)) return;
    lastRect = r;
    M.layoutCalls = (M.layoutCalls || 0) + 1;
    invoke('layout', {...r,viewport_width:window.innerWidth,viewport_height:window.innerHeight}).catch(() => {});
  }
  function scheduleLayout() {
    if (layoutRaf) return;
    layoutRaf = requestAnimationFrame(() => { layoutRaf = 0; sendLayout(false); });
  }
  M.scheduleLayout = scheduleLayout;

  // The tabs track is independent of the navigation sidebar.
  const tabsWidthKey = 'muninn.tabs.width';
  const tabsResizer = $('#tabs-resizer');
  const tabRow = $('.tabrow');
  const app = $('#app');
  const minTabsWidth = 144;
  const maxTabsWidth = () => Math.max(minTabsWidth, Math.min(480, app.clientWidth - (app.dataset.menuLayout==='side-side'?$('#sidebar').offsetWidth:0) - 200));
  const clampTabsWidth = value => Math.round(Math.max(minTabsWidth, Math.min(maxTabsWidth(), value)));
  let preferredTabsWidth = null, tabsDrag = null;
  try { const width = Number(localStorage.getItem(tabsWidthKey)); if (Number.isFinite(width) && width > 0) preferredTabsWidth = width; } catch (_) {}
  M.syncTabsResizer = () => {
    tabsResizer.hidden = app.dataset.tabsLayout !== 'vertical';
    if (tabsResizer.hidden) { tabsDrag = null; return; }
    if (preferredTabsWidth == null) app.style.removeProperty('--tabs-w');
    else app.style.setProperty('--tabs-w', clampTabsWidth(preferredTabsWidth) + 'px');
    tabsResizer.setAttribute('aria-valuemin', String(minTabsWidth));
    tabsResizer.setAttribute('aria-valuemax', String(maxTabsWidth()));
    tabsResizer.setAttribute('aria-valuenow', String(tabRow.offsetWidth));
    scheduleLayout();
  };
  function changeTabsWidth(value) {
    preferredTabsWidth = value == null ? null : clampTabsWidth(value);
    try {
      if (preferredTabsWidth == null) localStorage.removeItem(tabsWidthKey);
      else localStorage.setItem(tabsWidthKey, String(preferredTabsWidth));
    } catch (_) {}
    M.syncTabsResizer();
  }
  tabsResizer.addEventListener('pointerdown', ev => {
    if (tabsDrag || ev.button !== 0) return;
    ev.preventDefault(); // Do not start selection or HTML drag across draggable tab rows.
    tabsResizer.focus({ preventScroll: true });
    tabsDrag = { id: ev.pointerId, x: ev.clientX, width: tabRow.offsetWidth };
    tabsResizer.setPointerCapture(ev.pointerId);
  });
  window.addEventListener('pointermove', ev => {
    if (tabsDrag?.id === ev.pointerId) changeTabsWidth(tabsDrag.width + ev.clientX - tabsDrag.x);
  });
  function finishTabsDrag(ev) {
    if (tabsDrag?.id !== ev.pointerId) return;
    if (ev.type === 'pointerup' && ev.clientX !== tabsDrag.x) changeTabsWidth(tabsDrag.width + ev.clientX - tabsDrag.x);
    tabsDrag = null;
  }
  window.addEventListener('pointerup', finishTabsDrag);
  window.addEventListener('pointercancel', finishTabsDrag);
  window.addEventListener('blur', () => { tabsDrag = null; });
  tabsResizer.addEventListener('dblclick', () => changeTabsWidth(null));
  tabsResizer.addEventListener('keydown', ev => {
    if (!['ArrowLeft', 'ArrowRight', 'Home'].includes(ev.key)) return;
    ev.preventDefault();
    changeTabsWidth(ev.key === 'Home' ? null : tabRow.offsetWidth + (ev.key === 'ArrowRight' ? 16 : -16));
  });
  window.addEventListener('resize', M.syncTabsResizer);
  if (window.ResizeObserver) new ResizeObserver(M.syncTabsResizer).observe($('#sidebar'));
  M.syncTabsResizer();

  // The native view paints above every HTML layer, so it is shown only while the chrome wants it
  // AND no modal dialog covers the pane. The current rect is always sent before it appears.
  let nativeWanted = false, nativeCovered = false;
  function applyNativeVisible() {
    const v = nativeWanted && !nativeCovered;
    if (v === lastVisible) return;
    if (v) sendLayout(true);           // the rect is current before the view appears
    lastVisible = v;
    invoke('native_visible', { visible: v }).catch(() => {});
  }
  function setNativeVisible(v) { nativeWanted = v; applyNativeVisible(); }
  M.coverNative = function (covered) { nativeCovered = !!covered; applyNativeVisible(); };

  if (window.ResizeObserver) new ResizeObserver(scheduleLayout).observe(content);
  window.addEventListener('resize', scheduleLayout);

  /* ------------------------------------------------------------------ view switching */

  const views = { empty: $('#view-empty'), restore: $('#view-restore'), watch: $('#view-watch'), internal: $('#view-internal') };
  let mountedPage = null, lastView = null;

  function render() {
    // Developer-only pages close when the mode goes off (the page's pollers stop on unmount).
    const allowed = L.resolvePage(M.page, M.settings);
    if (allowed !== M.page) M.page = allowed;
    renderStatus();
    renderTabs();
    renderToolbar();
    renderSidebar();
    renderView();
  }
  M.render = render;

  function renderView() {
    const tab = activeTab();
    let view = L.chooseView(M.page, tab);
    if (!M.page && tab?.post) view='post';
    if(M.settings?.offline_mode && view==='native')view='restore';
    if(M.desktopCards?.display(tab,view==='native'))view='cards';
    renderFeatured();
    if(!M.page&&tab?.face!=='watch')M.refreshFeatured();
    // Hide the native layer BEFORE showing anything of ours, show it AFTER everything else is hidden.
    if (view !== 'native') setNativeVisible(false);
    if (M.watch) M.watch.sync(view === 'watch' ? tab : null);
    const mini=!!M.watch?.state()?.background;
    for (const k of Object.keys(views)) setHidden(views[k], k !== view && !(k==='watch' && mini));
    views.watch.classList.toggle('in-background',mini);

    if (mountedPage !== (view === 'internal' ? M.page : null)) {
      if (mountedPage && M.pages[mountedPage]) M.pages[mountedPage].unmount();
      mountedPage = null;
      if (view === 'internal') {
        const p = M.pages[M.page];
        views.internal.replaceChildren();
        views.internal.scrollTop = 0;
        try {
          if (!p) throw Error('Page module unavailable');
          p.mount(views.internal); mountedPage = M.page; fillIcons(views.internal);
        } catch (error) {
          console.error('Could not open Muninn page', M.page, error);
          views.internal.replaceChildren(h('div',{class:'empty-box',role:'alert'},
            h('p',{text:'This page could not load.'}),
            h('button',{class:'primary',text:'Reload Muninn',onclick:()=>location.reload()})));
        }
      }
    }
    if (view === 'restore') syncRestore(tab); else resetRestore();
    M.postPlayer?.sync(view==='post' ? tab : null, views.internal);
    if (view==='post') setHidden(views.internal,false);
    if (view === 'native') setNativeVisible(true);
    if (view !== lastView) { lastView = view; scheduleLayout(); }
  }

  /* ------------------------------------------------------------------ shared building blocks */

  M.thumbImg = function (path, cls) {
    const img = h('img', { class: cls || '', alt: '', decoding: 'async', draggable: 'false' });
    img.addEventListener('error', () => img.classList.add('missing'));
    img.addEventListener('load', () => img.classList.remove('missing'));
    if (path) img.src = M.url(path);
    return img;
  };

  /** A video card (Restore, Feeds). `item` is an /api item (video_id, title, channel, cached...). */
  M.videoCard = function (item, onOpen) {
    const v = L.itemView(item);
    const dur = v.duration ? h('span', { class: 'vdur', text: v.duration }) : null;
    const badge = v.cache ? h('span', { class: 'cbadge ' + v.cache.cls, text: v.cache.label }) : null;
    const resume = v.resume > 0.01 ? h('span', { class: 'vresume' }, h('i', { style: null })) : null;
    if (resume) resume.firstChild.style.width = Math.round(v.resume * 100) + '%';
    const btn = h('a', { href: 'https://www.youtube.com/watch?v=' + v.videoId, class: 'vcard', 'aria-label': 'Play ' + v.title + (v.channel ? ' by ' + v.channel : ''), title: v.title },
      h('span', { class: 'vthumb' }, M.thumbImg(v.thumb), dur, badge, resume),
      h('span', { class: 'vtitle', text: v.title }),
      h('span', { class: 'vchan', text: v.channel || ' ' }),
      h('span', { class: 'vmeta', text: v.meta || ' ' }));
    M.bindVideoLink(btn, v.videoId, () => onOpen(item));
    return btn;
  };

  M.bindVideoLink = function (el, videoId, open) {
    el.addEventListener('click', (ev) => {
      ev.preventDefault();
      if (ev.metaKey || ev.ctrlKey) M.openVideo(videoId, true);
      else if (ev.shiftKey) M.newTab('https://www.youtube.com/watch?v=' + videoId);
      else open();
    });
    el.addEventListener('auxclick', (ev) => { if (ev.button === 1) { ev.preventDefault(); M.openVideo(videoId, true); } });
    el.addEventListener('contextmenu', (ev) => {
      ev.preventDefault();
      document.querySelector('.video-menu')?.remove();
      const close = () => menu.remove();
      const menu = h('div', { class: 'video-menu', role: 'menu' },
        h('button', { text: 'Open video', role: 'menuitem', onclick: () => { close(); open(); } }),
        h('button', { text: 'Open in new tab', role: 'menuitem', onclick: () => { close(); M.openVideo(videoId, true); } }),
        h('button', { text: 'Copy video URL', role: 'menuitem', onclick: () => { close(); navigator.clipboard.writeText('https://www.youtube.com/watch?v=' + videoId).catch(M.flashError); } }));
      document.body.append(menu);
      menu.style.left = Math.max(0, Math.min(ev.clientX, innerWidth - menu.offsetWidth)) + 'px';
      menu.style.top = Math.max(0, Math.min(ev.clientY, innerHeight - menu.offsetHeight)) + 'px';
      menu.firstChild.focus();
      const dismiss = (e) => { if (!menu.contains(e.target)) close(); };
      setTimeout(() => document.addEventListener('pointerdown', dismiss, { once: true }), 0);
      menu.addEventListener('keydown', (e) => { if (e.key === 'Escape') { close(); el.focus(); } });
    });
  };

  /* ------------------------------------------------------------------ Restore view */

  const restore = { key: '', data: null, state: 'idle', error: '', sig: '', els: null };

  function buildRestore() {
    const el = views.restore;
    const title = h('h1', { class: 'h1 restore-title' });
    const sub = h('p', { class: 'muted restore-sub' });
    const load = h('button', { type: 'button', class: 'primary restore-load', text: 'Load live page' });
    const wake = h('span', { class: 'slot restore-wake', role: 'status', 'aria-live': 'polite' });
    const grid = h('div', { class: 'vgrid' });
    const note = h('p', { class: 'empty-note' });
    el.replaceChildren(
      h('div', { class: 'restore-head' }, h('div', { class: 'restore-titles' }, title, sub), h('div', { class: 'restore-actions' }, wake, load)),
      note, grid);
    restore.els = { title, sub, load, wake, grid, note };
    load.addEventListener('click', () => { const t = activeTab(); if (t) cmd('tab_activate', { id: t.id }); });
  }

  function resetRestore() { if (restore.key) { restore.key = ''; restore.sig = ''; restore.state = 'idle'; } }

  function restoreKey(tab) { return [tab.id, tab.kind, tab.query || '', tab.url].join('|'); }

  async function loadRestore(tab, key) {
    restore.state = 'loading';
    try {
      let data = null;
      if (tab.kind === 'search') {
        const list = await api('GET', '/api/feeds?' + new URLSearchParams({ kind: 'search', limit: '40' }));
        const snap = L.pickSnapshot(list, tab);
        if (snap) data = await api('GET', '/api/feeds/' + encodeURIComponent(snap.id));
      } else {
        data = await api('GET', '/api/feeds/latest?kind=' + encodeURIComponent(tab.kind || 'home'));
      }
      if (restore.key !== key) return;
      restore.data = data; restore.state = 'ready'; restore.error = '';
    } catch (e) {
      if (restore.key !== key) return;
      restore.data = null;
      restore.state = e instanceof ApiError && e.status === 404 ? 'empty' : 'error';
      restore.error = errText(e);
    }
    const t = activeTab();
    if (t && (L.chooseView(M.page, t) === 'restore' || (M.settings?.offline_mode&&!M.page&&t.face!=='watch'))) syncRestore(t);
  }

  function syncRestore(tab) {
    if (!restore.els) buildRestore();
    const key = restoreKey(tab);
    if (restore.key !== key) {
      restore.key = key; restore.data = null; restore.sig = ''; restore.state = 'loading';
      restore.els.grid.replaceChildren();
      loadRestore(tab, key);
    }
    const E = restore.els;
    const waking = tab.state === 'restoring' || tab.state === 'loading';
    setText(E.title, L.tabTitle(tab) + ' - restored from cache');
    const d = restore.data;
    setText(E.sub, d ? `${(d.items || []).length} videos, captured ${L.relTime(d.captured_at)}${d.stale ? ' (stale)' : ''}` : (restore.state === 'loading' ? 'Reading the cache...' : ''));
    E.load.disabled = waking || !!M.settings?.offline_mode;
    setText(E.wake, waking ? 'Loading live page...' : '');
    E.wake.dataset.on = waking ? '1' : '0';
    let note = '';
    if (restore.state === 'empty') note = 'Nothing from this page is cached yet. Load the live page to capture it.';
    else if (restore.state === 'error') note = 'Could not read the cache: ' + restore.error;
    else if (d && !(d.items || []).length) note = 'The cached snapshot has no videos.';
    setText(E.note, note);
    setHidden(E.note, !note);
    if (d) {
      const sig = d.id + '|' + (d.items || []).map((i) => i.video_id + ':' + (i.cached ? i.cached.progress : '')).join(',');
      if (sig !== restore.sig) {
        restore.sig = sig;
        E.grid.replaceChildren(...(d.items || []).map((it) => M.videoCard(it, (x) => M.openVideo(x.video_id))));
      }
    }
  }

  /* ------------------------------------------------------------------ keyboard shortcuts */

  let shortcutLast = { act: '', t: 0 };
  /** Called by the native menu (Cmd+L). */
  window.muninnFocusAddress = function () { M.openSearch(); };
  window.muninnOpenSettings = function () { M.page = 'settings'; render(); content.focus(); };
  M.openSearch = function (query) {
    if (query !== undefined) { M.searchState ||= {}; M.searchState.query=query; }
    M.page='search'; render();
    M.pages.search?.focus(query);
  };
  window.muninnOpenSearch = () => M.openSearch();
  window.muninnFocusSelectedTab = async () => {
    await refreshTabs();
    (tabEls.get(M.tabs.active)?.main || $('#tab-new'))?.focus();
  };
  window.addEventListener('keydown', (ev) => {
    const act = L.shortcutAction(ev);
    if (!act) return;
    const tab = activeTab();
    ev.preventDefault();
    // The macOS menu owns these natively; this is the fallback. Never fire twice for one press.
    const nowMs = Date.now();
    if (shortcutLast.act === act && nowMs - shortcutLast.t < 80) return;
    shortcutLast = { act, t: nowMs };
    switch (act) {
      case 'settings': window.muninnOpenSettings(); break;
      case 'search': M.openSearch(); break;
      case 'new-tab': M.newTab(); break;
      case 'close-tab': if (tab) closeSidebarTab(tab.id, true); break;
      case 'focus-address': window.muninnFocusAddress(); break;
      case 'reload': navAction('tab_reload'); break;
      case 'back': if (tab && (M.page||tab.face==='watch'||tab.can_back)) navAction('tab_back'); break;
      case 'forward': if (tab && tab.can_forward) navAction('tab_forward'); break;
    }
  }, true);

  /* ------------------------------------------------------------------ start */

  M.start = async function () {
    fillIcons(document);
    try { setSidebar(localStorage.getItem(collapsedKey) === '1', false); } catch (e) { setSidebar(false, false); }
    render();
    pollSystem();
    await pollTabs();
    scheduleLayout();
    sendLayout(true);
  };
})();
