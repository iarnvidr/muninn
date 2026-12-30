/* Touch adaptations for the tailnet PWA only. Reuse the desktop shell's
 * commands, tabs, playback instance, queue, and account session. */
(() => {
  'use strict';
  const compact = matchMedia('(max-width: 760px), (pointer: coarse) and (max-height: 540px)');
  if (compact.matches) {
    try {
      if (localStorage.getItem('muninn.library-mode') === null)
        localStorage.setItem('muninn.library-mode','browse');
    } catch { /* Use the app's normal fallback if storage is unavailable. */ }
  }
  const $ = sel => document.querySelector(sel);
  const el = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text) node.textContent = text;
    return node;
  };
  const button = (label, icon, run, text = '') => {
    const b = el('button','touch-action');
    b.type = 'button';
    b.setAttribute('aria-label',label);
    if (icon === 'more') b.append(el('span','touch-dots','•••'));
    else if (icon) b.append(window.Muninn.icon(icon));
    if (text) b.append(el('span','',text));
    b.addEventListener('click',run);
    return b;
  };
  const shell = () => window.Muninn;
  const sidebar = key => $('#sidebar [data-page="'+key+'"]');
  const app = $('#app');
  const sheet = el('dialog','touch-sheet');
  const sheetTitle = el('h2','h2');
  const body = el('div','touch-sheet-body');
  sheetTitle.id = 'touch-sheet-title';
  sheet.setAttribute('aria-labelledby',sheetTitle.id);
  function openSheet(title) {
    sheetTitle.textContent = title;
    body.replaceChildren();
    if (!sheet.open) sheet.showModal();
    body.scrollTop = 0;
  }
  function option(label,icon,fn) {
    body.append(button(label,icon,()=>{
      sheet.close();
      try { Promise.resolve(fn()).catch(e=>shell().flash('error',e.message)); }
      catch (e) { shell().flash('error',e.message); }
    },label));
  }
  function tabs() {
    const M = shell();
    openSheet('Open tabs');
    option('New YouTube tab','plus',()=>M.newTab('https://www.youtube.com/'));
    for (const tab of M.orderedTabs()) {
      const row = el('div','touch-tab');
      const title = M.L.tabTitle(tab) || 'YouTube';
      const choose = button(title,tab.face === 'watch' ? 'play' : 'browse',()=>{
        sheet.close();
        M.activateTab(tab.id);
      },title);
      if (tab.id === M.tabs.active) choose.setAttribute('aria-current','page');
      row.append(choose,button('Close '+title,'close',async()=>{
        await M.closeTab(tab.id);
        if (sheet.open) tabs();
      }));
      body.append(row);
    }
  }
  function extras() {
    openSheet('More');
    option('Search Muninn','search',()=>shell().openSearch());
    option('Open tabs','tabs',tabs);
    option('YouTube account','channel',()=>shell().invoke('signin_popup'));
    if (shell().activeTab()) option('Copy tab link','copy',()=>$('#copy-tab-url').click());
    if (!$('#nav-forward').disabled && !$('#nav-forward').hidden)
      option('Forward','forward',()=>$('#nav-forward').click());
    for (const [k,label] of [['feeds','Feeds'],['rules','Rules'],['settings','Settings']])
      option(label,k,()=>sidebar(k).click());
  }
  function actions(row) {
    const M = shell();
    openSheet(row.title || 'Video');
    option('Play video','play',()=>M.openVideo(row.video_id));
    option('Open in background','tabs',()=>M.openVideo(row.video_id,true));
    const ref = window.MuninnLib.channelUrl(row.channel_id) ? row.channel_id : row.creator_handle;
    if (window.MuninnLib.channelUrl(ref)) option('Open channel','channel',()=>M.openChannel(ref));
    option('Save to Library','download',async()=>{
      await M.api('POST','/api/cache',{video_id:row.video_id,title:row.title,
        channel:row.channel,quality:'480',protect:true});
      M.flash('info','Requested a 480p copy on the server.');
    });
    option('Copy video link','copy',async()=>{
      await navigator.clipboard.writeText('https://www.youtube.com/watch?v='+row.video_id);
      M.flash('info','Video link copied.');
    });
  }
  window.MuninnMobile = {
    addActions(item,row) {
      const menu = button('Actions for '+(row.title || row.video_id),'more',()=>actions(row));
      menu.classList.add('touch-video-actions');
      item.append(menu);
    }
  };
  document.addEventListener('DOMContentLoaded',()=>{
    const M = shell();
    const header = el('header','touch-header');
    const nav = el('nav','touch-nav');
    nav.setAttribute('aria-label','Main navigation');
    const back = button('Back','back',()=>{
      if (history.state?.muninnDepth > 0) history.back();
      else $('#nav-back').click();
    });
    const logo = el('img','touch-raven');
    logo.src = '/ui/raven.png';
    logo.alt = '';
    const title = el('strong','touch-title','Muninn');
    const tabList = button('Open tabs',null,tabs);
    const count = el('span','touch-count');
    tabList.append(count);
    header.append(back,logo,title,button('Reload','reload',()=>$('#nav-reload').click()),
      button('Search Muninn','search',()=>M.openSearch()),tabList);
    const buttons = new Map();
    for (const [key,label,icon] of [['browse','Browse','browse'],['social','Social','social'],
        ['player','Player','play'],['library','Library','library'],['more','More','more']]) {
      const btn = button(label,icon,()=>{
        if (key === 'more') return extras();
        if (M.pages[key]?.showFeed) return sidebar(key).click();
        if (btn.hasAttribute('aria-current')) {
          const activeView = $('#content > .view:not([hidden]):not(.in-background)');
          activeView?.scrollTo({top:0,behavior:'instant'});
        } else sidebar(key).click();
      },label);
      nav.append(btn);
      buttons.set(key,btn);
    }
    const heading = el('div','touch-sheet-head');
    heading.append(sheetTitle,button('Dismiss','close',()=>sheet.close()));
    sheet.append(heading,body);
    sheet.addEventListener('click',e=>{
      const rect = sheet.getBoundingClientRect();
      if (e.target === sheet && (e.clientY < rect.top || e.clientX < rect.left || e.clientX > rect.right)) sheet.close();
    });
    // Reserve only the title for dragging so long lists still scroll normally.
    let startY;
    heading.addEventListener('pointerdown',e=>{
      if (!e.isPrimary || e.button !== 0 || e.target.closest('button')) return;
      startY = e.clientY;
      heading.setPointerCapture(e.pointerId);
    });
    heading.addEventListener('pointermove',e=>{
      if (startY != null && heading.hasPointerCapture(e.pointerId))
        sheet.style.transform = 'translateY('+Math.max(0,e.clientY-startY)+'px)';
    });
    heading.addEventListener('pointerup',e=>{
      if (startY != null && heading.hasPointerCapture(e.pointerId) && e.clientY-startY > 66)
        sheet.close();
    });
    heading.addEventListener('lostpointercapture',()=>{
      sheet.style.transform = '';
      startY = null;
    });
    document.body.append(sheet);
    app.append(header,nav);

    const opts = $('.pc-controls-options');
    if (opts) {
      const toggle = button('Playback options','more',()=>{
        const visible = opts.classList.toggle('touch-options-open');
        toggle.setAttribute('aria-expanded',String(visible));
      });
      toggle.classList.add('touch-player-options');
      toggle.setAttribute('aria-expanded','false');
      $('.pc-controls-main').append(toggle);
    }
    const mini = $('.mini-copy');
    mini?.addEventListener('click',()=>{if (compact.matches) $('.mini-preview').click();});
    const internal = $('#view-internal');
    function setupSearch() {
      const filters = internal.querySelector('.search-filters');
      if (!filters || filters.parentElement.querySelector('.touch-filters')) return;
      const btn = button('Search filters','rules',()=>{
        const open = filters.classList.toggle('touch-open');
        btn.setAttribute('aria-expanded',String(open));
      },'Filters');
      btn.classList.add('touch-filters');
      btn.setAttribute('aria-expanded','false');
      filters.before(btn);
      const query = $('#universal-query');
      query.setAttribute('enterkeyhint','search');
      query.placeholder = 'Search or paste a link';
      $('#search-youtube').textContent = 'YouTube';
      const local = internal.querySelector('[aria-label="Local results"] h2');
      if (local) local.textContent = 'Muninn library';
      const note = internal.querySelector('[aria-label="Online results"] [role=status]');
      if (note) {
        const hint = ()=>{
          if (note.textContent.startsWith('Typing searches'))
            note.textContent = 'Type to search your library. Tap YouTube to search online.';
        };
        hint();
        new MutationObserver(hint).observe(note,{childList:true});
      }
      const form = $('.search-query');
      form.addEventListener('submit',()=>{
        if (!compact.matches) return;
        query.blur();
        filters.classList.remove('touch-open');
        btn.setAttribute('aria-expanded','false');
        internal.scrollTop = 0;
      });
    }
    new MutationObserver(()=>{
      if (!compact.matches) return;
      internal.scrollTop = 0;
      setupSearch();
      sync();
    }).observe(internal,{childList:true});

    // Keep the system Back gesture inside the PWA when the user has
    // navigated between views. Store only local IDs and section names.
    let restoring = false;
    function remember() {
      if (restoring || M.tabs.rev < 0 || !M.tabs.active) return;
      const state = history.state, item = {section:M.page, tabId:M.tabs.active};
      const mode = M.pages[M.page]?.showFeed && $('.mn-provider-tabs [aria-selected=true]')?.dataset.mode;
      const player=!M.page && M.activeTab()?.face==='watch' ? M.activeTab() : null;
      if (mode) item.socialMode=mode;
      if (state?.section === item.section && state.tabId === item.tabId && state.socialMode===item.socialMode) return;
      const url=new URL(location.href);
      for (const key of ['post','video','feed','library','tab']) url.searchParams.delete(key);
      if(player?.post)url.searchParams.set('post',player.post.id);
      else if(player?.video_id)url.searchParams.set('video',player.video_id);
      if (mode) {
        url.searchParams.set('library',mode==='library'?'social':mode);
        if(mode==='library')url.searchParams.set('tab','library');
        else url.searchParams.delete('tab');
        if(mode!=='library')url.searchParams.set('feed','1');
        else url.searchParams.delete('feed');
      } else if (M.page==='library') {
        url.searchParams.set('library','social');
        url.searchParams.delete('feed');
      } else if (state?.socialMode) {
        url.searchParams.delete('library');
        url.searchParams.delete('feed');
      }
      if (!compact.matches) history.replaceState({...history.state,...item},'',url);
      else if (state?.muninnDepth == null)
        history.replaceState({...item,muninnDepth:0},'',url);
      else history.pushState({...item,muninnDepth:state.muninnDepth+1},'',url);
    }
    window.addEventListener('muninn-social-tab',remember);
    window.addEventListener('popstate',async e=>{
      if (!compact.matches || e.state?.muninnDepth == null) return;
      restoring = true;
      try {
        sheet.close();
        const {tabId,section} = e.state;
        if(e.state.socialMode && M.pages[section]?.showFeed) {
          if(M.page===section) {
            M.pages[section].showFeed(e.state.socialMode);
          } else {
            M.socialStart=e.state.socialMode;
            M.watch?.prepareBackground();
            M.page=section; M.render();
          }
          return;
        }
        if (M.tabs.list.some(tab=>tab.id === tabId)) await M.activateTab(tabId);
        else sidebar('browse').click();
        if (section === 'search') M.openSearch();
        else if (section && M.pages[section]) { M.page=section; M.render(); }
      } finally { restoring=false; sync(); }
    });
    function sync() {
      remember();
      if (!compact.matches) return;
      const key = $('#sidebar [aria-current=page][data-page]')?.dataset.page;
      const page = M.page;
      const watch = !page && M.activeTab()?.face === 'watch';
      const useBack = !$('#nav-back').disabled || history.state?.muninnDepth > 0;
      back.hidden = !useBack;
      logo.hidden = useBack;
      title.textContent = page ? (M.pages[page]?.title || 'Muninn') :
        watch ? 'Player' : 'Muninn';
      count.textContent = String(M.tabs.list.length);
      tabList.setAttribute('aria-label','Open tabs, '+count.textContent);
      for (const [name,btn] of buttons) {
        const on = key === name || (name === 'more' && ['feeds','rules','settings','diagnostics'].includes(page));
        if (on) btn.setAttribute('aria-current','page');
        else btn.removeAttribute('aria-current');
      }
      const q = $('#youtube-browse input[type=search]');
      if (q) {
        q.placeholder = 'Search YouTube or paste a link';
        q.enterKeyHint = 'search';
        q.autocapitalize = 'none';
      }
    }
    const chrome = new MutationObserver(sync);
    chrome.observe($('#side-nav'),{subtree:true,attributes:true,attributeFilter:['aria-current']});
    chrome.observe($('#tabstrip'),{childList:true,attributes:true,attributeFilter:['data-active']});
    chrome.observe($('#nav-back'),{attributes:true,attributeFilter:['disabled']});
    chrome.observe($('#youtube-browse'),{childList:true});
    chrome.observe(app,{attributes:true,attributeFilter:['data-page-open']});
    function applySize() {
      if (!compact.matches && sheet.open) sheet.close();
      if (compact.matches) setupSearch();
      sync();
      M.scheduleLayout();
    }
    compact.addEventListener('change',applySize);
    applySize();
  });
})();
