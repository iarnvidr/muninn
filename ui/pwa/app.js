(() => {
  'use strict';
  const M = window.MuninnWebModel, DB = window.MuninnWebStore, $ = s => document.querySelector(s);
  // Read mode from the server-stamped HTML, never infer it from a failed API.
  // A missing/stale marker must never enable a token form in production.
  const authMode = document.querySelector('meta[name="muninn-auth-mode"]')?.content;
  const tokenLogin = authMode === 'token';
  // The source browser is available only when injected by the guarded
  // Chromium gateway. Standalone Rust PWA and offline-only clients do not
  // expose nonfunctional browsing controls.
  // The gateway stamps this marker into a fresh response. Safari may launch
  // an older, authenticated offline shell that lacks it even while the server
  // already supports Browse. Recover through a real protected capability probe.
  const clientProxy = document.querySelector('meta[name="muninn-client-proxy"]')?.content === 'enabled';
  let browserEnabled = document.querySelector('meta[name="muninn-source-browser"]')?.content === 'enabled';
  const state = {view:browserEnabled && navigator.onLine ? 'browse' : navigator.onLine ? 'server' : 'device',signedIn:false,entries:[],device:[],feeds:[],feed:null,desktopFeedError:false,kind:'',snapshot:null,sourceChoice:'server',
    transfer:null,playerURL:null,playingDeviceId:null,watchController:null,epoch:0,refreshing:null};
  let sourceProbeSequence=0, sourceProbePromise=null;
  let installPrompt, progressWrite = 0, browserRecovery = null, workspaceChosen = false, watchVideoId = null, watchOffsetSeconds = null, watchSourceDuration = null, snapshotPageSequence = 0;
  function revealBrowse() {
    if(!$('#browser-host')) return false;
    browserEnabled=true;
    for(const b of document.querySelectorAll('[data-view]')) if(b.dataset.view === 'browse') b.hidden=false;
    const brand=$('#muninn-home');brand.dataset.view='browse';brand.title='Browse YouTube and TikTok';
    brand.setAttribute('aria-label','Muninn · Browse');
    return true;
  }
  if(browserEnabled) revealBrowse();
  // A partially loaded recovery must not permanently disable retries or
  // install duplicate discovery/advanced-browser event handlers.
  const recoveryAssets=new Set();
  let recoveryMarker=browserEnabled, browseAssetsReady=false, initialBrowsePending=browserEnabled;
  async function loadRecoveryAsset(url,stylesheet=false) {
    if(recoveryAssets.has(url))return;
    const asset=document.createElement(stylesheet?'link':'script');
    if(stylesheet){asset.rel='stylesheet';asset.href=url;}else asset.src=url;
    await new Promise((resolve,reject)=>{
      asset.addEventListener('load',resolve,{once:true});
      asset.addEventListener('error',()=>{
        asset.remove();
        reject(new Error('Browse asset unavailable'));
      },{once:true});
      document.head.append(asset);
    });
    recoveryAssets.add(url);
  }
  // Online Browse opens the real provider websites by default. Keep the
  // captured-card feed explicitly addressable and preserve offline startup.
  // Wait until both gateway scripts have mounted, including stale-shell recovery.
  const requestedBrowse = window.location?.search
    ? new URLSearchParams(window.location.search).get('browse') : null;
  let websitesLinkPending = requestedBrowse === 'websites' ||
    (requestedBrowse !== 'captured' && navigator.onLine);
  function openRequestedWebsites() {
    if(clientProxy || !websitesLinkPending || !browseAssetsReady || !navigator.onLine)return;
    // Do not redirect a deliberate workspace selection on a slow startup.
    if(requestedBrowse!=='websites' && state.view!=='browse'){websitesLinkPending=false;return;}
    const entry=$('#pwa-toolbar-websites');
    if(!entry)return;
    websitesLinkPending=false;
    if(entry.getAttribute('aria-pressed')!=='true')entry.click();
  }
  async function recoverBrowse() {
    // Standalone PWA cannot provide remote-browser capabilities.
  }
  const notice = (text, bad=false) => { $('#notice').textContent=text; $('#notice').classList.toggle('error',bad); };
  const el = (tag, text, className) => { const n=document.createElement(tag); if(text!==undefined)n.textContent=text; if(className)n.className=className; return n; };
  const button = (text, action) => { const n=el('button',text); n.type='button'; n.addEventListener('click',()=>Promise.resolve().then(action).catch(e=>notice(e.message,true))); return n; };
  async function api(path, {method='GET',body,signal,isCurrent=()=>true}={}) {
    const epoch=state.epoch;
    const response=await fetch(path,{method,credentials:'same-origin',cache:'no-store',signal,
      headers:{'X-Muninn-Client':'pwa',...(body?{'Content-Type':'application/json'}:{})},
      body:body?JSON.stringify(body):undefined});
    const value=await response.json();
    if(!response.ok){if(response.status===401&&path==='/api/session'&&epoch===state.epoch&&isCurrent())setConnection(false);throw Object.assign(new Error(value.error||'Server request failed.'),{status:response.status,reason:value.reason==='server_offline'?value.reason:undefined});}
    return value;
  }
  function setConnection(signedIn) {
    state.signedIn=signedIn;
    $('#connection').textContent=!navigator.onLine?'Offline · device copies available':signedIn?'Connected to server':'Server not connected';
    $('#login-panel').hidden=signedIn||!navigator.onLine||!tokenLogin;
    $('#logout').hidden=!signedIn||!tokenLogin;
    $('#queue-panel').hidden=!signedIn||state.view!=='server';
  }
  function stopPlayer() {
    state.playingDeviceId=null;watchVideoId=null;
    $('#player-comments').hidden=true;
    commentsRequest=null;
    commentsNeedBackgroundRetry=false;
    commentsServerOffline=false;
    $('#player-comments .comments').replaceChildren();
    const player=$('#player');player.onloadedmetadata=null;player.pause();player.removeAttribute('src');player.load();
    if(state.hls){state.hls.destroy();state.hls=null;}
    if(state.playerURL)URL.revokeObjectURL(state.playerURL);
    state.playerURL=null;watchOffsetSeconds=null;watchSourceDuration=null;state.watchController?.abort();state.watchController=null;$('#player-panel').hidden=true;
  }
  async function play(record) {
    const epoch=state.epoch,blob=await DB.get(record.id);
    if(epoch!==state.epoch)return;
    if(!blob){await loadDevice();throw new Error('This device copy is no longer available. Save it again from the server.');}
    stopPlayer();state.playerURL=URL.createObjectURL(blob);state.playingDeviceId=record.id;
    const player=$('#player');player.src=state.playerURL;$('#playing-title').textContent=record.title||record.video_id;
    $('#player-panel').hidden=false;
    player.onloadedmetadata=()=>{if(record.position_seconds>0&&record.position_seconds<player.duration)player.currentTime=record.position_seconds;};
    try {await player.play();} catch {notice('Copy ready. Press Play in the player; this browser may require a direct tap.');}
  }
  // The server's authenticated /media route supports byte ranges. A completed
  // video can play immediately from Muninn without storing a second local copy.
  // Offline playback remains the explicit IndexedDB path in play().
  async function playServer(record) {
    if(clientProxy)return saveAndPlay(record);
    if(!state.signedIn||!M.complete(record)||!record.id)
      throw new Error('A completed server video and an active session are required.');
    stopPlayer();
    const player=$('#player');
    player.src='/media/'+encodeURIComponent(record.id);
    $('#playing-title').textContent=record.title||record.video_id;
    $('#player-panel').hidden=false;
    try{await player.play();}catch{notice('Video ready. Press Play to start streaming from your server.');}
  }
  async function loadDevice() {
    try{state.device=await DB.list();$('#device-count').textContent=state.device.length;}
    catch(error){state.device=[];notice('Device storage: '+error.message,true);}
  }
  async function copy(url) {
    if(!url)throw new Error('The source URL was not recorded.');
    try{await navigator.clipboard.writeText(url);notice('URL copied.');}
    catch{$('#copy-value').value=url;$('#copy-fallback').hidden=false;$('#copy-value').focus();$('#copy-value').select();}
  }
  // The PWA uses the same library-card structure and CSS classes as the desktop.
  // Only PWA-safe actions are exposed; no native shell or provider iframe.
  function card(record, device=false, desktop=false, offerDownload=false) {
    const article=el('article',undefined,'library-video-card');
    const cover=el('div',undefined,'library-card-image');
    const validVideo=M.validId(record.video_id);
    const artwork=!device&&validVideo?(desktop?M.desktopArtwork(record):'/thumb/'+record.video_id):null;
    if(artwork) {
      const img=el('img');img.src=artwork;img.alt='';
      img.loading='lazy';img.addEventListener('error',()=>img.replaceWith(el('span','Video','pwa-empty-art')));
      cover.append(img);
    } else {
      cover.append(el('span',device?'Offline copy':'Video','pwa-empty-art'));
    }
    article.append(cover);
    const info=el('div',undefined,'library-card-info');
    const heading=el('h3',undefined,'pwa-card-title');
    heading.append(el('span',record.title||(validVideo?'Video '+record.video_id:'Untitled video'),'library-card-title'));
    info.append(heading);
    info.append(el('p',record.channel||'Channel not recorded','pwa-card-info'));
    info.append(el('p',device?'Saved on this device · '+M.bytes(record.size_bytes):desktop?'Desktop · read-only metadata':
      (M.complete(record)?'Ready on server':record.status||'Not downloaded')+' · '+M.bytes(record.size_bytes),'pwa-card-status'));
    const actions=el('div',undefined,'pwa-card-actions');
    if(desktop){
      // A Desktop row is not a server entry or a local copy. Only a validated
      // video ID can cross over to the independent server Watch/queue paths.
      if(validVideo){
        actions.append(button('Watch',()=>playWatch(record.video_id,record.title)));
        if(offerDownload)actions.append(button('Download on server',()=>queue(record.video_id)));
        actions.append(button('Copy video URL',()=>copy(M.videoURL(record.video_id))));
      }
      info.append(actions);article.append(info);return article;
    }
    if(record.error)info.append(el('p',record.error,'error'));
    const saved=state.device.find(d=>d.id===record.id);
    if(!device&&validVideo)actions.append(button('Watch',()=>playWatch(record.video_id,record.title)));
    if(!device&&M.complete(record)&&!clientProxy)actions.append(button('Play from server',()=>playWatch(record.video_id,record.title)));
    if(!device&&M.complete(record)&&clientProxy&&!saved)actions.append(button('Save and play locally',()=>saveAndPlay(record)));
    if(device||saved)actions.append(button('Play local copy',()=>play(device?record:saved)));
    else if(M.complete(record))actions.append(button('Save to device',()=>saveDevice(record)));
    if(device)actions.append(button('Remove copy',async()=>{
      if(state.playingDeviceId===record.id)stopPlayer();await DB.remove(record.id);await loadDevice();render();
    }));
    if(!device&&['failed','canceled'].includes(record.status))actions.append(button('Retry download',async()=>{
      await api('/api/entries/'+encodeURIComponent(record.id)+'/retry',{method:'POST'});await refresh();
    }));
    if(!device&&['queued','downloading'].includes(record.status))actions.append(button('Cancel server download',async()=>{
      await api('/api/entries/'+encodeURIComponent(record.id)+'/cancel',{method:'POST'});await refresh();
    }));
    if(!device&&!record.id)actions.append(button('Download on server',()=>queue(record.video_id,record.title)));
    actions.append(button('Copy video URL',()=>copy(M.sourceURL(record.source_url)||M.videoURL(record.video_id))));
    info.append(actions);article.append(info);return article;
  }
  function isCurrentWatch(controller) {
    return state.watchController===controller&&!controller.signal.aborted;
  }
  function cancelWatchStartup() {
    // Once media is attached, navigation should leave playback alone.
    if(state.watchController&&watchVideoId===null)stopPlayer();
  }
  const waitForWatchPoll = signal => watchDelay(signal, 1000);
  function watchDelay(signal, ms) {
    return new Promise(resolve=>{
      if(signal.aborted){resolve();return;}
      const finish=()=>{clearTimeout(timer);signal.removeEventListener('abort',finish);resolve();};
      const timer=setTimeout(finish,ms);
      signal.addEventListener('abort',finish,{once:true});
    });
  }
  let commentsRequest=null, commentsNeedBackgroundRetry=false, commentsServerOffline=false;
  async function readCommentsWithRetry(read, controller, action, current) {
    for(let attempt=0;attempt<3&&current();attempt++) {
      console.info('ui.comments.requested',{action,attempt:attempt+1});
      try{return await read();}catch(error){
        if(!current())return;
        if(attempt===2||(error.status>=400&&error.status<500&&error.status!==429))throw error;
        await watchDelay(controller.signal,250*2**attempt);
      }
    }
  }
  async function loadWatchComments(id, controller, watchStatus, retryBackground = false) {
    if(commentsRequest||!isCurrentWatch(controller))return;
    const request=commentsRequest={};
    const current=()=>commentsRequest===request&&isCurrentWatch(controller);
    const options={signal:controller.signal};
    const supported=!id.startsWith('tt_');
    let loading=false, backgroundFailed=false;
    let restartPending=supported&&retryBackground, detailPending=false;
    function observe(result){
      if(!supported)return;
      if(typeof result.comments_server_offline==='boolean')commentsServerOffline=result.comments_server_offline;
      loading=result.comments_loading===true;
      backgroundFailed=result.comments_failed===true;
      if(result.comments_cached===true)commentsNeedBackgroundRetry=false;
      else if(backgroundFailed||result.comments_cached===false)commentsNeedBackgroundRetry=true;
    }
    if(watchStatus)observe(watchStatus);
    const panel=$('#player-comments'), status=$('#player-comments-status');
    const refresh=$('#player-comments-refresh'), retry=$('#player-comments-retry');
    panel.hidden=false;refresh.hidden=false;refresh.disabled=true;retry.hidden=true;
    status.textContent='Loading comments…';
    const reload=()=>loadWatchComments(id,controller);
    refresh.onclick=retry.onclick=reload;
    try {
      if(!navigator.onLine)throw Object.assign(new Error('Offline'),{reason:'offline'});
      let statusError;
      try {
        if(!watchStatus){
          let result=await readCommentsWithRetry(()=>api('/api/watch/'+id,options),controller,'status',current);
          if(!current())return;
          observe(result);
          // Observe first: a previous POST may have succeeded despite a lost response.
          if(restartPending && !commentsServerOffline && result.comments_cached!==true && result.comments_loading!==true){
            console.info('ui.comments.requested',{action:'retry_background',attempt:1});
            result=await api('/api/watch/'+id+'/comments/retry',{...options,method:'POST'});
            if(!current())return;
          }
          restartPending=false;
          observe(result);
        }
        for(let attempts=0;loading&&attempts<30;attempts++){
          await watchDelay(controller.signal,1000);
          if(!current())return;
          const result=await readCommentsWithRetry(()=>api('/api/watch/'+id,options),controller,'status',current);
          if(!current())return;
          observe(result);
        }
      } catch(error) {
        if(!current())return;
        statusError=error;
        if(error?.reason==='server_offline')commentsServerOffline=true;
      }
      detailPending=true;
      const detail=await readCommentsWithRetry(async()=>{
        const result=await api('/api/video/'+id,options);
        if(result?.video_id!==id||!Array.isArray(result.comments?.comments)||
          result.comments.comments.some(comment=>!comment||typeof comment!=='object'||Array.isArray(comment)||typeof comment.text!=='string'))throw new Error('Invalid comments response');
        return result;
      },controller,'detail',current);
      if(!current())return;
      detailPending=false;
      if(supported&&detail.comments_fresh===true){
        commentsNeedBackgroundRetry=false;loading=false;backgroundFailed=false;
      }
      else if(supported&&detail.comments_fresh===false)commentsNeedBackgroundRetry=true;
      const comments=(detail.comments?.comments||[]).filter(comment=>!comment.is_reply);
      const list=panel.querySelector('.comments');
      if((!loading&&!backgroundFailed&&!commentsNeedBackgroundRetry)||comments.length&&!list.childElementCount)list.replaceChildren(...comments.map(comment=>
        window.MuninnComments.render(window.MuninnLib.commentView(comment))));
      if(statusError&&(detail.comments_fresh!==true||statusError.reason==='server_offline'))throw statusError;
      if(backgroundFailed||loading||commentsNeedBackgroundRetry)throw Object.assign(new Error('Background comments unavailable'),{reason:loading?'pending_timeout':'background_fetch'});
      status.textContent=list.childElementCount?'':'No comments cached for this video.';
      console.info('ui.comments.loaded',{count:list.childElementCount});
    }catch(error){
      if(!current())return;
      status.textContent=commentsServerOffline?'The server is offline.':'Comments could not load.';retry.hidden=commentsServerOffline;
      if(!detailPending&&!commentsServerOffline&&(commentsNeedBackgroundRetry||backgroundFailed||restartPending))retry.onclick=()=>loadWatchComments(id,controller,undefined,true);
      console.info('ui.comments.failed',{reason:error?.reason||(loading?'pending_or_status':error?.status?'http_error':'transport_or_response')});
    }finally{
      if(current()){commentsRequest=null;refresh.disabled=false;}
    }
  }
  async function playWatch(videoId,title) {
    stopPlayer();
    const controller=new AbortController();state.watchController=controller;
    const player=$('#player'), id=encodeURIComponent(videoId);
    try{
      let status=await api('/api/watch/'+id,{method:'POST',signal:controller.signal});
      if(!isCurrentWatch(controller))return;
      $('#playing-title').textContent=title||videoId;
      $('#player-panel').hidden=false;
      void loadWatchComments(id,controller,status);
      const initialPlaybackUrl=status.playback_url;
      let playback=status.playback||status;
      const readWatchMetadata=value=>{
        const details=value.playback||value;
        const offset=details.offset_seconds;
        if(typeof offset==='number'&&Number.isFinite(offset)&&offset>=0)watchOffsetSeconds=offset;
        const duration=details.duration_seconds??details.duration;
        if(typeof duration==='number'&&Number.isFinite(duration)&&duration>=0)watchSourceDuration=duration;
      };
      readWatchMetadata(status);
      const deadline=Date.now()+120000;
      while(true) {
        const phase=playback.state||playback.phase;
        if(playback.ready===true||phase==='ready')break;
        if(['failed','error','canceled','cancelled'].includes(phase)||playback.error)throw new Error(playback.error||'Playback failed.');
        if(Date.now()>=deadline)throw new Error('Playback is taking too long to become ready.');
        await waitForWatchPoll(controller.signal);
        if(!isCurrentWatch(controller))return;
        status=await api('/api/watch/'+id,{signal:controller.signal});
        if(!isCurrentWatch(controller))return;
        playback=status.playback||status;readWatchMetadata(status);
      }
      const url=playback.url||playback.url_path||status.playback_url||initialPlaybackUrl;
      if(!url)throw new Error('Playback is not ready yet.');
      if(url.startsWith('/media/'))player.src=url;
      else if(/\.m3u8(?:$|\?)/i.test(url)) {
        if(player.canPlayType?.('application/vnd.apple.mpegurl'))player.src=url;
        else if(window.Hls?.isSupported?.()) {const hls=new window.Hls();hls.loadSource(url);hls.attachMedia(player);state.hls=hls;}
        else throw new Error('This browser does not support HLS playback.');
      } else player.src=url;
      watchVideoId=videoId;
      let autoplayBlocked=false;
      try{await player.play();}catch{autoplayBlocked=true;}
      if(!isCurrentWatch(controller))return;
      if(autoplayBlocked)notice('Video ready. Press Play to start playback.');
      if(!state.watchProgressListener){state.watchProgressListener=()=>{if(!watchVideoId)return;api('/api/ingest/playback',{method:'POST',body:{video_id:watchVideoId,position_seconds:Math.floor((watchOffsetSeconds||0)+(player.currentTime||0)),duration_seconds:watchSourceDuration??(Number.isFinite(player.duration)?Math.round(player.duration):null),paused:player.paused}}).catch(()=>{});};player.addEventListener('timeupdate',state.watchProgressListener);}
      // Watch refreshes the server library without opening device storage.
      await refresh({readDevice:false,watchController:controller});
      if(!isCurrentWatch(controller))return;
    }catch(error){if(isCurrentWatch(controller))notice(error.message,true);}
  }
  const isSnapshotView = () => ['home','subscriptions'].includes(state.view);
  const isCollectionView = () => ['feeds','server'].includes(state.view);
  const isDesktop = () => state.sourceChoice==='desktop';
  const desktopRetryMessage = 'Desktop metadata is temporarily unavailable. Please retry.';
  const desktopLists = {library:{},feeds:{}};
  let sourceSequence=0,searchSequence=0,feedSequence=0;
  async function readDesktop(url,isCurrent,options={}) {
    const response=await fetch(url,{credentials:'same-origin',cache:'no-store',...options,redirect:'error'});
    if(isCurrent()&&response.status===503)await probeSource(isCurrent);
    return isCurrent()?response:null;
  }
  async function desktopJSON(url,isCurrent,options) {
    const response=await readDesktop(url,isCurrent,options);
    if(!response)return;
    if(!response.ok)throw new Error(desktopRetryMessage);
    return response.json();
  }
  function desktopCard(record,offerDownload=false) {
    const item=M.desktopSnapshot(record);
    return item&&card({video_id:item.video_id,title:item.title,
      channel:typeof record.channel==='string'?record.channel:undefined,artwork:record.thumbnail},false,true,offerDownload);
  }
  function desktopFeedTitle(feed) {
    return M.feedTitle({kind:feed.kind,
      query:typeof feed.query==='string'?feed.query:undefined,
      source_title:typeof feed.source_title==='string'?feed.source_title:undefined});
  }
  async function search(query) {
    const desktop=isDesktop(),sequence=++searchSequence,epoch=state.epoch;
    const isCurrent=()=>sequence===searchSequence&&epoch===state.epoch;
    const body={query,category:'videos'},results=$('#search-results');
    results.replaceChildren();
    try {
      const result=desktop?await desktopJSON(M.desktopSearchURL(),isCurrent,{method:'POST',
        headers:{'Content-Type':'application/json','X-Muninn-Client':'pwa'},body:JSON.stringify(body)}):await api('/api/search',{method:'POST',body});
      if(!isCurrent())return;
      if(desktop&&!Array.isArray(result?.items))throw new Error(desktopRetryMessage);
      for(const item of result.items||[]){
        if(desktop&&(!M.validId(item?.id)||(item.kind&&item.kind!=='video')))continue;
        const title=desktop&&typeof item.title!=='string'?item.id:item.title;
        results.append(button(title||item.id,()=>{if(isCurrent())return playWatch(item.id,title);}));
      }
      if(desktop&&!results.children.length)results.append(el('p','No videos found on Desktop.','pwa-empty'));
    } catch(error) {
      if(!isCurrent())return;
      if(desktop)results.append(el('p',desktopRetryMessage,'error'));else notice(error.message,true);
    }
  }
  function changeSource(choice) {
    cancelWatchStartup();
    state.sourceChoice=choice;
    ++sourceSequence;++feedSequence;++searchSequence;
    state.snapshot=null;state.feed=null;state.desktopFeedError=false;
    Object.assign(desktopLists,{library:{},feeds:{}});
    $('#search-results').replaceChildren();
    // Snapshot fallback must not be tied to the Watch that triggered the probe.
    render();
    if(isDesktop()&&isCollectionView())refreshDesktopLists();
  }
  function updateSourcePicker() {
    const label=$('#search-label');
    if(label)label.textContent=isDesktop()?'Search Muninn · Desktop':'Search Muninn';
    const group=$('#source-picker');
    if(!group)return;
    group.hidden=!(state.sourceAvailable&&(isSnapshotView()||isCollectionView()));
    for(const button of group.children){const selected=button.dataset.sourceChoice===state.sourceChoice;button.setAttribute('aria-pressed',String(selected));}
  }
  function setSourceAvailability(available) {
    state.sourceAvailable=available;
    if(!available&&isDesktop())changeSource('server');else updateSourcePicker();
  }
  async function probeSource(isCurrent=()=>true) {
    if(!navigator.onLine){
      ++sourceProbeSequence;sourceProbePromise=null;setSourceAvailability(false);return;
    }
    if(!sourceProbePromise){
      const sequence=++sourceProbeSequence;
      const controller=new AbortController(),timer=setTimeout(()=>controller.abort(),4000);
      sourceProbePromise=(async()=>{
        try{
          const response=await fetch('/api/sources',{method:'GET',cache:'no-store',credentials:'same-origin',signal:controller.signal,redirect:'manual'});
          if(response.status!==200||!response.headers.get('content-type')?.includes('application/json'))return false;
          const data=await response.json();
          return Object.keys(data).length===2&&data.source==='desktop'&&data.status==='available';
        }catch{return false;}
      })().finally(()=>{
        clearTimeout(timer);
        if(sequence===sourceProbeSequence)sourceProbePromise=null;
      });
    }
    const sequence=sourceProbeSequence,available=await sourceProbePromise;
    if(sequence===sourceProbeSequence&&isCurrent())setSourceAvailability(available);
  }
  for(const button of $('#source-picker')?.children||[])button.addEventListener('click',()=>{
    const choice=button.dataset.sourceChoice;
    if($('#source-picker').hidden||choice===state.sourceChoice)return;
    changeSource(choice);
  });
  function render(watchController,reloadSnapshot=true) {
    for(const tab of document.querySelectorAll('[data-view]')){
      const selected=tab.dataset.view===state.view;
      tab.setAttribute('aria-pressed',String(selected));
      if(typeof tab.className==='string'&&tab.className.split(/\s+/).includes('side-item')){
        if(selected)tab.setAttribute('aria-current','page');else tab.removeAttribute('aria-current');
      }
    }
    const browsing=browserEnabled && state.view==='browse',device=state.view==='device',feeds=state.view==='feeds',snapshotView=isSnapshotView();
    const desktop=isDesktop()&&isCollectionView();
    const feedList=desktop?desktopLists.feeds.rows:state.feeds;
    const records=device?state.device:desktop?desktopLists.library.rows:state.entries;
    updateSourcePicker();
    $('#view-title').textContent=browsing?'Browse':device?'On this device':feeds?'Feeds':snapshotView?(state.view==='home'?'YouTube Home':'YouTube Subscriptions'):'Library';
    $('#view-hint').textContent=browsing?
      (clientProxy?'Browse the real providers on your device. Muninn captures through your configured private proxy.':'Explore YouTube and TikTok through Muninn’s private server browser, not an embedded video player.'):
      device?'Your complete offline video copies, with playback positions saved locally.':feeds?
      (desktop?'Explore captures from your Muninn desktop.':'Explore captured sources from YouTube and TikTok.'):
      desktop?'Read-only metadata from Desktop. Watch uses this server.':'Downloads, saved videos and provider captures from your Muninn server.';
    $('#view-meta').textContent=device?state.device.length+' device copies':feeds?(feedList?.length??0)+' captured sources':snapshotView?'Captured snapshot':
      desktop?(records?.length??0)+' Desktop videos':state.entries.length+' server videos';
    $('#persist').hidden=!device;$('#feed-list').hidden=!feeds;$('#feed-filters').hidden=!feeds;
    $('#queue-panel').hidden=!state.signedIn||state.view!=='server';
    $('#server-count').textContent=state.entries.length;
    if(browserEnabled) {
      $('#browser-host').hidden=!browsing;
      document.querySelector('.pwa-library-actions').hidden=browsing;
      document.dispatchEvent(new CustomEvent('muninn:view-change',{detail:{visible:browsing}}));
    }
    const content=$('#content');content.hidden=browsing;
    if(!snapshotView)content.replaceChildren();
    if(browsing)return;
    if(feeds){renderFeeds(feedList,desktop);return;}
    if(snapshotView){if(reloadSnapshot)renderSnapshot(watchController);return;}
    if(desktop){
      for(const item of records||[]){const video=desktopCard(item);if(video)content.append(video);}
      if(!content.children.length)content.append(el('p',desktopListMessage('library','No videos in the Desktop library.'),'pwa-empty'));
      return;
    }
    for(const item of records)content.append(card(item,device));
    if(!records.length)content.append(el('p',device?'No device copies yet. Save a complete video from the server library.':state.signedIn?'No server downloads yet. Add a YouTube or TikTok video above.':'Search works now; Home and Subscriptions need a connected Muninn desktop session.','pwa-empty'));
  }
  function serverNextOffset(headers) {
    const value=headers.get('X-Next-Offset');
    return value!==null&&/^[0-9]+$/.test(value)&&Number(value)<=1000000?Number(value):null;
  }
  function normalizeCapture(data) {
    if(data?.snapshot&&Array.isArray(data.snapshot.items))return {...data.snapshot,stale:typeof data.snapshot.stale==='boolean'?data.snapshot.stale:data.stale};
    if(Array.isArray(data?.items))return data;
    return null;
  }

  async function renderSnapshot(watchController) {
    if(watchController&&!isCurrentWatch(watchController))return;
    let sequence=watchController?snapshotPageSequence:++snapshotPageSequence;
    const content=$('#content'),kind=state.view,source=$('#source-select')?.value||'',sourceChoice=state.sourceChoice,epoch=state.epoch;
    const desktop=sourceChoice==='desktop';
    const title=kind==='home'?'Home':'Subscriptions';
    const isCurrent=()=>sequence===snapshotPageSequence&&epoch===state.epoch&&state.view===kind&&($('#source-select')?.value||'')===source&&state.sourceChoice===sourceChoice;
    const isLoadCurrent=()=>isCurrent()&&(!watchController||isCurrentWatch(watchController));
    const showMessage=message=>{
      if(watchController)sequence=++snapshotPageSequence;
      state.snapshot=null;content.replaceChildren(el('p',message,'pwa-empty'));
    };
    const refreshHint='Open Muninn on your Mac to refresh '+title+'.';
    const noCapture='No '+title+' capture is available. '+refreshHint;
    const desktopRetry='Desktop capture is temporarily unavailable. Please retry.';
    const readOptions={credentials:'same-origin',cache:'no-store'};
    // A background Watch refresh should not clear the visible capture while it waits.
    if(!watchController)showMessage('Checking captured '+title+'…');

    try {
      const query=new URLSearchParams({kind});if(source)query.set('source',source);
      const response=desktop?await readDesktop(M.desktopLatestFeedURL({kind}),isLoadCurrent):
        await fetch('/api/feeds/latest?'+query.toString(),readOptions);
      if(!response||!isLoadCurrent())return;
      if(response.status===404){showMessage(noCapture);return;}
      if(!response.ok)throw new Error('Snapshot request failed ('+response.status+').');
      const data=await response.json();
      if(!isLoadCurrent())return;
      const snapshot=normalizeCapture(data);
      if(!snapshot){showMessage(noCapture);return;}
      const items=snapshot.items||[];
      if(desktop&&!Array.isArray(items))throw new Error('Invalid capture.');
      if(watchController)sequence=++snapshotPageSequence;
      state.snapshot=snapshot;
      content.replaceChildren();
      const captureSource=desktop?'Desktop':snapshot.source_title||snapshot.source||snapshot.source_id||'Muninn';
      const capturedAt=(desktop?M.desktopCaptureTimestamp(snapshot.captured_at):snapshot.captured_at||null)??'time not recorded';
      const meta=el('section',undefined,'feed-context');meta.append(el('h3',title+' capture'));
      meta.append(el('p','Source: '+captureSource));
      meta.append(el('p','Captured: '+capturedAt));
      meta.append(el('p',snapshot.stale?'Stale capture':'Latest capture'));
      content.append(meta);
      const captureContext=captureSource+' · captured '+capturedAt;
      function appendItems(items) {
        for(const item of items){
          const video=desktop?desktopCard(item,true):card(item);
          if(!video)continue;
          video.append(el('p',captureContext,'pwa-card-status'));content.append(video);
        }
      }
      appendItems(items);
      if(!items.length)content.append(el('p','No items in this capture. '+refreshHint,'pwa-empty'));
      const snapshotId=snapshot.id;
      const isPageCurrent=()=>isCurrent()&&state.snapshot===snapshot;
      if(desktop){
        function addDesktopMore(offset,previousOffset) {
          if(offset===null||offset<=previousOffset||!Number.isSafeInteger(snapshotId))return;
          const url=M.desktopFeedURL(snapshotId,{offset});
          if(!url)return;
          const next=button('More captured videos',async()=>{
            if(next.disabled||!isPageCurrent())return;
            next.disabled=true;
            try {
              const response=await readDesktop(url,isPageCurrent);
              if(!response||!isPageCurrent())return;
              if(!response.ok)throw new Error('Page request failed.');
              const page=await response.json();
              if(!isPageCurrent())return;
              if(page?.id!==snapshotId||!Array.isArray(page.items))throw new Error('Invalid capture page.');
              next.remove();
              appendItems(page.items);
              addDesktopMore(M.desktopNextOffset(response.headers),offset);
            } catch {
              if(isPageCurrent()){next.disabled=false;notice(desktopRetry,true);}
            }
          });
          content.append(next);
        }
        addDesktopMore(M.desktopNextOffset(response.headers),0);
      } else if(data.next_offset!=null){
        const next=button('More captured videos',async()=>{
          const page=new URLSearchParams({kind,snapshot_id:String(snapshotId),offset:String(data.next_offset)});if(source)page.set('source',source);
          try {
            const result=await api('/api/feeds/latest?'+page.toString());
            if(isPageCurrent())appendItems(result.items||[]);
          } catch(error) {
            if(isPageCurrent())notice('Could not read the '+title+' capture: '+error.message,true);
          }
        });
        content.append(next);
      } else if(!desktop){
        const offset=serverNextOffset(response.headers);
        if(offset!==null){
          const next=button('More captured videos',async()=>{
            if(next.disabled||!isPageCurrent())return;
            next.disabled=true;
            const page=new URLSearchParams({kind,snapshot_id:String(snapshotId),offset:String(offset)});if(source)page.set('source',source);
            try {
              const result=await api('/api/feeds/latest?'+page.toString());
              if(!isPageCurrent())return;
              appendItems(result.items||[]);next.remove();
            } catch(error) {
              if(isPageCurrent()){next.disabled=false;notice('Could not read the '+title+' capture: '+error.message,true);}
            }
          });
          content.append(next);
        }
      }
    } catch(error) {
      if(!isLoadCurrent())return;
      showMessage(!navigator.onLine?'Muninn is unreachable. Connect to Muninn on your Mac to check the '+title+' capture.':
        desktop?desktopRetry:'Could not read the '+title+' capture: '+error.message);
    }
  }
  function renderFeeds(feeds,desktop) {
    const filters=$('#feed-filters');filters.replaceChildren();
    for(const [kind,label] of [['','All'],['home','YouTube · Home'],['subscriptions','YouTube · Subscriptions'],['search','YouTube · Search'],['channel','YouTube · Channels'],['related','YouTube · Related'],
      ['tiktok-for-you','TikTok · For You'],['tiktok-following','TikTok · Following'],['tiktok-profile','TikTok · Creators'],['tiktok-search','TikTok · Search'],['tiktok-related','TikTok · Related']]){
      const b=button(label,()=>{++feedSequence;state.kind=kind;state.feed=null;state.desktopFeedError=false;render();});b.setAttribute('aria-pressed',String(state.kind===kind));filters.append(b);
    }
    const list=$('#feed-list');list.replaceChildren();
    const source=sourceSequence;
    for(const feed of feeds||[]){
      if(!feed||(state.kind&&state.kind!==feed.kind))continue;
      const path=desktop?M.desktopFeedURL(feed.id):'/api/feeds/'+feed.id;
      if(!path)continue;
      const time=desktop?M.desktopCaptureTimestamp(feed.captured_at):null;
      const date=desktop?(time===null?'time not recorded':new Date(time*1000).toLocaleString()):new Date(feed.captured_at).toLocaleString();
      const b=button((desktop?desktopFeedTitle(feed):M.feedTitle(feed))+' · '+date,async()=>{
        if(source!==sourceSequence||state.view!=='feeds')return;
        const sequence=++feedSequence,epoch=state.epoch;
        const isCurrent=()=>sequence===feedSequence&&epoch===state.epoch;
        try {
          const detail=desktop?await desktopJSON(path,isCurrent):await api(path);
          if(!isCurrent())return;
          if(desktop){
            if(!Array.isArray(detail?.items)||M.desktopFeedURL(detail.id)!==path)throw new Error(desktopRetryMessage);
            state.feed={id:detail.id,items:detail.items,title:desktopFeedTitle(detail)};
          }else state.feed=detail;
          state.desktopFeedError=false;render();
        } catch(error) {
          if(!isCurrent())return;
          if(desktop){state.desktopFeedError=true;render();}else notice(error.message,true);
        }
      });b.className='feed-row';b.setAttribute('aria-pressed',String(String(state.feed?.id)===String(feed.id)));list.append(b);
    }
    const content=$('#content');
    if(desktop&&state.desktopFeedError)content.append(el('p',desktopRetryMessage,'error'));
    if(state.feed){
      const info=el('section',undefined,'feed-context');info.append(el('h3',desktop?state.feed.title:M.feedTitle(state.feed)));
      if(desktop)info.append(el('p','Source: Desktop'));
      else {
        const url=M.sourceURL(state.feed.source_url);
        if(url){info.append(el('p',url,'source-url'),button('Copy source URL',()=>copy(url)));}
        else info.append(el('p','Original source URL was not recorded.'));
      }
      content.append(info);
      const items=state.feed.items||[];
      if(desktop){
        const videos=items.map(item=>desktopCard(item)).filter(Boolean);
        if(videos.length)content.append(...videos);
        else content.append(el('p','No items in this Desktop capture.','pwa-empty'));
        return;
      }
      for(const item of items){
        const entry=state.entries.find(e=>e.id===item.cached?.id);
        content.append(card(entry||{...item,id:null,status:'Not downloaded'}));
      }
    }else content.append(el('p',list.children.length?'Choose a captured source above.':
      desktop?desktopListMessage('feeds','No matching Desktop feed captures.'):
      'No feed captures on this server yet. You can still add videos by URL.','empty'));
  }
  function desktopListMessage(key,empty) {
    const list=desktopLists[key];
    return list.error?desktopRetryMessage:list.rows?empty:'Checking Desktop…';
  }
  function refreshDesktopLists({onlyMissing=false}={}) {
    if(!navigator.onLine||!isDesktop()||!isCollectionView())return;
    const epoch=state.epoch;
    async function readList(key,url,view) {
      const list=desktopLists[key];
      if(list.loading||(onlyMissing&&list.rows))return;
      list.loading=true;
      const isCurrent=()=>list===desktopLists[key]&&epoch===state.epoch;
      try {
        const rows=await desktopJSON(url,isCurrent);
        if(!isCurrent())return;
        if(!Array.isArray(rows))throw new Error(desktopRetryMessage);
        list.rows=rows;
        list.error=false;
      } catch {
        if(!isCurrent())return;
        list.rows=null;
        list.error=true;
      } finally {
        list.loading=false;
        if(isCurrent()&&state.view===view)render();
      }
    }
    readList('library',M.desktopLibraryURL(),'server');
    readList('feeds',M.desktopFeedsURL({limit:100}),'feeds');
  }
  async function queue(id,title) {
    if(!M.validId(id))throw new Error('Enter a YouTube or TikTok video URL (or a recognized source ID).');
    const quality=document.querySelector('input[name=quality]:checked').value;
    const result=await api('/api/cache',{method:'POST',body:{video_id:id,quality,title:title||undefined,protect:true}});
    notice(result.entry?'Queued on the server. It will keep downloading when you close this page.':'The server did not queue this video. Check its download rules.');
    await refresh();
  }
  async function refresh({readDevice=true,watchController}={}) {
    const epoch=state.epoch,source=sourceSequence,snapshotSequence=snapshotPageSequence;
    const isCurrent=()=>epoch===state.epoch&&(!watchController||isCurrentWatch(watchController));
    if(!watchController)refreshDesktopLists();
    if(state.refreshing?.()||!isCurrent())return;
    state.refreshing=isCurrent;
    try{
      if(readDevice)await loadDevice();
      if(!isCurrent())return;
      if(navigator.onLine){
        let data;
        if(watchController){
          // Watch still refreshes the actual server library without touching Desktop lists.
          const options={signal:watchController.signal,isCurrent};
          await api('/api/session',options);
          if(!isCurrent())return;
          data=await Promise.all([api('/api/library',options),api('/api/feeds?limit=100',options)]);
        }else{
          await api('/api/session');
          if(!isCurrent())return;
          setConnection(true);
          const [entries,feeds]=await Promise.all([api('/api/library'),api('/api/feeds?limit=100')]);
          data=[entries,feeds];
        }
        if(!isCurrent())return;
        [state.entries,state.feeds]=data;setConnection(true);
      }else setConnection(false);
    }catch(error){
      if(isCurrent())notice('Server unavailable: '+error.message+' Saved device copies remain playable.',true);
    }finally{
      try {
        if(navigator.onLine&&isCurrent()&&source===sourceSequence)await probeSource(()=>isCurrent()&&source===sourceSequence);
      } finally {
        if(state.refreshing===isCurrent)state.refreshing=null;
        // A selection, navigation, or fallback that already started a capture wins.
        if(isCurrent())render(watchController,source===sourceSequence&&snapshotSequence===snapshotPageSequence);
      }
    }
  }
  async function saveDevice(entry) {
    if(state.transfer)throw new Error('Finish or cancel the current device transfer first.');
    if(!M.complete(entry))throw new Error('Wait for the server download to finish first.');
    const expected=Number(entry.size_bytes);
    if(!Number.isSafeInteger(expected)||expected<=0||expected>M.MAX_DEVICE_BYTES)throw new Error('The initial PWA supports device copies up to 512 MB. Try a lower-quality server download.');
    const controller=new AbortController(),epoch=state.epoch;state.transfer=controller;
    $('#transfer-panel').hidden=false;$('#transfer-progress').value=0;$('#transfer-status').textContent='Connecting…';
    try{
      const estimate=await navigator.storage?.estimate?.();
      if(estimate?.quota&&estimate.quota-(estimate.usage||0)<expected+10*1024*1024)throw new Error('Not enough browser storage. Remove some device copies first.');
      if(controller.signal.aborted||epoch!==state.epoch)throw new DOMException('Cancelled','AbortError');
      const response=await fetch('/media/'+encodeURIComponent(entry.id),{credentials:'same-origin',cache:'no-store',signal:controller.signal});
      if(response.status!==200)throw new Error(response.status===401?'Session expired. Connect again.':'Server file is not ready for a full transfer.');
      const type=response.headers.get('content-type')||'';
      const length=Number(response.headers.get('content-length'));
      if(length!==expected)throw new Error('The server file changed. Refresh the library and retry.');
      const chunks=[];let received=0;
      if(!response.body)throw new Error('This browser does not support device transfers.');
      const reader=response.body.getReader();
      while(true){const {done,value}=await reader.read();if(done)break;received+=value.byteLength;
        if(received>expected||received>M.MAX_DEVICE_BYTES){controller.abort();throw new Error('Transfer exceeded the expected size.');}
        chunks.push(value);$('#transfer-progress').value=received/expected;
        $('#transfer-status').textContent=M.bytes(received)+' / '+M.bytes(expected);
      }
      M.validateCopy(expected,received,type);
      if(controller.signal.aborted||epoch!==state.epoch)throw new DOMException('Cancelled','AbortError');
      await DB.save(entry,new Blob(chunks,{type}));
      if(epoch!==state.epoch){await DB.remove(entry.id);return;}
      await loadDevice();notice('Complete copy saved on this device. It is ready for offline playback.');render();
    }catch(error){notice(error.name==='AbortError'?'Device transfer cancelled; no partial copy retained.':error.message,true);}
    finally{state.transfer=null;$('#transfer-panel').hidden=true;}
  }
  async function saveAndPlay(record) {
    let saved=state.device.find(d=>d.id===record.id);
    if(!saved){
      await saveDevice(record);
      saved=state.device.find(d=>d.id===record.id);
    }
    if(saved)await play(saved);
    else throw new Error('No complete device copy. Playback remains local-only.');
  }
  document.addEventListener('muninn:play-local',event=>{
    if(!clientProxy)return;
    const record=state.entries.find(e=>e.id===event.detail?.entryId&&M.complete(e));
    if(record)saveAndPlay(record).catch(e=>notice(e.message,true));
  });
  // An explicit provider handoff may prefill a video, but a URL alone never
  // authorizes a download. The user confirms through the existing queue form.
  if(clientProxy&&navigator.onLine){
    const handoff=new URLSearchParams(window.location.search).get('open');
    if(handoff&&M.videoId(handoff)){
      state.view='server';workspaceChosen=true;$('#url').value=handoff;
      notice('Video selected. Download it into Muninn to play from your device cache.');
    }
  }
  if(!tokenLogin) {
    // An Authelia session is the only login. No redundant password form is
    // present, even when the API responds with 401 or 403.
    const panel=$('#login-panel');
    panel.replaceChildren(el('h2','Reconnect through Authelia'),
      el('p','Open the protected Muninn page to renew your owner session.'),
      button('Reconnect',()=>window.location.assign('/app/')));
  }
  if(tokenLogin) $('#login-form').addEventListener('submit',async event=>{
    event.preventDefault();const field=$('#token'),token=field.value;field.value='';
    try{await api('/api/session',{method:'POST',body:{token}});notice('Connected.');await refresh();}catch(e){notice(e.message,true);}
  });
  $('#queue-form').addEventListener('submit',event=>{event.preventDefault();queue(M.videoId($('#url').value)).catch(e=>notice(e.message,true));});
  $('#search-form').addEventListener('submit',event=>{event.preventDefault();search($('#search-query').value);});
  for(const b of document.querySelectorAll('[data-view]'))b.addEventListener('click',()=>{
    workspaceChosen=true;
    if(b.dataset.view!=='browse' && requestedBrowse!=='websites')websitesLinkPending=false;
    if(state.view!==b.dataset.view){++feedSequence;cancelWatchStartup();}
    state.view=b.dataset.view;snapshotPageSequence++;render();
    refreshDesktopLists({onlyMissing:true});
  });
  // Mobile keeps the native rail visible; desktop can collapse the sidebar.
  $('#side-toggle').addEventListener('click',()=>{
    const shell=$('#app'),collapsed=shell.dataset.sidebar==='collapsed';
    shell.dataset.sidebar=collapsed?'expanded':'collapsed';
    $('#side-toggle').setAttribute('aria-expanded',String(collapsed));
    const label=$('#side-toggle .side-label');if(label)label.textContent=collapsed?'Collapse sidebar':'Expand sidebar';
  });
  $('#refresh').addEventListener('click',()=>{refresh();recoverBrowse();});
  document.addEventListener('muninn:video-queued',()=>{
    if(!browserEnabled)return;
    notice('Video queued in the Muninn library.');refresh();
  });
  $('#close-player').addEventListener('click',stopPlayer);
  $('#cancel-transfer').addEventListener('click',()=>state.transfer?.abort());
  $('#close-copy').addEventListener('click',()=>{$('#copy-fallback').hidden=true;});
  $('#persist').addEventListener('click',async()=>notice(await navigator.storage?.persist?.()?'Persistent device storage granted.':'The browser did not grant persistent storage. Keep server originals.'));
  $('#logout').addEventListener('click',async()=>{
    if(!confirm('Sign out and remove all saved videos from this device? Server originals are kept.'))return;
    state.epoch++;state.transfer?.abort();stopPlayer();
    try{await DB.clear();await api('/api/session',{method:'DELETE'});state.entries=[];state.feeds=[];state.feed=null;state.device=[];$('#device-count').textContent='0';setConnection(false);setSourceAvailability(false);$('#search-results').replaceChildren();render();notice('Signed out; device copies removed.');}
    catch(error){notice('Could not finish signing out: '+error.message+'. Retry when the server is reachable.',true);}
  });
  $('#player').addEventListener('error',()=>notice('This browser cannot play this codec or the video is unavailable. Try another quality or download a device copy.',true));
  $('#player').addEventListener('timeupdate',()=>{
    const id=state.playingDeviceId;
    if(id===null||Date.now()-progressWrite<=5000)return;
    progressWrite=Date.now();
    const seconds=$('#player').currentTime,saved=state.device.find(d=>d.id===id);
    if(saved)saved.position_seconds=seconds;
    DB.position(id,seconds).catch(()=>{});
  });
  addEventListener('offline',()=>{
    probeSource();setConnection(false);notice('Offline. Device copies remain available.');
  });
  addEventListener('online',()=>{refresh();recoverBrowse();openRequestedWebsites();});
  addEventListener('beforeinstallprompt',event=>{event.preventDefault();installPrompt=event;$('#install').hidden=false;});
  $('#install').addEventListener('click',async()=>{await installPrompt?.prompt();installPrompt=null;$('#install').hidden=true;});
  if('serviceWorker' in navigator&&window.isSecureContext)navigator.serviceWorker.register('./sw.js',{scope:'./'}).catch(e=>notice('Offline app shell unavailable: '+e.message,true));
  if(!window.isSecureContext)notice('Use HTTPS to install this PWA and enable reliable offline storage.',true);
  // On a freshly gateway-stamped shell, the deferred discovery and browser
  // scripts run after app.js. A failed initial request must not leave the
  // marker permanently suppressing recovery. Wait for the parser's scripts,
  // then reuse only assets that actually mounted; never duplicate handlers.
  if(initialBrowsePending&&!clientProxy) {
    const inspectInitialBrowse=()=>{
      initialBrowsePending=false;
      if(document.querySelector('link[href="/app/browser.css"]')?.sheet)recoveryAssets.add('/app/browser.css');
      if($('.muninn-discover'))recoveryAssets.add('/app/discovery.js');
      if($('.remote-browser'))recoveryAssets.add('/app/browser.js');
      browseAssetsReady=recoveryAssets.has('/app/browser.css') &&
        (!$('#pwa-discover-menu') || recoveryAssets.has('/app/discovery.js')) &&
        recoveryAssets.has('/app/browser.js');
      openRequestedWebsites();
      recoverBrowse();
    };
    // The ordinary deferred app.js executes while readyState is interactive;
    // DOMContentLoaded still waits for the gateway's later deferred scripts.
    if(document.readyState==='complete')inspectInitialBrowse();
    else document.addEventListener('DOMContentLoaded',inspectInitialBrowse,{once:true});
  }
  refresh();
  recoverBrowse();
  setInterval(()=>{if(!document.hidden&&navigator.onLine&&state.signedIn)refresh();},15000);
})();
