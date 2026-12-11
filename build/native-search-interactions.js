/* Runs only in the hosted debug WKWebView, with local synthetic search data. */
(function(root) {
  async function run(tabs, checkpoint) {
    const M=root.Muninn, original={api:M.api,newTab:M.newTab,openVideo:M.openVideo,openChannel:M.openChannel,settings:{...M.settings},state:M.searchState,offline:M.offline};
    const results=[], calls=[], actions=[], onlineCalls=[], delayed=[];
    let group='layout-keyboard', assertionError;
    const check=(name,ok,detail)=>{
      results.push({name,passed:!!ok,detail:detail??null});
      if(!ok) {
        assertionError=Error(name+': '+JSON.stringify(detail));
        throw assertionError;
      }
    };
    const waitMs=220;
    let completedWaits=0, elapsedWaitMs=0, lagReported=false;
    const settle=()=>new Promise(resolve=>{
      const started=performance.now();
      setTimeout(()=>{
        elapsedWaitMs+=performance.now()-started;
        completedWaits++;
        // Sample completed waits even if the next wait never returns. This does
        // not measure the outstanding wait or identify the cause of the excess.
        if(!lagReported && elapsedWaitMs-completedWaits*waitMs>=5000) {
          lagReported=true;
          checkpoint('timer-lag');
        }
        resolve();
      },waitMs);
    });
    const rows=(band=1)=>[...document.querySelectorAll('[data-band="'+band+'"].search-columns .search-result')];
    const choose=(key,value)=>document.querySelector('[data-filter="'+key+'"] [data-value="'+value+'"]').click();
    const key=value=>{const event=new KeyboardEvent('keydown',{key:value,bubbles:true,cancelable:true});document.activeElement.dispatchEvent(event);return event;};
    const query=async text=>{const el=document.querySelector('#universal-query');el.value=text;el.dispatchEvent(new Event('input'));await settle();};
    const sources={
      '/api/library':[
        {video_id:'SrchSaved01',title:'Fixture protected',channel:'Fixture creator',duration_seconds:123,state:'protected',status:'complete',protected:true},
        {video_id:'SrchCache01',title:'Fixture cache',state:'complete',status:'complete',protected:false},
        {video_id:'SrchLinks01',title:'Fixture link',state:'link',saved_link:true},
      ],
      '/api/channels':[{channel_id:'UC-fixture-saved',name:'Fixture channel',source:'browsing'},{channel_id:'UC-fixture-browsed',name:'Fixture incidental',source:'browsing'}],
      '/api/subscriptions':[{channel_id:'UC-fixture-saved',name:'Fixture channel',enabled:false}],
      '/api/channel-groups':[],
    };
    M.api=async function(method,path,body,opts) {
      if(method==='GET' && Object.hasOwn(sources,path)) {calls.push(path);return sources[path];}
      if(method==='POST'&&path==='/api/search') {
        onlineCalls.push({...body});
        const items=body.category==='channels'?[{id:'UCabcdefghijklmnopqrstuv',kind:'channel',title:body.query+' channel',channel:'Online'}]:
          [{id:body.category==='live'?'SrchLive001':'SrchSaved01',kind:'video',title:body.query+' '+body.category,channel:'Online',duration_seconds:321,live:body.category==='live'},
            {id:'SrchCache01',kind:'video',title:body.query+' second',channel:'Online'}];
        if(body.query==='slow')return new Promise(resolve=>delayed.push(()=>resolve({items:items.map(row=>({...row,title:'STALE'}))})));
        return {items};
      }
      return original.api(method,path,body,opts);
    };
    M.newTab=async url=>{actions.push(['live',url]);return 0;};
    M.openVideo=async id=>{actions.push(['video',id]);};
    M.openChannel=async id=>{actions.push(['channel',id]);};
    try {
      // Persisted layout is exercised through the production settings API.
      for(const layout of ['vertical','horizontal']) {
        await M.setTabLayout(layout);
        checkpoint(layout); // Only the two fixed layout names above.
        await settle();
        const app=document.querySelector('#app'), rail=document.querySelector('.tabrow').getBoundingClientRect(), content=document.querySelector('#content').getBoundingClientRect();
        const nodes=[...document.querySelectorAll('#tabstrip .tab')].filter(n=>tabs.includes(Number(n.dataset.id)));
        check(layout+' preference applied',app.dataset.tabsLayout===layout && M.settings.tab_layout===layout,{layout:app.dataset.tabsLayout});
        check(layout+' tabs do not overlap content',layout==='vertical'?content.left>=rail.right-1:content.top>=rail.bottom-1,{content:content.toJSON(),rail:rail.toJSON()});
        check(layout+' tab controls fit',nodes.length===2&&nodes.every(n=>{const a=n.getBoundingClientRect(),b=n.querySelector('.tab-close').getBoundingClientRect();return b.left>=a.left&&b.right<=a.right&&b.top>=a.top&&b.bottom<=a.bottom;}),nodes.length);
        if(layout==='vertical') check('vertical tabs stack',nodes[1].getBoundingClientRect().top>=nodes[0].getBoundingClientRect().bottom-1);
        await M.activateTab(tabs[0]);await settle();
        const buttons=[...document.querySelectorAll('#tabstrip .tab-main')].filter(b=>!b.parentNode.hidden);
        for(const [key,delta] of [['H',-1],['K',-1],['J',1],['L',1]]) {
          const index=buttons.findIndex(b=>Number(b.parentNode.dataset.id)===M.tabs.active);
          const expected=Number(buttons[(index+delta+buttons.length)%buttons.length].parentNode.dataset.id);
          buttons[index].focus();buttons[index].dispatchEvent(new KeyboardEvent('keydown',{key,shiftKey:true,bubbles:true,cancelable:true}));await settle();
          check(layout+' Shift+'+key+' activates adjacent tab',M.tabs.active===expected,{active:M.tabs.active,expected});
          await M.activateTab(tabs[0]);await settle();
        }
        for(const shiftKey of [false,true]) {
          const before=M.tabs.active, button=buttons.find(b=>Number(b.parentNode.dataset.id)===before);
          button.focus();button.dispatchEvent(new KeyboardEvent('keydown',{key:'Tab',ctrlKey:true,shiftKey,bubbles:true,cancelable:true}));await settle();
          check(layout+' Ctrl+'+(shiftKey?'Shift+':'')+'Tab leaves active tab unchanged',M.tabs.active===before,{active:M.tabs.active,before});
        }
      }
      checkpoint('keyboard');
      group='local-navigation';
      window.muninnOpenSettings();checkpoint('settings');
      M.settings.offline_mode=false;M.offline=false;
      M.searchState={query:'Fixture',scope:'all',saved:'all',onlineType:'all'};
      M.openSearch();checkpoint('legacy-open');await settle();
      check('legacy all-types state becomes Videos',M.searchState.onlineType==='videos');
      checkpoint('legacy-ready');
      window.muninnOpenSettings();calls.length=0;
      M.searchState={query:'Fixture',scope:'all',saved:'all'};
      M.openSearch();checkpoint('fresh-open');await settle();
      check('fresh search defaults to Videos only',M.searchState.onlineType==='videos'&&document.querySelectorAll('[data-band="0"].search-columns .search-column').length===1);
      check('search focuses input',document.activeElement?.id==='universal-query');
      check('local search reads all local sources',calls.length===4,calls);
      check('local typing never launches remote search',actions.length===0&&onlineCalls.length===0,{actions,onlineCalls});
      checkpoint('local');
      group='layout-keyboard';
      check('filters are visible side buttons without dropdowns',!document.querySelector('.search-page select')&&document.querySelectorAll('.search-filters [aria-pressed]').length===10);
      const online=document.querySelector('[aria-label="Online results"]'),local=document.querySelector('[aria-label="Local results"]'),rail=document.querySelector('.search-filters');
      const assertLayout=label=>{
        const a=online.getBoundingClientRect(), b=local.getBoundingClientRect(), field=document.querySelector('#universal-query').getBoundingClientRect();
        check(label+' online above query and local below query',a.bottom<=field.top&&b.top>=field.bottom&&rail.getBoundingClientRect().right<=a.left,{online:a.toJSON(),field:field.toJSON(),local:b.toJSON()});
        check(label+' cards stay inside their columns',[...document.querySelectorAll('.search-result')].every(n=>{const r=n.getBoundingClientRect(),c=n.closest('.search-column').getBoundingClientRect();return r.left>=c.left&&r.right<=c.right+1&&!!n.querySelector('.search-media')&&!!n.querySelector('.search-creator');}));
      };
      assertLayout('initial');
      group='local-navigation';
      check('saved and unsaved are both explicit',rows().filter(n=>n.dataset.searchKind==='library').map(n=>n.querySelector('.badge')?.textContent).join('|')==='Saved|Not saved|Saved');
      check('incidental channels are excluded',rows().filter(n=>n.dataset.searchKind==='channels').length===1);
      const typing=key('j');check('hjkl stays normal text in query input',!typing.defaultPrevented&&document.activeElement.id==='universal-query');
      key('ArrowDown');check('Down from query enters local results before online submission',document.activeElement.dataset.band==='1');
      key('j');check('j moves to next local result',document.activeElement.dataset.id==='SrchCache01');
      key('l');check('l moves to the next local type',document.activeElement.dataset.searchKind==='channels');
      key('h');check('h returns to previous local type',document.activeElement.dataset.searchKind==='library');
      key('Escape');check('Escape returns to query',document.activeElement.id==='universal-query');
      choose('scope','library');choose('saved','unsaved');
      check('not-saved filter selects disposable cache',rows().length===1&&rows()[0].dataset.id==='SrchCache01');
      rows()[0].click();await settle();check('library result opens the selected video',actions.at(-1)?.[1]==='SrchCache01',actions);
      choose('saved','saved');check('saved filter includes protected media and saved links',rows().length===2);
      await query('no-local-result');check('no-results explanation is actionable',local.textContent.includes('No local matches'));
      check('no-results does not launch online search',actions.length===1);
      choose('scope','all');choose('saved','all');await query('Fixture');
      checkpoint('online');
      group='online-navigation';
      document.querySelector('#universal-query').focus();document.querySelector('.search-query').requestSubmit();await settle();
      check('Enter fetches Videos only',onlineCalls.length===1&&onlineCalls[0].category==='videos',onlineCalls);
      check('online results rendered without opening a browser tab',rows(0).length===2&&rows(0).every(n=>n.dataset.searchKind==='videos')&&actions.length===1,actions);
      check('first online result receives focus after Enter',document.activeElement.dataset.band==='0'&&document.activeElement.dataset.column==='0'&&document.activeElement.dataset.row==='1');
      group='layout-keyboard';
      assertLayout('populated');
      group='online-navigation';
      check('video cards show duration metadata',rows(0)[0].querySelector('.search-media-label')?.textContent==='5:21');
      check('media-first video results show artwork',!!rows(0)[0].querySelector('.search-media img'));
      key('Escape');key('ArrowUp');check('Up from query enters online results',document.activeElement.dataset.band==='0');
      key('Escape');key('ArrowDown');check('Down from query enters local results even with online matches',document.activeElement.dataset.band==='1');
      key('Escape');key('ArrowUp');
      check('Up from query focuses the first online result',document.activeElement.dataset.band==='0'&&document.activeElement.dataset.column==='0'&&document.activeElement.dataset.row==='1');
      key('ArrowRight');check('Right selects empty Live without fetching and focuses its heading',M.searchState.onlineType==='live'&&document.activeElement.dataset.row==='0'&&onlineCalls.length===1&&rows(0).length===0);
      key('h');check('h returns to cached Videos without fetching',M.searchState.onlineType==='videos'&&rows(0).length===2&&onlineCalls.length===1);
      key('ArrowDown');key('j');check('Down moves inside Videos',document.activeElement.dataset.row==='2');
      key('k');key('j');check('k and j move through video results',document.activeElement.dataset.row==='2');
      choose('onlineType','live');check('switching to Live does not fetch and explains Enter',rows(0).length===0&&onlineCalls.length===1&&online.textContent.includes('Press Enter'));
      const emptyHeading=online.querySelector('.search-type');emptyHeading.focus();emptyHeading.click();await settle();
      check('activating the empty Live heading fetches selected category and enters results',onlineCalls.length===2&&onlineCalls.at(-1).category==='live'&&rows(0).every(n=>n.dataset.searchKind==='live')&&document.activeElement.dataset.row==='1',onlineCalls);
      choose('onlineType','channels');check('switching to Channels does not fetch',rows(0).length===0&&onlineCalls.length===2);
      document.querySelector('.search-query').requestSubmit();await settle();
      check('Enter fetches selected Channels category only',onlineCalls.length===3&&onlineCalls.at(-1).category==='channels'&&rows(0).length===1&&!!rows(0)[0].querySelector('.search-avatar'),onlineCalls);
      rows(0)[0].click();await settle();check('online channel result opens channel',actions.at(-1)?.[0]==='channel'&&actions.at(-1)?.[1]==='UCabcdefghijklmnopqrstuv',actions);
      group='stale-cache';
      choose('onlineType','videos');check('switching back reuses current-query Videos without fetching',rows(0).length===2&&onlineCalls.length===3);
      choose('onlineType','live');check('Live results are cached separately',rows(0).length===2&&rows(0)[0].dataset.searchKind==='live'&&onlineCalls.length===3);
      group='online-navigation';
      choose('onlineType','videos');rows(0)[0].focus();key('ArrowDown');key('ArrowDown');
      check('Down walks from online results to local band',document.activeElement.dataset.band==='1');
      key('ArrowUp');check('Up returns to online results',document.activeElement.dataset.band==='0');
      checkpoint('narrow');
      group='layout-keyboard';
      const shell=document.querySelector('.search-page'),oldWidth=shell.style.maxWidth;
      try {
        shell.style.maxWidth='560px';await settle();assertLayout('narrow');
        rows(0)[0].focus();key('l');key('j');check('narrow keyboard type switch enters cached Live result',M.searchState.onlineType==='live'&&!!document.activeElement.closest('.search-result')&&onlineCalls.length===3);
        choose('onlineType','videos');
      } finally { shell.style.maxWidth=oldWidth; }
      await settle();
      checkpoint('stale');
      group='stale-cache';
      key('Escape');await query('slow');document.querySelector('.search-query').requestSubmit();
      checkpoint('stale-slow-submit');await settle();
      await query('fast');document.querySelector('.search-query').requestSubmit();
      checkpoint('stale-fast-submit');await settle();
      for(const resolve of delayed)resolve();
      checkpoint('stale-fast-release');await settle();
      check('stale online responses never replace a newer submitted search',rows(0).length===2&&rows(0).every(n=>!n.textContent.includes('STALE')&&n.textContent.includes('fast')));
      choose('onlineType','live');check('new query never reuses old-category results',rows(0).length===0&&onlineCalls.length===5);
      await query('slow');document.querySelector('.search-query').requestSubmit();
      checkpoint('stale-live-submit');await settle();
      choose('onlineType','videos');document.querySelector('#universal-query').focus();
      for(const resolve of delayed)resolve();
      checkpoint('stale-live-release');await settle();
      check('response for another selected type does not change results or steal query focus',rows(0).length===0&&document.activeElement.id==='universal-query'&&onlineCalls.length===6);
      choose('onlineType','live');check('background category result remains cached for its query',rows(0).length===2&&rows(0).every(n=>n.dataset.searchKind==='live')&&onlineCalls.length===6);
      choose('onlineType','videos');
      checkpoint('stale-live-checked');
      await query('typed but not submitted');check('editing hides stale online results without fetching',rows(0).length===0&&onlineCalls.length===6);
      checkpoint('offline');
      group='offline';
      await query('offline');
      // The settings poll replaces M.settings. Scope the synthetic flag to
      // the synchronous draw and submit, rather than holding it over a wait.
      const settings=M.settings, previousOffline=settings.offline_mode;
      try {
        settings.offline_mode=true;
        choose('scope','all'); // Real filter handler redraws synchronously.
        check('offline search blocks live request',document.querySelector('#search-youtube').disabled);
        document.querySelector('.search-query').requestSubmit();
      } finally { settings.offline_mode=previousOffline; }
      await settle();check('offline Enter does not fetch',onlineCalls.length===6);
      checkpoint('tabs');
      group='tabs';
      choose('scope','tabs');await query('');
      // The keyboard loop leaves tabs[0] active. Click the other tab's result
      // so this assertion cannot pass by leaving selection unchanged.
      const tabRow=rows().find(n=>Number(n.dataset.id)===tabs[1]);check('open tab is searchable',!!tabRow);
      check('tab result starts inactive',M.tabs.active!==tabs[1],M.tabs.active);
      tabRow.click();await settle();check('tab result activates existing native tab',M.tabs.active===tabs[1]&&M.page===null,M.tabs.active);
      checkpoint('reopen');
      window.muninnOpenSettings();checkpoint('reopen-settings');
      const count=M.tabs.list.length;
      window.muninnFocusAddress();checkpoint('reopen-focus');
      await settle();checkpoint('reopen-settled');
      check('Cmd+L hook opens search from Settings without a new tab',M.page==='search'&&document.activeElement.id==='universal-query'&&M.tabs.list.length===count);
      group='online-navigation';
      choose('scope','all');await query('Fixture');document.querySelector('.search-query').requestSubmit();checkpoint('submitted');await settle();
      const finalCall=onlineCalls.at(-1), finalRows=rows(0);
      check('reopened Search renders online results for capture',onlineCalls.length===7&&finalCall?.query==='Fixture'&&finalCall.category==='videos'&&finalRows.length===2&&finalRows.every(n=>n.dataset.searchKind==='videos'),onlineCalls);
      checkpoint('complete');
      return {passed:true,results};
    } catch (error) {
      // Only check()'s own throw is structured. Cleanup can still override it.
      if(!assertionError || error!==assertionError) throw error;
      return {searchAssertion:group,error:String(error)};
    } finally {
      checkpoint('cleanup'); // May follow an early fixture failure.
      try {
        M.api=original.api;M.newTab=original.newTab;M.openVideo=original.openVideo;M.openChannel=original.openChannel;
        M.searchState=original.state;M.settings=original.settings;M.offline=original.offline;M.applyAppearance();
      } finally {
        // Still attempt persisted layout restoration if applying appearance throws.
        checkpoint('restore');
        await M.setTabLayout(original.settings.tab_layout||'horizontal');
        checkpoint('restored');
      }
    }
  }
  root.__muninnNativeSearchInteractions=async function(tabs, checkpointId) {
    // Best-effort markers through the existing debug-only reply writer.
    const checkpoint=phase=>{
      if(typeof checkpointId!=='string' || !/^native[0-9]{4,}$/.test(checkpointId)) return;
      try {
        root.__TAURI_INTERNALS__.invoke('e2e_result', {
          id:checkpointId+'-search-'+phase, value:''
        }).catch(()=>{});
      } catch (_) {}
    };
    checkpoint('entered');
    try { return await run(tabs, checkpoint); }
    finally { checkpoint('settled'); }
  };
})(window);
