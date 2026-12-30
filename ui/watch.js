/* Muninn's own watch view: player with its own control bar, caching status,
 * title/channel/description, cache panel, comments and related videos.
 * One on-screen media element; leaving the view detaches it. */
(function () {
  'use strict';
  const M = window.Muninn;
  const L = M.L;
  const { h, $, setText, setHidden, setCls, setAttr, icon } = M;
  const root = $('#view-watch');

  /* ------------------------------------------------------------------ skeleton (built once) */

  function playerVideo() {
    const media = h('video', { class: 'pv-video', preload: 'auto' });
    media.setAttribute('playsinline', '');
    media.setAttribute('aria-label', 'Video');
    media.disablePictureInPicture = false;
    return media;
  }
  let video = playerVideo();
  const mediaHandlers = [];
  function onVideo(event, handler) {
    mediaHandlers.push([event, handler]);
    bindMediaEvent(video, event, handler);
  }
  function bindMediaEvent(media, event, handler) {
    media.addEventListener(event, ev => { if (media === video) handler(ev); });
  }

  const ov = {
    spinner: h('span', { class: 'spinner big' }),
    text: h('p', { class: 'pv-ov-text' }),
    detail: h('p', { class: 'pv-ov-detail' }),
    bigPlay: h('button', { type: 'button', class: 'pv-bigplay', 'aria-label': 'Play' }),
    retry: h('button', { type: 'button', class: 'primary', text: 'Retry' }),
  };
  ov.bigPlay.append(icon('play'));
  ov.actions = h('div', { class: 'pv-ov-actions' }, ov.retry);
  ov.el = h('div', { class: 'pv-overlay', hidden: true }, ov.spinner, ov.text, ov.detail, ov.bigPlay, ov.actions);

  function playerControls(withCleanup=false) {
    const ctl = {
      play: h('button', { type: 'button', class: 'pc-btn', title: 'Play (space)', 'aria-label': 'Play' }),
      time: h('span', { class: 'pc-time', text: '0:00 / --:--' }),
      avail: h('span', { class: 'pc-avail' }),
      played: h('span', { class: 'pc-played' }),
      seek: h('input', { type: 'range', class: 'pc-seek-input', min: '0', max: '1', step: 'any', value: '0', 'aria-label': 'Seek', disabled: true }),
      mute: h('button', { type: 'button', class: 'pc-btn', title: 'Mute (m)', 'aria-label': 'Mute' }),
      vol: h('input', { type: 'range', class: 'pc-vol', min: '0', max: '1', step: '0.05', value: '1', 'aria-label': 'Volume' }),
      speed: h('select', { class: 'pc-speed', 'aria-label': 'Playback speed', title: 'Playback speed' },
        [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2, 2.5, 3, 4].map((s) => h('option', { value: String(s), text: s + 'x' }))),
      fs: h('button', { type: 'button', class: 'pc-btn', title: 'Fullscreen (f)', 'aria-label': 'Fullscreen' }),
    };
    ctl.play.append(icon('play'));
    ctl.mute.append(icon('volume'));
    ctl.fs.append(icon('fullscreen'));
    ctl.seekWrap = h('div', { class: 'pc-seek' }, h('span', { class: 'pc-track' }, ctl.avail, ctl.played), ctl.seek);
    if(withCleanup){
      ctl.cleanupPoint = h('span', { id: 'player-cleanup-point', class: 'pc-cleanup-point', role: 'img', hidden: true });
      ctl.seekWrap.insertBefore(ctl.cleanupPoint,ctl.seek);
    }
    ctl.bar = h('div', { class: 'pc-bar' });
    return ctl;
  }
  const ctl = playerControls(true);

  const keepPrompt = {
    text: h('p', { class: 'pv-keep-text', role: 'status', 'aria-live': 'polite' }),
    keep: h('button', { type: 'button', class: 'primary', text: 'Keep', onclick: () => keepCurrentCopy() }),
    dismiss: h('button', { type: 'button', class: 'pc-btn', 'aria-label': 'Dismiss keep reminder', title: 'Dismiss keep reminder', onclick: () => {
      if (cur) cur.keepPromptDismissed = true;
      updateKeepPoint();
    } }, icon('close')),
  };
  keepPrompt.el = h('div', { class: 'pv-keep-prompt', hidden: true, 'aria-label': 'Keep this video' },
    keepPrompt.text, keepPrompt.keep, keepPrompt.dismiss);
  const player = h('div', { class: 'player', tabindex: '-1' }, h('div', { class: 'pv-stage' }, video, ov.el, keepPrompt.el), ctl.bar);
  const sourceChoice = h('select', { 'aria-label': 'Playback source' });
  const actionIcon=(name,iconName,action)=>h('button',{type:'button',class:'pc-btn',title:name,'aria-label':name,onclick:action},icon(iconName));
  const fit=actionIcon('Fill player','fit',()=>{fit.value=fit.value==='contain'?'cover':'contain';video.style.objectFit=fit.value;setAttr(fit,'aria-pressed',String(fit.value==='cover'));setAttr(fit,'title',fit.value==='cover'?'Fit whole video':'Fill player');});fit.value='contain';fit.setAttribute('aria-pressed','false');
  const loop=actionIcon('Loop video','loop');loop.setAttribute('aria-pressed','false');
  const pip=actionIcon('Picture in picture','pip');
  const theatre=actionIcon('Theatre mode','theatre');theatre.setAttribute('aria-pressed','false');
  function assembleControls(c,skip,options){
    c.bar.replaceChildren(c.seekWrap,h('div',{class:'pc-control-row'},
      h('div',{class:'pc-controls-main'},c.play,actionIcon('Back 10 seconds','skipBack',()=>skip(-10)),actionIcon('Forward 10 seconds','skipForward',()=>skip(10)),c.mute,c.vol,c.time),
      h('div',{class:'pc-controls-options'},...options,c.fs)));
  }
  assembleControls(ctl,seekBy,[sourceChoice,ctl.speed,fit,loop,pip,theatre]);
  const notes = {
    notice: h('span', { class: 'pn-notice', role: 'status', 'aria-live': 'polite' }),
    engine: h('span', { class: 'pn-engine', title: 'Playback engine' }),
    stream: h('span', { class: 'pn-stream' }),
  };
  const nowTitle=h('span',{class:'now-playing-title'});
  const nowChannel=h('span',{class:'mini-channel'});
  const nowTime=h('span',{class:'mini-time'});
  const nowPreview=h('button',{type:'button',class:'mini-preview','aria-label':'Return to full player',onclick:()=>returnToPlayer()},icon('fullscreen'));
  const miniButton=(name,iconName,action,essential)=>h('button',{type:'button',class:'mini-control '+(essential?'mini-essential':'mini-secondary'),'aria-label':name,title:name,onclick:action},icon(iconName));
  const nowToggle=miniButton('Pause background video','pause',()=>togglePlay(),true);
  const nowPip=miniButton('Picture in picture','fullscreen',()=>togglePip());
  const nowReturn=miniButton('Open full player','fullscreen',()=>returnToPlayer(),true);
  const nowDetail=h('button',{type:'button',class:'mini-detail-toggle',text:'Less','aria-label':'Collapse mini player','aria-expanded':'true',onclick:()=>toggleMiniDetail()});
  const nowStop=miniButton('Stop playback','close',()=>leave());
  const nowSeek=h('input',{type:'range',class:'mini-seek',min:'0',max:'1',step:'any',value:'0','aria-label':'Seek background video',onchange:()=>commitSeek(Number(nowSeek.value), Number(nowSeek.value) === originalDuration(cur))});
  const nowPlaying=h('section',{class:'now-playing',hidden:true,'aria-label':'Background player'},
    h('div',{class:'mini-head'},nowPreview,h('div',{class:'mini-copy'},nowTitle,nowChannel),nowDetail),
    nowSeek,h('div',{class:'mini-bottom'},nowTime,h('div',{class:'mini-controls'},nowToggle,nowPip,nowReturn,nowStop)));
  nowPlaying.dataset.detail = 'expanded';
  function toggleMiniDetail() {
    const expanded = nowPlaying.dataset.detail === 'compact';
    nowPlaying.dataset.detail = expanded ? 'expanded' : 'compact';
    setText(nowDetail, expanded ? 'Less' : 'More');
    setAttr(nowDetail, 'aria-expanded', String(expanded));
    setAttr(nowDetail, 'aria-label', expanded ? 'Collapse mini player' : 'Expand mini player');
    setAttr(nowDetail, 'title', expanded ? 'Collapse mini player controls' : 'Expand mini player controls');
  }
  const sidebar=document.querySelector('#sidebar');sidebar.insertBefore(nowPlaying,sidebar.querySelector('.sidebar-note'));
  function returnToPlayer(){if(cur)M.activateTab(cur.tabId);}
  function placeMiniVideo(){
    // A source still loading is not a mini-player. Never promote it to a
    // fixed-position video overlay when leaving its tab before the first frame.
    if(L.miniVideoVisible(cur, video.readyState, inPip())){
      const rect=nowPreview.getBoundingClientRect();
      Object.assign(video.style,{position:'fixed',left:rect.left+'px',top:rect.top+'px',width:rect.width+'px',height:rect.height+'px',zIndex:'20',visibility:'visible',pointerEvents:'none',objectFit:'cover',borderRadius:'3px'});
    } else {
      for(const property of ['position','left','top','width','height','z-index','visibility','pointer-events','border-radius'])video.style.removeProperty(property);
      video.style.objectFit=fit.value;
    }
  }
  window.addEventListener('resize',placeMiniVideo);
  if(window.ResizeObserver)new ResizeObserver(placeMiniVideo).observe(nowPreview);

  const W = {
    title: h('h1', { class: 'w-title' }),
    queue: h('section', { class: 'playlist-queue', hidden: true, 'aria-label': 'Playlist queue' }),
    channel: h('button', { type: 'button', class: 'link w-channel' }),
    views: h('span', { class: 'w-views muted' }),
    metaNote: h('p', { class: 'w-note', hidden: true }),
    desc: h('div', { class: 'w-desc' }),
    descToggle: h('button', { type: 'button', class: 'link w-desc-toggle', text: 'more', hidden: true }),
    cacheRows: h('ul', { class: 'cache-rows' }),
    cacheMsg: h('span', { class: 'slot cache-msg', role: 'status', 'aria-live': 'polite' }),
    commentsHead: h('h2', { class: 'h3' }),
    comments: h('div', { class: 'comments' }),
    commentsMore: h('button', { type: 'button', class: 'comments-more', text: 'Load more comments' }),
    commentsRefresh: h('button', { type: 'button', text: 'Refresh comments' }),
    commentsRetry: h('button', { type: 'button', text: 'Retry', 'aria-label': 'Retry comments', hidden: true }),
    commentsMsg: h('span', { class: 'slot comments-msg', role: 'status', 'aria-live': 'polite' }),
    related: h('div', { class: 'related' }),
  };
  const cacheButtons = [];
  function cacheBtn(label, onclick, cls) {
    const b = h('button', { type: 'button', class: cls || 'cache-btn', text: label, onclick });
    cacheButtons.push(b);
    return b;
  }
  W.save = cacheBtn('Keep video', () => saveToLibrary(), 'cache-btn save primary');
  const cacheBar = h('div', { class: 'cache-actions' },
    cacheBtn('Cache 360p', () => cacheQuality('360')),
    cacheBtn('Cache 480p', () => cacheQuality('480')),
    cacheBtn('Cache 720p', () => cacheQuality('720')),
    cacheBtn('Cache audio', () => cacheQuality('audio')),
    W.save);

  const playerLinks=h('div',{class:'player-links'});
  root.replaceChildren(
    h('div', { class: 'watch-grid' },
      h('div', { class: 'watch-main' },
        W.queue,
        player,
        h('div', { class: 'player-notes' }, notes.notice, notes.engine, notes.stream),
        W.title,
        playerLinks,
        h('div', { class: 'w-line' }, W.channel, W.views),
        W.metaNote,
        h('div', { class: 'w-descbox' }, W.desc, W.descToggle),
        h('section', { class: 'panel cache-panel', 'aria-label': 'Offline copy' },
          h('div', { class: 'panel-head' }, h('h2', { class: 'h3', text: 'Offline copy' }), W.cacheMsg),
          W.cacheRows, cacheBar, h('p', { class: 'muted', text: 'Temporary copies stay until mostly played, then follow your cleanup policy. Keep protects a copy.' })),
        h('section', { class: 'comments-sec', 'aria-label': 'Comments' },
          W.commentsHead, W.comments,
          h('div', { class: 'comments-foot' }, W.commentsMore, W.commentsRefresh, W.commentsMsg, W.commentsRetry))),
      h('aside', { class: 'watch-side', 'aria-label': 'Related videos' }, h('h2', { class: 'h3', text: 'Related' }), W.related)));

  /* ------------------------------------------------------------------ state */

  let cur = null;            // the video currently shown
  let gen = 0;
  let uiTimer = null, reportTimer = null;
  const pendingStops = L.stopBarrier((entryId,generation)=>M.api('POST','/api/entries/'+encodeURIComponent(entryId)+'/playback/stop'+(generation!=null?'?generation='+encodeURIComponent(generation):''),{}));
  // `generation` names the viewing session being stopped: the backend ignores a stop for a
  // session that a newer prepare has since replaced or reused, so it cannot end the new one.
  function stopLocalPlayback(entryId,generation) {
    if (generation == null) return;
    const stop=pendingStops.queue(entryId,generation);
    stop.catch(e=>M.flashError(e));
    return stop;
  }
  async function awaitLocalStop(entryId) {
    await pendingStops.wait(entryId);
  }
  const prefs = { volume: 1, muted: false, speed: 1 };
  try {
    const v = parseFloat(localStorage.getItem('muninn.volume')); if (isFinite(v)) prefs.volume = Math.max(0, Math.min(1, v));
    prefs.muted = localStorage.getItem('muninn.muted') === '1';
    const s = parseFloat(localStorage.getItem('muninn.speed')); if (isFinite(s) && s > 0) prefs.speed = s;
  } catch (e) { /* ignore */ }
  video.volume = prefs.volume; video.muted = prefs.muted;
  ctl.vol.value = String(prefs.volume);
  ctl.speed.value = String(prefs.speed);
  function savePref(k, v) { try { localStorage.setItem('muninn.' + k, String(v)); } catch (e) { /* ignore */ } }

  // Archived posts are plain media files. Share the watch controls and shortcuts,
  // without attaching the YouTube stream, cache policy or playback reporter.
  M.postVideo = (media, signal) => {
    const c=playerControls();
    media.className='pv-video';
    media.setAttribute('aria-label','Video');
    media.volume=prefs.volume;
    media.muted=prefs.muted;
    media.defaultPlaybackRate=media.playbackRate=prefs.speed;
    c.speed.value=String(prefs.speed);
    const stage=h('div',{class:'pv-stage'},media);
    const wrap=h('div',{class:'player',tabindex:'-1'},stage,c.bar);
    const skip=delta=>{
      if(Number.isFinite(media.duration))media.currentTime=Math.max(0,Math.min(media.duration,media.currentTime+delta));
    };
    const play=()=>media.paused?media.play().catch(M.flashError):media.pause();
    const repeat=actionIcon('Loop video','loop',()=>{
      media.loop=!media.loop;
      setAttr(repeat,'aria-pressed',String(media.loop));
    });
    const picture=actionIcon('Picture in picture','pip',async()=>{
      try{
        if(document.pictureInPictureElement)await document.exitPictureInPicture();
        else await media.requestPictureInPicture();
      }catch(e){M.flashError(e);}
    });
    picture.hidden=!document.pictureInPictureEnabled || !media.requestPictureInPicture;
    c.fs.onclick=async()=>{
      try{
        if(document.fullscreenElement)await document.exitFullscreen();
        else if(wrap.requestFullscreen && document.fullscreenEnabled)await wrap.requestFullscreen();
        else media.webkitEnterFullscreen();
      }catch(e){M.flashError(e);}
    };
    c.fs.hidden=!document.fullscreenEnabled && !media.webkitEnterFullscreen;
    assembleControls(c,skip,[c.speed,repeat,picture]);
    media.onclick=c.play.onclick=play;
    c.mute.onclick=()=>{media.muted=!media.muted;};
    c.vol.oninput=()=>{media.volume=Number(c.vol.value);media.muted=false;};
    c.speed.onchange=()=>{media.playbackRate=Number(c.speed.value);};
    c.seek.oninput=()=>{media.currentTime=Number(c.seek.value);};
    function progress(){
      const duration=Number.isFinite(media.duration)?media.duration:0;
      c.seek.disabled=!duration;
      c.seek.max=duration||1;
      c.seek.value=media.currentTime;
      c.played.style.width=(duration?100*media.currentTime/duration:0)+'%';
      c.avail.style.width=(duration&&media.buffered.length?100*media.buffered.end(media.buffered.length-1)/duration:0)+'%';
      setText(c.time,L.fmtClock(media.currentTime)+' / '+(duration?L.fmtClock(duration):'--:--'));
    }
    function update(){
      const muted=media.muted || !media.volume;
      c.vol.value=media.muted?0:media.volume;
      c.play.replaceChildren(icon(media.paused?'play':'pause'));
      c.mute.replaceChildren(icon(muted?'mute':'volume'));
      for(const [btn,label] of [[c.play,media.paused?'Play':'Pause'],[c.mute,muted?'Unmute':'Mute']]){
        btn.title=label;setAttr(btn,'aria-label',label);
      }
    }
    for(const event of ['timeupdate','durationchange','progress'])media.addEventListener(event,progress,{signal});
    for(const event of ['play','pause','volumechange'])media.addEventListener(event,update,{signal});
    window.addEventListener('keydown',ev=>{
      if(ev.defaultPrevented || ev.isComposing || !wrap.isConnected || document.querySelector('dialog[open]'))return;
      const t=ev.target||{};
      if(t.closest?.('.social-comments'))return;
      const act=L.playerKeyAction(ev,{tag:t.tagName,type:t.type,editable:t.isContentEditable});
      if(act==='toggle')play();
      else if(act==='mute')c.mute.click();
      else if(act==='fullscreen' && !c.fs.hidden)c.fs.click();
      else if(act==='pip' && !picture.hidden)picture.click();
      else if(act?.seek)skip(act.seek);
      else if(act?.percent!=null)skip(media.duration*act.percent/100-media.currentTime);
      else if(act==='start')skip(-media.currentTime);
      else if(act==='end')skip(media.duration);
      else if(act?.volume){media.volume=Math.max(0,Math.min(1,media.volume+act.volume/100));media.muted=false;}
      else if(act?.speed){c.speed.selectedIndex=Math.max(0,Math.min(c.speed.options.length-1,c.speed.selectedIndex+act.speed));c.speed.onchange();}
      else return;
      ev.preventDefault();
    },{signal});
    progress();update();
    return wrap;
  };

  /* ------------------------------------------------------------------ small helpers */

  let noticeTimer = null;
  function notice(text, ms) {
    clearTimeout(noticeTimer);
    setText(notes.notice, text);
    if (text) noticeTimer = setTimeout(() => setText(notes.notice, ''), ms || 4500);
  }
  let cacheMsgTimer = null;
  function cacheMsg(text, kind) {
    clearTimeout(cacheMsgTimer);
    setText(W.cacheMsg, text);
    setAttr(W.cacheMsg, 'data-kind', kind || null);
    if (text) cacheMsgTimer = setTimeout(() => setText(W.cacheMsg, ''), 5000);
  }

  // Local compatibility playback is a window of the original video: playlist time 0 is
  // original time c.win.offset. Everything the user sees or saves (position, duration,
  // seek bar, progress, resume, cleanup point) is original time; only video.currentTime
  // is window time. c.win is null for every other kind of source.
  function mediaPos() { return L.toOriginal(cur && cur.win, video.currentTime); }
  // Playback status can switch from streaming to cached (and omit the duration)
  // without changing the attachment. Keep the last declared original duration.
  function rememberDuration(c, playback) {
    const declared = playback?.duration_seconds;
    if (Number.isFinite(declared) && declared > 0) c.declaredDuration = declared;
  }
  function originalDuration(c) {
    return L.effectiveDuration({ duration_seconds: c?.declaredDuration }, c?.detail?.meta,
      finalFileDuration(c) ?? c?.verifiedDuration);
  }
  function displayDuration() {
    // A provisional extent is useful on the clock, but is never a denominator
    // for ingest, cleanup, resume, or percentage-based seeking.
    return originalDuration(cur) || (hasAttachmentMetadata(cur) && Number.isFinite(video.duration)
      ? L.toOriginal(cur.win, video.duration) : 0);
  }
  function hasAttachmentMetadata(c) {
    return ownsAttachment(c, c?.attachment) && video.readyState >= 1 && !!video.currentSrc
      && c.attachment.nativeSrc === video.currentSrc && (!c.attachment.engine
        || (c.attachment.engine.media === video && c.attachment.mediaSource?.readyState !== 'closed' && !!c.attachment.mediaSource));
  }
  function finalFileDuration(c) {
    return c?.attachedFinalFile && hasAttachmentMetadata(c) && !video.error && Number.isFinite(video.duration) && video.duration > 0
      ? video.duration : null;
  }
  function endTarget(c) {
    return finalFileDuration(c) ?? (c?.win?.complete && c.win.until > 0 ? c.win.until : originalDuration(c));
  }
  function playableEnd() {
    const c = cur;
    // Reading seekable before metadata can change WebKitGTK playback semantics.
    if (!hasAttachmentMetadata(c)) return 0;
    const ranges = video.seekable;
    if (!ranges.length) return 0;
    const edge = L.toOriginal(c.win, ranges.end(ranges.length - 1));
    return c.win ? Math.min(edge, L.windowLimit(c.win)) : edge;
  }

  /* ------------------------------------------------------------------ overlay */

  function updateOverlay() {
    syncTabPlaybackState();
    const c = cur;
    let mode = null, text = '', detail = '', failure = null;
    if (!c) mode = null;
    else if (c.error || c.recoveryError || c.mediaError) { mode = 'error'; failure = c.recoveryError || c.error || c.mediaError; text = failure.title; detail = failure.detail; }
    else if (!c.sourceSet) { mode = 'message'; text = L.overlayMessage(c.status, c.retrying); }
    else if (c.loadingEngine) { mode = 'message'; text = 'Loading the video engine...'; }
    else if (c.needsClick && video.paused) mode = 'play';
    else if (L.showSpinner(c, video.paused)) mode = 'spin';
    setHidden(ov.el, !mode);
    setAttr(ov.el, 'data-mode', mode);
    setHidden(ov.spinner, !(mode === 'message' || mode === 'spin'));
    setHidden(ov.text, !(mode === 'message' || mode === 'error'));
    setText(ov.text, text);
    setHidden(ov.detail, mode !== 'error');
    setText(ov.detail, detail);
    setHidden(ov.retry, !!failure && !failure.retryable &&
      !['auth_restricted','geo_age'].includes(failure.reason));
    setHidden(ov.bigPlay, mode !== 'play');
    setHidden(ov.actions, mode !== 'error');
  }

  /* ------------------------------------------------------------------ control bar */

  // The loading feedback outlives attaching the source: it ends once the resume seek is
  // done and a frame is available, not when the player merely accepted the URL.
  function settleFrame(c) {
    if (!c || !c.awaitingFrame || !c.sourceSet || !c.resumeDone) return;
    if (L.frameSettled(c, video)) { c.awaitingFrame = false; c.buffering = false; updateOverlay(); }
  }

  let dragging = false;
  const playingTab = () => cur?.sourceSet && !video.paused && !video.ended && video.readyState >= 2 ? cur.tabId : null;
  const errorTab = () => cur && (cur.error || cur.mediaError || cur.recoveryError) ? cur.tabId : null;
  let lastPlayingTab = null, lastErrorTab = null;
  function syncTabPlaybackState() {
    const playing = playingTab(), error = errorTab();
    if (lastPlayingTab !== playing || lastErrorTab !== error) {
      lastPlayingTab = playing; lastErrorTab = error;
      M.refreshTabAppearance?.();
    }
  }
  function updateControls() {
    syncTabPlaybackState();
    updateNowPlaying();
    const c = cur;
    if(c?.manualSeek) advanceSeek(c);
    if (c && (!c.resumeDone || c.resumeFromFallback)) maybeResume();
    if (c?.endSignal) advanceEnd(c);
    if(ownsAttachment(c, c?.attachment)&&!c.exactResume&&!video.paused){
      const position=video.currentTime||0;
      if(c.lastProgressPosition!==position){
        c.lastProgressPosition=position;c.lastProgressAt=Date.now();
        if(c.buffering&&!c.awaitingFrame&&video.readyState>=2&&!video.seeking){c.buffering=false;updateOverlay();}
      }
      else if (c.kind === 'hls' && Date.now() - c.lastProgressAt >= 2500) {
        recoverHlsStall(c);
      }
      if(!c.manualSeek?.assignedAt&&!video.ended&&Date.now()-(c.lastProgressAt||Date.now())>10000&&!c.stallReported){
        c.stallReported=true;
        logPlaybackState(c,'stall');
        if(c.kind==='file'&&!c.localAttempted&&c.playbackEntry&&!seekPlaybackFailed(c)){
          recoverFileSeek(c);
        }
      }
    }
    const has = !!(c && c.sourceSet);
    const dur = displayDuration();
    settleFrame(c);
    const pos = dragging ? Number(ctl.seek.value) : c?.manualSeek?.target ?? (has ? c.seekTarget ?? mediaPos() : c?.localEntry && c.resumeTarget || 0);
    ctl.seek.disabled = !(c && originalDuration(c) > 0);
    setAttr(ctl.seek, 'title', ctl.seek.disabled ? 'Seeking is unavailable until the duration is known' : null);
    ctl.seek.max = String(dur > 0 ? dur : 1);
    if (!dragging) ctl.seek.value = String(Math.min(pos, dur > 0 ? dur : 1));
    const lim = has ? playableEnd() : 0;
    ctl.played.style.width = (L.fraction(pos, dur) * 100).toFixed(2) + '%';
    ctl.avail.style.width = (dur > 0 ? Math.min(1, (isFinite(lim) ? lim : dur) / dur) * 100 : 0).toFixed(2) + '%';
    setText(ctl.time, `${L.fmtClock(pos)} / ${dur > 0 ? L.fmtClock(dur) : '--:--'}`);
    const paused = video.paused || video.ended;
    const wantPlayIcon = paused ? 'play' : 'pause';
    if (ctl.play.dataset.icon !== wantPlayIcon) {
      ctl.play.dataset.icon = wantPlayIcon;
      ctl.play.replaceChildren(icon(wantPlayIcon));
      setAttr(ctl.play, 'aria-label', paused ? 'Play' : 'Pause');
      setAttr(ctl.play, 'title', paused ? 'Play (space)' : 'Pause (space)');
    }
    const muted = video.muted || video.volume === 0;
    if (ctl.mute.dataset.icon !== (muted ? 'mute' : 'volume')) {
      ctl.mute.dataset.icon = muted ? 'mute' : 'volume';
      ctl.mute.replaceChildren(icon(muted ? 'mute' : 'volume'));
      setAttr(ctl.mute, 'aria-label', muted ? 'Unmute' : 'Mute');
    }
    ctl.play.disabled = !has;
    updateControlsNote(c);
    updateKeepPoint();
  }

  function updateKeepPoint() {
    const c = cur;
    const entry = c?.detail?.entries?.find(e => e.id === c.playbackEntry);
    const point = c?.sourceSet && c.resumeDone && entry && !entry.protected && !c.keptEntries?.has(entry.id) && !c.goneEntries?.has(entry.id)
      ? L.cleanupPoint(c.completionPolicy, originalDuration(c), confirmedPosition(c) ?? 0) : null;
    setHidden(ctl.cleanupPoint, !point);
    setAttr(ctl.seek, 'aria-describedby', point ? 'player-cleanup-point' : null);
    if (point) {
      const percent = c.completionPolicy.completion_percent;
      const delay = c.completionPolicy.cleanup_delay_seconds || 0;
      const timing = delay > 0 ? 'Cleanup ' + (delay < 60 ? `in ${delay} s` : L.relTime(Date.now() + delay * 1000)) : 'Cleanup after playback';
      const label = `Watched threshold: ${percent}% at ${L.fmtClock(point.seconds)}. ${timing}. Keep protects this copy.`;
      ctl.cleanupPoint.style.left = (point.fraction * 100) + '%';
      setAttr(ctl.cleanupPoint, 'aria-label', label);
      setAttr(ctl.seekWrap, 'title', label);
      if (c.keepPointSeconds !== point.seconds) { c.keepPointSeconds = point.seconds; c.keepPointReached = false; }
      if (point.reached) c.keepPointReached = true;
      setText(keepPrompt.text, c.keepPointError || `Watched threshold reached · ${timing.toLowerCase()}.`);
    } else setAttr(ctl.seekWrap, 'title', null);
    setHidden(keepPrompt.el, !point || !c.keepPointReached || c.keepPromptDismissed || c.background || seekPlaybackFailed(c));
    keepPrompt.keep.disabled = !!c?.keepPointBusy;
    setText(keepPrompt.keep, c?.keepPointBusy ? 'Keeping…' : 'Keep');
  }

  function keepDiagnostic(c, id, error) {
    const detail = L.redactDetail(error && error.message, 200);
    M.api('POST', '/api/logs', { event: 'ui.keep.failed', message: JSON.stringify({ video_id: c.videoId, entry_id: id, status: error && error.status, detail, tab_media: c.tabMediaState || null, version: M.boot?.version }) }).catch(() => {});
  }

  /** The row was deleted from the library DB: it is no longer a copy on disk. */
  function markCopyGone(c, id) {
    if (!c.goneEntries) c.goneEntries = new Set();
    c.goneEntries.add(id);
    fetchDetail(c);
    if (c === cur) { updateKeepPoint(); updateControlsNote(c); }
  }

  /** Playback of a copy that no longer exists on disk can only come from what is already buffered. */
  function copyGone(c) { return !!(c && c.playbackEntry && c.goneEntries?.has(c.playbackEntry)); }

  function updateControlsNote(c) {
    setText(notes.stream, c ? (copyGone(c) ? 'Playing from memory' : L.streamLabel(c.status && c.status.playback)) : '');
  }

  /**
   * The tab list (native, polled twice a second) is the source of truth for what is on disk.
   * When it changes, re-read the player's own entry list so "on disk" labels, the Keep
   * prompt and the sidebar icon cannot disagree for long.
   */
  function mediaStateChanged(tabs) {
    const c = cur;
    if (!c || !c.videoId) return;
    const tab = (tabs || []).find((t) => t.face === 'watch' && t.video_id === c.videoId);
    const state = tab && tab.media_cache && tab.media_cache.state;
    if (!state || state === c.tabMediaState) return;
    c.tabMediaState = state;
    if (!c.detail || !c.playbackEntry) return;
    // Never cancel an in-flight read (an explicit comments Retry may own it); re-read once it lands.
    if (c.detailRequest) { c.detailRecheck = true; return; }
    if (state === 'missing' || state === 'failed') {
      if (c.detail.entries?.some((e) => e.id === c.playbackEntry && e.status === 'complete')) fetchDetail(c);
    } else if (state === 'cached') {
      c.goneEntries?.delete(c.playbackEntry);
      if (!c.detail.entries?.some((e) => e.status === 'complete')) fetchDetail(c);
    }
  }

  async function keepCurrentCopy() {
    const c = cur, id = c?.playbackEntry;
    if (!c || !id || c.keepPointBusy) return;
    c.keepPointBusy = true; c.keepPointError = null; updateKeepPoint();
    try {
      await M.api('POST', '/api/entries/' + encodeURIComponent(id) + '/promote');
      if (!c.keptEntries) c.keptEntries = new Set();
      c.keptEntries.add(id);
      if (c === cur) { notice('Copy kept in your library'); fetchDetail(c); }
    } catch (e) {
      keepDiagnostic(c, id, e);
      if (e && e.status === 404) {
        // The cache cap (or another cleanup) already deleted this copy. Playback can
        // continue from the webview's buffer, but there is nothing left to protect.
        markCopyGone(c, id);
        if (c === cur) notice('This copy was already removed from disk to free space, so it cannot be kept.', 9000);
      } else c.keepPointError = 'Could not keep this copy. Try again.';
    } finally {
      c.keepPointBusy = false;
      if (c === cur) updateKeepPoint();
    }
  }

  function togglePlay() {
    if (!cur || !cur.sourceSet || cur.recoveryError) return;
    if (video.paused || video.ended) {
      cur.playIntent=true;
      if (video.ended) { commitSeek(0, false, true); return; }
      if (cur.exactResume) return; // resume playback only after the recovery position is verified
      cur.needsClick = false;
      startPlayback(cur);
    } else {cur.playIntent=false;video.pause();}
  }
  const SEEK_WAIT_MS = 30_000;
  const SEEK_SETTLE_MS = 12_000;
  // Allow for sub-frame rounding, without counting an ordinary clock tick as a 5s/10s seek.
  const SEEK_EPSILON = 0.08;
  const RESTORE_EPSILON = 0.005;
  let seekSequence = 0;

  function finishSeek(c, outcome, reason, message) {
    const seek = c.manualSeek;
    if (!seek) return;
    if (outcome === 'applied') confirmEndAssignment(c, seek.assignment, seek.id);
    else clearEndSignal(c);
    c.manualSeek = null;
    clearTimeout(c.seekTimer);
    c.seekTarget = null;
    const resumePlay = outcome === 'applied' && (seek.replay || c.exactResume);
    if (outcome === 'applied') {
      c.unconfirmedSeek = undefined; c.resumeFromFallback = false; c.resumeDone = true;
      clearExactResume(c);
      releaseTerminalLatch(c);
    }
    logManualSeek(c, seek, outcome, reason);
    if (message !== undefined) notice(message);
    if (resumePlay) startPlayback(c);
  }

  function waitForSeek(c, seek, reason) {
    if (seek.waitReason !== reason) {
      seek.waitReason = reason;
      logManualSeek(c, seek, 'queued', reason);
      notice('Will seek to ' + L.fmtClock(seek.target) + ' when available', SEEK_WAIT_MS);
    }
  }

  function confirmedPosition(c) {
    if (c.exactResume) return c.exactResume.target;
    if (c.resumeFromFallback) return null;
    if (c.unconfirmedSeek !== undefined || !c.resumeDone) {
      return c.unconfirmedSeek !== undefined ? c.unconfirmedSeek : c.resumeTarget == null ? null : requestedResumePosition(c);
    }
    return mediaPos();
  }

  function refreshCompletedCopyForSeek(c, seek) {
    if (!c.sourceSet || c.localEntry || c.attachedFinalFile) return false;
    const now = Date.now();
    const retainedHlsEnd = seek.toEnd && !c.win && c.kind === 'hls';
    if (retainedHlsEnd && now >= seek.deadline) return false;
    if (attachCompletedCopyForSeek(c, seek)) return true;
    if (seek.statusUntil !== undefined && (!retainedHlsEnd || now < seek.statusUntil)) {
      return now < seek.statusUntil;
    }
    const statusUntil = retainedHlsEnd ? Math.min(now + 2000, seek.deadline) : now + 2000;
    seek.statusUntil = statusUntil;
    const attachment = c.attachment;
    const entryId = c.playbackEntry;
    if (!entryId) return true;
    M.api('GET', '/api/entries/' + encodeURIComponent(entryId)).then(entry => {
      if (!ownsAttachment(c, attachment) || c.manualSeek !== seek || seek.statusUntil !== statusUntil || Date.now() >= statusUntil) return;
      if (!isCompletedEntry(c, entryId, entry)) return;
      attachCompletedCopyForSeek(c, seek, filePlayback(entry));
    }).catch(() => {});
    return true;
  }

  function expireSeek(c, seek, reason, message) {
    const changedPosition = seek.ownsWindow || c.unconfirmedSeek !== undefined;
    const rollback = confirmedPosition(c);
    finishSeek(c, 'ignored', reason, message);
    if (!changedPosition) {
      if (video.ended && !c.terminal) recoveryFailed(c, 'Could not verify the end of playback. Retry to reopen the video.');
      else maybeResume();
      return;
    }
    if (rollback == null) {
      recoveryFailed(c, 'The previous playback position could not be verified.');
      return;
    }
    c.unconfirmedSeek = rollback;
    beginExactResume(c, rollback);
    c.resumeDone = false;
    preservePlayIntent(c, seek);
    if (c.localEntry) {
      prepareLocalPlayback(c, c.localEntry, rollback);
    } else if (c.attachedPlayback) {
      reopenAt(c, c.attachedPlayback, rollback);
    }
  }

  function resetSeekAssignment(seek) {
    delete seek.assignedAt;
    delete seek.assignment;
    delete seek.statusUntil;
    seek.waitReason = null;
    seek.deadline = Date.now() + SEEK_WAIT_MS;
  }

  // Do not mistake `currentTime = target`, a clamped position, or a stale
  // seeked event for a decoded frame at the requested position.
  function positionAssignment(c, mediaTarget) {
    const before = video.currentTime;
    const delta = Math.abs(mediaTarget - before);
    return { attachment: c.attachment, entryId: c.playbackEntry, mediaTarget, before, alreadyThere: delta <= 0.001,
      tolerance: Math.min(SEEK_EPSILON, Math.max(0.001, delta / 2)) };
  }
  function assignPosition(assignment) {
    if (assignment.alreadyThere) return;
    video.currentTime = assignment.mediaTarget;
    assignment.seeking = video.seeking;
  }
  function ownsPositionAssignment(c, assignment) {
    return !!assignment && ownsAttachment(c, assignment.attachment) && assignment.entryId === c.playbackEntry;
  }
  function positionSettled(c, assignment) {
    return ownsPositionAssignment(c, assignment) && hasAttachmentMetadata(c) && video.readyState >= 2 && !video.seeking
      && Math.abs(video.currentTime - assignment.mediaTarget) <= (video.ended ? Math.min(RESTORE_EPSILON, assignment.tolerance) : assignment.tolerance)
      && (assignment.alreadyThere || (assignment.seeked && video.currentTime !== assignment.before));
  }

  function preservePlayIntent(c, seek) {
    if (seek.replay || !hasAttachmentMetadata(c)) return;
    c.playIntent = c.playIntent !== false && (!video.paused || !c.started
      || (video.ended && (seek.wasPlaying ?? true)));
  }

  function recoverFileSeek(c, decodeError = false) {
    const attachment = c.attachment, entryId = c.playbackEntry;
    if (!ownsAttachment(c, attachment) || attachment.fileRecovery) return;
    const seek = c.manualSeek;
    if (seek && attachCompletedCopyForSeek(c, seek, c.status?.playback, decodeError)) return;
    const fallback = () => {
      const pending = c.manualSeek;
      prepareLocalPlayback(c, entryId, pending?.target, pending || undefined);
    };
    if (!seek || c.attachedFinalFile) { fallback(); return; }
    // The failed linear connection and the Watch status can both be behind
    // cache completion. Check this exact entry before preparing compatibility.
    const finish = entry => {
      if (!ownsAttachment(c, attachment) || !attachment.fileRecovery) return;
      clearTimeout(attachment.fileRecovery);
      attachment.fileRecovery = null;
      const pending = c.manualSeek;
      if (pending && isCompletedEntry(c, entryId, entry) && attachCompletedCopyForSeek(c, pending, filePlayback(entry), decodeError)) return;
      fallback();
    };
    attachment.fileRecovery = setTimeout(finish, 2000);
    M.api('GET', '/api/entries/' + encodeURIComponent(entryId)).then(finish, () => finish());
  }

  // WebKit can shrink an HLS timeline to the buffered edge after a pause.
  // It then emits waiting indefinitely, with neither an error nor an EOF.
  async function recoverHlsStall(c) {
    const attachment = c.attachment, entry = c.playbackEntry;
    const position = video.currentTime, progress = c.lastProgressAt;
    const stalled = () => ownsAttachment(c, attachment) && c.kind === 'hls'
      && entry && entry === c.playbackEntry && c.started && (c.buffering || video.readyState < 3)
      && c.resumeDone && !c.resumeFromFallback && !c.resumePending && !c.exactResume
      && !c.manualSeek && !c.win && !c.localEntry && !c.endSignal && !c.terminal
      && !c.error && !c.recoveryError && !c.mediaError && !video.error
      && !video.paused && !video.ended && !video.seeking && c.playIntent !== false
      && position > 0 && position === video.currentTime && progress === c.lastProgressAt;
    if (!stalled() || attachment.checkingCopy || Date.now() < attachment.nextCopyCheck) return;
    attachment.checkingCopy = true;
    const playback = await completedPlaybackForRetry(c, entry);
    attachment.checkingCopy = false;
    attachment.nextCopyCheck = Date.now() + 3000;
    if (!playback || ['mkv','webm'].includes(playback.ext) || !stalled()) return;
    logPlaybackState(c, 'stall', 'resume_cached_file');
    beginExactResume(c, position);
    reopenAt(c, playback, position);
  }

  // A short video may finish caching while its playlist or player script
  // is still loading. Only replace a stalled first frame of the same copy.
  function recoverHlsStartup(c) {
    if (!c || c.kind !== 'hls' || c.started || !ownsAttachment(c, c.attachment)
        || c.localEntry || c.windowOwnershipLost || c.manualSeek || c.exactResume
        || c.recoveryError || c.error || c.playIntent === false || video.seeking
        || video.currentTime > 0 || c.resumePending || c.resumeTarget > 0) return;
    if (!c.mediaError && !video.error && (video.readyState >= 2 || c.needsClick
        || Date.now() - c.attachment.openedAt < 2200)) return;
    const pb = c.status?.playback;
    if (!pb?.ready || pb.kind !== 'file' || pb.state !== 'cached' || !c.playbackEntry
        || pb.entry_id !== c.playbackEntry || pb.url_path !== '/media/' + c.playbackEntry
        || !L.mediaUrl(pb, M.origin, M.token)) return;
    advanceSourceGeneration(c);
    detachSource(c);
    c.mediaError = null;
    c.resumeDone = false;
    setSource(c, {playback: pb});
    restartWatchPoll(c);
  }

  function attachCompletedCopyForSeek(c, pending, pb = c.status?.playback, decodeError = false) {
    if (pb && ownsAttachment(c, c.attachment) && !c.error && !c.recoveryError && !c.mediaError && (decodeError || !video.error)
        && !c.attachedFinalFile && !c.localEntry && pb.ready && pb.kind === 'file' && pb.state === 'cached'
        && pb.entry_id === c.playbackEntry && pb.url_path === '/media/' + c.playbackEntry && !['mkv', 'webm'].includes(pb.ext || c.detail?.entries?.find(e => e.id === pb.entry_id)?.ext)
        && L.mediaUrl(pb, M.origin, M.token)) {
      // A linear response already opened by the media engine cannot gain range support
      // retroactively. Open the finished copy once, preserving pause and the pending seek.
      if (!c.exactResume) preservePlayIntent(c, pending);
      advanceSourceGeneration(c);
      const rollback = confirmedPosition(c);
      resetSeekAssignment(pending);
      const provisional = c.resumeFromFallback;
      detachSource(c, pending);
      c.resumeFromFallback = provisional;
      if (rollback == null) c.resumeDone = false;
      c.unconfirmedSeek = rollback;
      setSource(c, { playback: pb });
      restartWatchPoll(c);
      return true;
    }
    return false;
  }

  function seekPlaybackFailed(c) {
    return c.error || c.recoveryError || c.mediaError || (c.sourceSet && video.error);
  }

  function advanceSeek(c) {
    const seek = c.manualSeek;
    if (!seek || c !== cur || c.attachment?.fileRecovery) return;
    if (c.exactResume && Date.now() >= c.exactResume.deadline) {
      recoveryFailed(c, 'Could not restore the previous playback position. Retry to reopen the video.');
    }
    if (seekPlaybackFailed(c)) {
      if (!c.recoveryError && (seek.ownsWindow || c.unconfirmedSeek !== undefined)) {
        recoveryFailed(c, 'Could not restore the previous playback position. Retry to reopen the video.');
      }
      finishSeek(c, 'ignored', 'playback_error', 'Cannot seek because playback failed.');
      return;
    }
    if (seek.assignedAt === undefined && Date.now() >= seek.deadline) {
      if (refreshCompletedCopyForSeek(c, seek)) return;
      expireSeek(c, seek, seek.waitReason || 'readiness_timeout', 'Cannot seek to ' + L.fmtClock(seek.target) + ' yet.');
      return;
    }
    if (seek.assignedAt !== undefined) {
      if ((!c.win || ownsAttachedWindow(c)) && positionSettled(c, seek.assignment)) {
        finishSeek(c, 'applied', 'position_confirmed', '');
      } else if (Date.now() - seek.assignedAt >= SEEK_SETTLE_MS) {
        if (refreshCompletedCopyForSeek(c, seek)) return;
        expireSeek(c, seek, 'position_not_reached', 'The player could not seek to ' + L.fmtClock(seek.target) + '.');
      }
      return;
    }
    if (!c.sourceSet) return waitForSeek(c, seek, seek.preparing ? 'preparing_window' : 'source_not_attached');
    if (seek.toEnd && !c.win && c.kind === 'hls' && !c.localEntry) {
      if (refreshCompletedCopyForSeek(c, seek)) return waitForSeek(c, seek, 'checking_completed_copy');
      expireSeek(c, seek, 'readiness_timeout', 'The end of the stream is not ready to seek yet.');
      return;
    }
    if (seek.toEnd && !(endTarget(c) > 0)) return waitForSeek(c, seek, 'metadata_not_ready');
    if (seek.toEnd && c.attachedFinalFile && finalFileDuration(c) == null) {
      return waitForSeek(c, seek, 'metadata_not_ready');
    }
    if (c.win && !ownsAttachedWindow(c)) return waitForSeek(c, seek, 'window_not_owned');
    const target = seek.toEnd ? endTarget(c) || seek.target : seek.target;
    // commitSeek clamps ordinary input on the original timeline once. A
    // replacement's shorter native extent must not rewrite that request.
    const plan = L.seekPlan(c.win, target);
    if (plan.kind === 'prepare') {
      if (seek.preparing) return waitForSeek(c, seek, 'preparing_window');
      seek.preparing = true;
      c.seekTarget = plan.target; c.buffering = true; c.awaitingFrame = true; updateOverlay();
      waitForSeek(c, seek, 'preparing_window');
      c.seekTimer = setTimeout(() => {
        if (c === cur && c.manualSeek === seek && seek.assignedAt === undefined && L.seekDue(c, cur, plan.target)) {
          if (seekPlaybackFailed(c)) {
            finishSeek(c, 'ignored', 'playback_error', 'Cannot seek because playback failed.');
            return;
          }
          if (!ownsAttachedWindow(c)) {
            seek.preparing = false;
            c.seekTarget = null;
            waitForSeek(c, seek, 'window_not_owned');
            return;
          }
          const latest = L.seekPlan(c.win, seek.toEnd ? endTarget(c) || seek.target : seek.target);
          if (latest.kind !== 'prepare') {
            seek.preparing = false;
            c.seekTarget = null;
            advanceSeek(c);
            return;
          }
          prepareLocalPlayback(c, c.localEntry, latest.target, seek);
        }
      }, L.SEEK_DEBOUNCE_MS);
      return;
    }
    const endOfCompletedWindow = seek.toEnd && c.win?.complete ? c.win.until - c.win.offset : null;
    const readiness = hasAttachmentMetadata(c) ? L.manualSeekReadiness(video, plan.time, false, endOfCompletedWindow)
      : { reason: 'metadata_not_ready' };
    if (readiness.reason) {
      attachCompletedCopyForSeek(c, seek);
      return waitForSeek(c, seek, readiness.reason);
    }
    if (video.seeking) {
      if (attachCompletedCopyForSeek(c, seek)) return;
      return waitForSeek(c, seek, 'previous_native_seek');
    }
    const resume = { unconfirmedSeek: c.unconfirmedSeek, resumeDone: c.resumeDone, resumeTarget: c.resumeTarget, resumePending: c.resumePending };
    c.unconfirmedSeek = confirmedPosition(c);
    c.resumeDone = false;
    c.resumeTarget = null;
    c.resumePending = null;
    try {
      if (!video.ended) seek.wasPlaying = !video.paused;
      seek.assignment = positionAssignment(c, readiness.time);
      seek.assignedAt = Date.now();
      c.lastProgressAt = seek.assignedAt;
      assignPosition(seek.assignment);
      clearTimeout(c.seekTimer);
      c.seekTarget = null;
    } catch (_) {
      Object.assign(c, resume);
      delete seek.assignedAt;
      delete seek.assignment;
      if (attachCompletedCopyForSeek(c, seek)) return;
      return waitForSeek(c, seek, 'position_assignment_failed');
    }
    advanceSeek(c);
  }

  function commitSeek(t, toEnd = false, replay = false) {
    const c = cur;
    if (!c || c.recoveryError || c.exactResume) return;
    if (c.terminal) c.queueRevision++; // A user seek takes precedence over pending auto-advance.
    clearEndSignal(c);
    const previous = c.manualSeek;
    if (previous) finishSeek(c, 'ignored', 'superseded');
    clearTimeout(c.seekTimer);c.seekTarget=null;
    const seek = c.manualSeek = { id: ++seekSequence, target: L.seekPlan(null, t, toEnd ? t : originalDuration(c)).original, toEnd, replay, ownsWindow: !!previous?.ownsWindow, deadline: Date.now() + SEEK_WAIT_MS };
    logManualSeek(c, seek, 'issued', 'user_request');
    if (previous?.preparing && !c.sourceSet && c.localEntry && !seekPlaybackFailed(c)) {
      seek.preparing = true;
      prepareLocalPlayback(c, c.localEntry, seek.target, seek);
    }
    advanceSeek(c);
    updateControls();
  }
  function seekBy(d) { commitSeek((cur?.manualSeek?.target ?? mediaPos()) + d); }
  function toggleMute() { video.muted = !video.muted; prefs.muted = video.muted; savePref('muted', video.muted ? '1' : '0'); updateControls(); }
  loop.addEventListener('click', () => { video.loop = !video.loop; setAttr(loop, 'aria-pressed', String(video.loop)); });
  function sizeTheatre() {
    if(root.classList.contains('theatre'))root.style.setProperty('--theatre-stage-height',Math.max(200,document.querySelector('#content').clientHeight-ctl.bar.offsetHeight)+'px');
  }
  window.addEventListener('resize',sizeTheatre);
  if(window.ResizeObserver){const observer=new ResizeObserver(sizeTheatre);observer.observe(document.querySelector('#content'));observer.observe(ctl.bar);}
  async function toggleTheatre() {
    const before=player.getBoundingClientRect().toJSON();
    const wasFullscreen=!!fsEl()||player.classList.contains('expanded');
    if(fsEl()) {try{await (document.exitFullscreen||document.webkitExitFullscreen).call(document);}catch(e){M.flashError(e);return;}}
    player.classList.remove('expanded');
    const on = root.classList.toggle('theatre');
    sizeTheatre();
    setAttr(theatre, 'aria-pressed', String(on));
    setAttr(theatre, 'title', on ? 'Exit theatre mode' : 'Theatre mode');
    requestAnimationFrame(()=>M.api('POST','/api/logs',{event:'ui.player.theatre',message:JSON.stringify({enabled:on,before,after:player.getBoundingClientRect().toJSON(),stage:video.parentElement.getBoundingClientRect().toJSON(),was_fullscreen:wasFullscreen,background:!!cur?.background,width:innerWidth,height:innerHeight,version:M.boot?.version})}).catch(()=>{}));
  }
  theatre.addEventListener('click', toggleTheatre);
  const inPip = () => document.pictureInPictureElement === video || video.webkitPresentationMode === 'picture-in-picture';
  async function exitPip(media = video) {
    try {
      if (document.pictureInPictureElement === media) await document.exitPictureInPicture();
      else if (media.webkitPresentationMode === 'picture-in-picture') media.webkitSetPresentationMode('inline');
    } catch (e) { /* already closed by the system */ }
  }
  function updateNowPlaying() {
    nowPlaying.hidden=!cur||!cur.background;
    nowPreview.classList.toggle('in-pip',inPip());
    document.body.classList.toggle('has-playback-mini',!!cur?.background);
    if(cur){
      const title=cur.detail?.meta?.title||cur.videoId;
      setText(nowTitle,title);setAttr(nowPlaying,'title',(video.paused?'Paused: ':'Playing: ')+title);
      setText(nowChannel,cur.detail?.meta?.channel||'');
      const durationValue=displayDuration();
      nowSeek.disabled=!(originalDuration(cur)>0);nowSeek.max=String(durationValue||1);
      if(document.activeElement!==nowSeek)nowSeek.value=String(mediaPos());
      setText(nowTime,L.fmtClock(mediaPos())+' / '+L.fmtClock(durationValue));
      nowToggle.replaceChildren(icon(video.paused?'play':'pause'));
      setAttr(nowToggle,'aria-label',video.paused?'Play background video':'Pause background video');
      setAttr(nowPreview,'title','Return to '+title);
    }
    pip.disabled=nowPip.disabled=M.settings.pip_mode==='disabled'||!cur?.sourceSet||video.readyState===0;
    setAttr(pip,'aria-pressed',String(inPip()));
    placeMiniVideo();requestAnimationFrame(placeMiniVideo);
  }
  async function enterPip(automatic) {
    const c = cur, attachment = c?.attachment;
    if (!ownsAttachment(c, attachment) || c.pipPending || M.settings.pip_mode === 'disabled') return;
    const media = attachment.media;
    c.pipPending = attachment;
    try {
      if (media.requestPictureInPicture && document.pictureInPictureEnabled) await media.requestPictureInPicture();
      else if (media.webkitSetPresentationMode && (!media.webkitSupportsPresentationMode || media.webkitSupportsPresentationMode('picture-in-picture'))) media.webkitSetPresentationMode('picture-in-picture');
      else throw new Error('Picture in picture is unavailable in this web engine.');
      if (!ownsAttachment(c, attachment)) { await exitPip(media); return; }
      c.pipSessionStarted = true;
      if (automatic && !c.background && M.settings.pip_return_to_inline !== false) await exitPip();
    } catch (e) {
      if (ownsAttachment(c, attachment)) {
        if (c.background && (!c.sourceSet || !c.started)) {
          // Automatic PiP may be denied before video playback is ready.
          // Do not leave an unfinished player alive behind another page.
          M.flash('info', 'Picture in picture was unavailable; reopen the video to play.', 6000);
          leave();
          return;
        }
        const fallback = c.background && M.settings.background_playback ? ' Continuing audio in the background.' : (c.background ? ' Playback paused.' : '');
        M.flash('info', M.errText(e) + fallback, 7000);
        if (c.background && !M.settings.background_playback) { c.playIntent = false; video.pause(); }
      }
    } finally { if (c.pipPending === attachment) c.pipPending = null; updateNowPlaying(); }
  }
  function togglePip() { if (inPip()) exitPip(); else enterPip(false); }
  function prepareBackground(destinationTab) {
    const c = cur;
    if (!c || c.tabId === destinationTab || inPip() || c.pipPending || video.paused || video.ended || !c.sourceSet) return;
    if (M.settings.pip_mode === 'automatic') {
      c.background = true;
      // Call the browser API before yielding away the navigation click's user activation.
      enterPip(true);
    }
  }
  function pipChanged() {
    if (cur && inPip()) cur.pipSessionStarted = true;
    else if (cur?.background && !cur.pipPending && M.settings.pause_when_pip_closes !== false) video.pause();
    updateNowPlaying();
  }
  onVideo('enterpictureinpicture', pipChanged);
  onVideo('leavepictureinpicture', pipChanged);
  onVideo('webkitpresentationmodechanged', pipChanged);
  pip.addEventListener('click', togglePip);
  function detachSource(c, keepSeek) {
    report();
    c.verifiedDuration = finalFileDuration(c) ?? c.verifiedDuration;
    if (c.manualSeek !== keepSeek) finishSeek(c, 'ignored', 'source_changed', '');
    c.sourceSet = false;
    clearEndSignal(c);
    c.recoveryError = null;
    c.recoveryPosition = null;
    c.recoveryEofEntry = null;
    c.unconfirmedSeek = undefined;
    c.resumeFromFallback = false;
    c.loadingEngine=false;c.buffering=false;c.needsClick=false;c.resumePending=null;
    retirePlayer(c);
  }
  function playCopy(entry) {
    const c = cur; if (!c) return;
    if(c.playbackEntry===entry.id&&c.sourceSet){if(video.ended)togglePlay();else startPlayback(c);return;}
    const attached=c.sourceSet&&!!video.currentSrc;
    // A user-selected replacement at confirmed EOF is a replay, not an
    // exact restoration to the last frame (which cannot settle at EOF).
    const replay = atConfirmedEOF(c, c.terminal);
    const position = c.recoveryPosition ?? (replay ? 0 : confirmedPosition(c));
    const exact = c.recoveryPosition != null || isCapturedResume(c);
    if(c.localEntry)stopLocalPlayback(c.localEntry,c.localGeneration);
    c.localEntry=null;c.localAttempted=false;c.localGeneration=null;c.localPreparing=false;c.acceptedWindow=null;c.openingWatch=false;
    c.windowMismatchSince = null; c.windowOwnershipLost = false; c.metadataPollAttempts = 0;
    advanceSourceGeneration(c);
    cancelWatchPoll(c);clearTimeout(c.seekTimer);c.seekTarget=null;
    if (replay && c.recoveryPosition == null) c.playIntent = true;
    else if (attached && !c.recoveryError && !c.exactResume) c.playIntent = video.ended ? c.playIntent !== false : !video.paused;
    detachSource(c);
    clearExactResume(c);
    c.resumeTarget=position; c.resumeTargetExact=exact;
    if (exact && position != null) beginExactResume(c, position, SEEK_WAIT_MS);
    c.win = null; c.resumeDone = false; c.error = c.mediaError = null;
    c.status = Object.assign({}, c.status, { playback: { entry_id: entry.id, kind: 'file', state: 'cached', ready: true, height: entry.actual_height, variant: entry.variant, progress: 1, url_path: entry.media_url } });
    c.explicitPlayback=c.status.playback;
    setSource(c, c.status); updateControls();
    fetchDetail(c);
    if (!c.localEntry) restartWatchPoll(c);
  }
  sourceChoice.addEventListener('change', () => {
    const e = cur?.detail?.entries?.find((e) => e.id === sourceChoice.value);
    if (e?.status === 'complete') playCopy(e);
    else if (sourceChoice.value.startsWith('download:')) cacheQuality(sourceChoice.value.slice(9));
  });

  const fsEl = () => document.fullscreenElement || document.webkitFullscreenElement || null;
  function toggleFullscreen() {
    if (fsEl()) { (document.exitFullscreen || document.webkitExitFullscreen).call(document); return; }
    if (player.classList.contains('expanded')) { player.classList.remove('expanded'); M.scheduleLayout(); return; }
    const req = player.requestFullscreen || player.webkitRequestFullscreen;
    if (req) {
      try { const p = req.call(player); if (p && p.catch) p.catch(() => expand()); } catch (e) { expand(); return; }
      // WKWebView may ignore element fullscreen without telling us: fill the window instead.
      setTimeout(() => { if (!fsEl() && cur) expand(); }, 350);
    } else expand();
  }
  function expand() { player.classList.add('expanded'); }
  document.addEventListener('keydown', (ev) => { if (ev.key === 'Escape' && player.classList.contains('expanded')) { player.classList.remove('expanded'); } });

  ctl.play.addEventListener('click', togglePlay);
  ov.bigPlay.addEventListener('click', togglePlay);
  ctl.mute.addEventListener('click', toggleMute);
  ctl.fs.addEventListener('click', toggleFullscreen);
  onVideo('click', togglePlay);
  onVideo('dblclick', toggleFullscreen);
  ctl.vol.addEventListener('input', () => { video.volume = Number(ctl.vol.value); video.muted = false; prefs.volume = video.volume; prefs.muted = false; savePref('volume', video.volume); savePref('muted', '0'); updateControls(); });
  ctl.speed.addEventListener('change', () => { prefs.speed = Number(ctl.speed.value); video.playbackRate = prefs.speed; video.defaultPlaybackRate = prefs.speed; savePref('speed', prefs.speed); });
  ctl.seek.addEventListener('pointerdown', () => { dragging = true; });
  const endDrag = () => { dragging = false; };
  window.addEventListener('pointerup', endDrag);
  ctl.seek.addEventListener('input', () => { setText(ctl.time, `${L.fmtClock(Number(ctl.seek.value))} / ${displayDuration() > 0 ? L.fmtClock(displayDuration()) : '--:--'}`); });
  ctl.seek.addEventListener('change', () => { commitSeek(Number(ctl.seek.value), Number(ctl.seek.value) === originalDuration(cur)); dragging = false; });
  ov.retry.addEventListener('click', () => retry());

  document.addEventListener('fullscreenchange', () => { updateControls(); M.scheduleLayout(); });

  // Player keyboard shortcuts: only while the watch view is up and no dialog is open.
  window.addEventListener('keydown', (ev) => {
    if (ev.defaultPrevented || !cur || cur.background || document.querySelector('dialog[open]') || ev.isComposing || ev.target?.closest?.('.comments-sec')) return;
    const t = ev.target || {};
    const act = L.playerKeyAction(ev, { tag: t.tagName, type: t.type, editable: !!t.isContentEditable, tabControl: !!t.closest?.('#tabstrip button.tab-main') });
    if (!act) return;
    if((act==='queue-next'||act==='queue-previous')&&cur.queue){ev.preventDefault();advanceQueue(act==='queue-next'?1:-1,false);return;}
    ev.preventDefault();
    if (act === 'toggle') togglePlay();
    else if (act === 'fullscreen') toggleFullscreen();
    else if (act === 'mute') toggleMute();
    else if (act === 'theatre') toggleTheatre();
    else if (act.seek) seekBy(act.seek);
    else if (act.percent != null) {
      if (originalDuration(cur) > 0) commitSeek(originalDuration(cur) * act.percent / 100);
      else notice('Seeking is unavailable until the duration is known');
    }
    else if (act === 'start') commitSeek(0);
    else if (act === 'end') {
      const end = endTarget(cur);
      if (end > 0 || cur.attachedFinalFile || (cur.kind === 'hls' && !cur.win && cur.playbackEntry)) commitSeek(end, true);
      else notice('Seeking is unavailable until the duration is known');
    }
    else if (act.volume) { video.volume = Math.max(0, Math.min(1, video.volume + act.volume / 100)); video.muted = false; updateControls(); }
    else if (act.speed) { const rates = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2]; const i = rates.indexOf(video.playbackRate); const next = rates[Math.max(0, Math.min(rates.length - 1, i + act.speed))]; video.playbackRate = next; video.defaultPlaybackRate = next; ctl.speed.value = String(next); savePref('speed', next); }
    else if (act === 'pip') togglePip();
    else if (act === 'frame-back' || act === 'frame-forward') { if (video.paused) seekBy(act === 'frame-back' ? -1 / 30 : 1 / 30); }
  });

  /* ------------------------------------------------------------------ playback reporting */

  // Serialize writes by video, not by player/attachment: a new owner or
  // replay can report before the previous owner's response comes back.
  const playbackWrites = new Map();
  function enqueuePlaybackWrite(write) {
    const id = write.body.video_id;
    const pending = playbackWrites.get(id);
    if (pending) {
      // Coalesce waiting progress, but never across an EOF or over a write
      // already on the wire. This bounds periodic progress during a slow POST.
      const last = pending.length - 1;
      if (!write.eof && last >= 0 && !pending[last].eof) pending[last] = write;
      else pending.push(write);
      return;
    }
    const queue = [write];
    playbackWrites.set(id, queue);
    drainPlaybackWrites(id, queue);
  }

  function atConfirmedEOF(c, eof) {
    return !!eof && c.terminal === eof && c.sourceInstance === eof.sourceInstance && hasAttachmentMetadata(c)
      && (!c.win || ownsAttachedWindow(c)) && c.resumeDone && !c.resumeFromFallback && !c.manualSeek && !c.exactResume
      && c.unconfirmedSeek === undefined && !seekPlaybackFailed(c) && video.ended && !video.seeking
      && sameEndpoint(mediaPos(), eof.edge, RESTORE_EPSILON);
  }

  async function drainPlaybackWrites(id, pending) {
    try {
      while (pending.length) {
        const { c, attachment, body, eof } = pending.shift();
        const live = () => ownsAttachment(c, attachment) && (!c.win || ownsAttachedWindow(c));
        const ownsEOF = () => !eof.navigationPending && !c.background && !c.pendingNavigation && c.tabId === eof.tabId
          && c.queueRevision === eof.queueRevision && c.queue === eof.queue && c.queue?.index === eof.index
          && atConfirmedEOF(c, eof);
        let result;
        try {
          result = await M.api('POST', '/api/ingest/playback', body, { keepalive: true });
        } catch (_) {
          // No automatic retry: a transport failure can hide a committed write.
          if (eof && ownsEOF()) notice('Could not confirm that playback was saved.' + (eof.queue ? ' Select the next video to continue.' : ''));
          continue;
        }
        if (eof?.queue && ownsEOF()) advanceQueue(1, true);
        if (body.started && !c.featuredReported) { c.featuredReported = true; M.refreshFeatured?.(true); }
        if (live() && result?.completion_policy) { c.completionPolicy = result.completion_policy; updateKeepPoint(); }
      }
    } finally {
      playbackWrites.delete(id);
    }
  }

  function report(terminal = null) {
    const c = cur;
    // While a seek is queued or being restored, don't publish the element's provisional clock.
    if (!hasAttachmentMetadata(c) || (c.win && !ownsAttachedWindow(c)) || !c.resumeDone || c.resumeFromFallback || c.manualSeek || c.exactResume
        || c.unconfirmedSeek !== undefined || seekPlaybackFailed(c) || video.readyState < 2 || video.seeking
        || c.terminal || (!terminal && (video.ended || c.endSignal))) return false;
    if (terminal && (!terminal.confirmed || !ownsEndSignal(c, terminal) || !video.ended)) return false;
    const position = terminal ? terminal.edge : confirmedPosition(c);
    if (position == null) return false;
    // Latch before enqueueing: pause, pagehide and detach must not turn EOF
    // back into active progress while this write is waiting or in flight.
    const eof = terminal ? (c.terminal = { edge: terminal.edge, sourceInstance: c.sourceInstance, tabId: c.tabId,
      queue: c.queue, index: c.queue?.index, queueRevision: c.queueRevision,
      navigationPending: !!c.pendingNavigation }) : null;
    const dur = Math.round(originalDuration(c));
    const pb = c.status && c.status.playback;
    const body = {
      video_id: c.videoId,
      started: !!c.started,
      position_seconds: Math.floor(position),
      duration_seconds: dur > 0 ? dur : null,
      watch_height: c.playbackHeight || video.videoHeight || (pb && pb.height) || null,
      paused: video.paused,
    };
    if (terminal) body.ended = true;
    enqueuePlaybackWrite({ c, attachment: c.attachment, body, eof });
    return true;
  }

  function releaseTerminalLatch(c) {
    if (c.terminal && hasAttachmentMetadata(c) && video.readyState >= 2 && !video.seeking && !video.ended
        && Math.abs(mediaPos() - c.terminal.edge) > Math.min(RESTORE_EPSILON, c.terminal.edge / 2)) c.terminal = null;
  }

  // HLS status for a growing download describes the job, not the playlist
  // attached to the element. A later request to its URL may even see a different
  // playlist. Confirm a retained edge against the exact *completed file*.
  const EOF_WAIT_MS = 10_000;
  const EOF_EPSILON = 0.1; // Allow for native/manifest frame rounding on the same timeline.
  function nativeEndpoint(media, tolerance = EOF_EPSILON) {
    if (media.readyState < 1 || media.error || !(media.duration > 0) || !Number.isFinite(media.duration)) return null;
    const ranges = media.seekable;
    if (!ranges.length || !sameEndpoint(ranges.end(ranges.length - 1), media.duration, tolerance)) return null;
    return media.duration;
  }

  function sameEndpoint(a, b, tolerance = EOF_EPSILON) {
    return Number.isFinite(a) && Number.isFinite(b) && Math.abs(a - b) <= tolerance;
  }

  function clearEndSignal(c) {
    const signal = c.endSignal;
    c.endSignal = null;
    clearTimeout(signal?.timer);
    signal?.cancelProbe?.();
  }

  function recoveryFailed(c, detail, pos = c.exactResume?.target ?? c.endSignal?.edge ?? c.unconfirmedSeek,
    eofRetryEntry = c.exactResume?.eofRetryEntry) {
    if (pos != null) c.recoveryPosition = pos;
    c.recoveryEofEntry = eofRetryEntry;
    clearEndSignal(c);
    clearExactResume(c);
    c.resumePending = null;
    c.resumeDone = false;
    c.recoveryError = { ...L.failureView('media_error'), detail };
    c.buffering = false;
    stopReporter();
    video.pause();
    updateOverlay();
  }

  function ownsEndSignal(c, signal) {
    return c?.endSignal === signal && ownsAttachment(c, signal.attachment)
      && c.playbackEntry === signal.entryId;
  }

  // Promote the held event only from the settlement of its own live assignment.
  // In particular, a later resume at the same clock is not evidence for it.
  function confirmEndAssignment(c, assignment, seekId) {
    const signal = c.endSignal;
    if (!assignment || signal?.assignment !== assignment || signal.seekId !== seekId
        || !ownsEndSignal(c, signal) || !hasAttachmentMetadata(c) || !video.ended || !sameEndpoint(mediaPos(), signal.edge, RESTORE_EPSILON)) return false;
    signal.confirmed = true;
    signal.assignment = null;
    return true;
  }

  function isCompletedEntry(c, entryId, entry) {
    return entry?.id === entryId && entry.status === 'complete' && entry.video_id === c.videoId
      && entry.media_url === '/media/' + entryId;
  }

  function filePlayback(entry) {
    return { entry_id: entry.id, kind: 'file', state: 'cached', ready: true,
      ext: entry.ext, height: entry.actual_height, variant: entry.variant, progress: 1, url_path: entry.media_url };
  }

  function probeCompletedEndpoint(c, signal) {
    const now = Date.now();
    if (signal.probing || now >= signal.deadline || now < (signal.nextProbeAt || 0) || !signal.entryId) return;
    signal.probing = true;
    signal.nextProbeAt = now + 1000;
    const entryId = signal.entryId;
    M.api('GET', '/api/entries/' + encodeURIComponent(entryId)).then(entry => {
      if (!ownsEndSignal(c, signal) || Date.now() >= signal.deadline) return;
      if (!isCompletedEntry(c, entryId, entry)) {
        signal.probing = false; // The file may still be in the process of finalizing.
        return;
      }
      const playback = filePlayback(entry);
      const url = L.mediaUrl(playback, M.origin, M.token);
      if (!url) { signal.probing = false; return; }
      const probe = document.createElement('video');
      probe.preload = 'metadata';
      const inspect = () => {
        if (!ownsEndSignal(c, signal) || Date.now() >= signal.deadline || probe.currentSrc !== url) return;
        const endpoint = nativeEndpoint(probe, RESTORE_EPSILON);
        if (endpoint == null) return;
        signal.copy = { playback, endpoint };
        cancel();
        advanceEnd(c);
      };
      const events = ['loadedmetadata', 'durationchange', 'progress', 'canplay'];
      const cancel = () => {
        signal.cancelProbe = null;
        signal.probing = false;
        for (const event of events) probe.removeEventListener(event, inspect);
        probe.removeEventListener('error', cancel);
        probe.removeAttribute('src');
        probe.load();
      };
      signal.cancelProbe = cancel;
      for (const event of events) probe.addEventListener(event, inspect);
      probe.addEventListener('error', cancel);
      probe.src = url;
    }).catch(() => { if (ownsEndSignal(c, signal)) signal.probing = false; });
  }

  function reopenAt(c, playback, target) {
    advanceSourceGeneration(c);
    detachSource(c);
    c.resumeDone = false;
    c.resumeTarget = target;
    c.resumeTargetExact = true;
    setSource(c, { playback });
    restartWatchPoll(c);
  }

  function advanceEnd(c) {
    const signal = c.endSignal;
    if (!signal) return;
    if (!ownsEndSignal(c, signal) || c.terminal) {
      clearEndSignal(c);
      return;
    }
    // The element may have recovered without moving its clock yet. Do not
    // replace a playing attachment on the strength of an earlier ended event.
    if (hasAttachmentMetadata(c) && (!video.ended || !sameEndpoint(mediaPos(), signal.edge, RESTORE_EPSILON))) {
      clearEndSignal(c); return;
    }
    // The EOF watchdog must not preempt the existing manual readiness, native
    // settlement, or rollback deadlines. Advance those before checking EOF.
    const seek = c.manualSeek;
    if (seek) {
      const deadline = seek.assignedAt === undefined ? seek.deadline : seek.assignedAt + SEEK_SETTLE_MS;
      signal.deadline = Math.max(signal.deadline, deadline, seek.statusUntil ?? 0);
    }
    if (c.exactResume) signal.deadline = Math.max(signal.deadline, c.exactResume.deadline);
    const failed = seekPlaybackFailed(c);
    const settled = signal.confirmed && !seek && !c.exactResume && c.resumeDone && !c.resumeFromFallback
      && c.unconfirmedSeek === undefined && !video.seeking;
    const now = Date.now();
    if (failed || now >= signal.deadline) {
      const pendingResume = !failed && !signal.confirmed && !seek && !c.exactResume && !c.resumeDone
          && !c.attachedFinalFile && !c.win?.complete ? requestedResumePosition(c) : null;
      if (pendingResume != null && pendingResume > signal.edge) {
        if (c.kind === 'hls' && !c.win) {
          recoveryFailed(c, `The stream did not reach your saved position (${L.fmtClock(pendingResume)}). Retry to reopen the video.`, pendingResume);
        } else {
          clearEndSignal(c); // Other growing attachments can still reach the requested resume point.
        }
      } else {
        const eofRetryEntry = settled && c.kind === 'hls' && !c.win ? signal.entryId : undefined;
        recoveryFailed(c, 'Could not verify the end of playback. Retry to reopen the video.', undefined, eofRetryEntry);
      }
      return;
    }
    if (signal.wakeAt !== signal.deadline) {
      clearTimeout(signal.timer);
      signal.wakeAt = signal.deadline;
      signal.timer = setTimeout(() => {
        if (c !== cur || c.endSignal !== signal) return;
        signal.wakeAt = null;
        if (ownsEndSignal(c, signal)) updateControls();
        else clearEndSignal(c);
      }, signal.deadline - now);
    }
    if (!settled) return;
    if (!hasAttachmentMetadata(c) || video.readyState < 2 || !sameEndpoint(nativeEndpoint(video), video.currentTime)) return;
    if (!c.win && !c.attachedFinalFile) {
      if (!signal.copy) { probeCompletedEndpoint(c, signal); return; }
      const { playback, endpoint: copyEnd } = signal.copy;
      if (copyEnd > signal.edge) {
        c.verifiedDuration = copyEnd;
        const edge = signal.edge; // Never clamp to metadata or apply the saved-resume end reset.
        beginExactResume(c, edge, SEEK_SETTLE_MS, { copyEnd });
        reopenAt(c, playback, edge);
        return;
      }
      if (!sameEndpoint(copyEnd, signal.edge, RESTORE_EPSILON)) return;
    }
    // Compatibility jobs have immutable, job-specific playlist URLs. Still
    // require the attached native timeline to reach the final owned extent.
    if (c.win && (!ownsAttachedWindow(c) || !c.status.playback.ready || !c.win.complete || !sameEndpoint(c.win.until, signal.edge))) return;
    if (signal.copy) c.verifiedDuration = signal.copy.endpoint;
    if (report(signal)) clearEndSignal(c);
  }
  function startReporter() { if (!reportTimer) reportTimer = setInterval(() => report(), 5000); }
  function stopReporter() { clearInterval(reportTimer); reportTimer = null; }

  onVideo('play', () => {
    if (!ownsAttachment(cur, cur?.attachment)) return;
    if (cur?.exactResume || cur?.recoveryError) { video.pause(); return; }
    if (cur) {
      cur.needsClick = false;
      // A pause is not a decoder stall. Start a fresh progress window before
      // updateControls can inspect the clock, rather than waiting for `playing`.
      cur.lastProgressAt = Date.now();
      cur.lastProgressPosition = video.currentTime || 0;
      cur.stallReported = false;
    }
    startReporter(); updateControls(); updateOverlay();
  });
  onVideo('playing', () => {
    const c = cur;
    if (!hasAttachmentMetadata(c) || video.paused || c.exactResume || c.recoveryError) return;
    c.started = true;
    if (c.resumeDone && !c.resumeFromFallback && !c.manualSeek) releaseTerminalLatch(c);
    if (!c.awaitingFrame) c.buffering = false;
    c.mediaError = null;
    c.lastProgressAt = Date.now(); c.stallReported = false;
    report();
    logPlaybackState(c, 'playing');
    startReporter(); updateControls(); updateOverlay();
  });
  onVideo('pause', () => { if (video.paused) { stopReporter(); report(); updateControls(); updateOverlay(); } });

  onVideo('ended', () => {
    const c = cur;
    if (!hasAttachmentMetadata(c) || !video.ended || c.terminal || c.recoveryError) return;
    c.buffering = false;
    stopReporter();
    // If EOF precedes seeked, hold it for that exact assignment, not just
    // whichever seek or resume happens to finish next.
    const seek = c.manualSeek;
    const assignment = seek ? seek.assignment : c.exactResume ? null : c.resumePending;
    const confirmed = !seek && !assignment && !c.exactResume && c.resumeDone && !c.resumeFromFallback
      && c.unconfirmedSeek === undefined && !video.seeking && !seekPlaybackFailed(c);
    c.endSignal ??= { attachment: c.attachment, entryId: c.playbackEntry,
      edge: mediaPos(), assignment, seekId: seek?.id, confirmed, deadline: Date.now() + EOF_WAIT_MS };
    updateControls();
    updateOverlay();
  });

  onVideo('seeking', () => {
    const assignment = cur?.manualSeek?.assignment || cur?.resumePending;
    if (ownsPositionAssignment(cur, assignment) && hasAttachmentMetadata(cur) && video.seeking) assignment.seeking = true;
  });
  onVideo('seeked', () => {
    const c = cur;
    const assignment = c?.manualSeek?.assignment || c?.resumePending;
    if (assignment?.seeking && ownsPositionAssignment(c, assignment) && hasAttachmentMetadata(c) && !video.seeking) assignment.seeked = true;
    // Resolve the seek/rollback and any held EOF before attempting progress ingest.
    updateControls();
    if (c === cur && c?.resumeDone && !c.resumeFromFallback && !c.manualSeek && !c.exactResume
        && c.unconfirmedSeek === undefined && !seekPlaybackFailed(c)) releaseTerminalLatch(c);
    report();
    updateOverlay();
  });
  onVideo('waiting', () => { if (cur && cur.sourceSet) { cur.buffering = true; updateOverlay(); } });
  onVideo('canplay', () => { if (cur) { if (!cur.awaitingFrame) cur.buffering = false; updateControls(); updateOverlay(); } });
  onVideo('timeupdate', updateControls);
  onVideo('durationchange', updateControls);
  onVideo('volumechange', updateControls);
  onVideo('loadedmetadata', () => {
    root.classList.toggle('portrait', video.videoHeight>video.videoWidth);
    video.playbackRate = prefs.speed;
    maybeResume();
    updateControls();
  });
  onVideo('error', () => {
    const c = cur;
    if (!ownsAttachment(c, c?.attachment) || !video.error) return;
    const err = video.error;
    const code = err.code;
    logPlaybackState(c,'error');
    if(c.kind==='file' && (code===3||code===4) && !c.recoveryError && c.exactResume?.copyEnd == null && !c.localAttempted && c.playbackEntry){
      recoverFileSeek(c, true);
      return;
    }
    c.mediaError = c.kind === 'hls' && !c.hlsOk
      ? L.failureView('engine_unsupported')
      : L.failureView('media_error');
    logFailureDetail(c, 'media_element', c.mediaError, 'media error ' + code + ' ' + (err && err.message || ''));
    c.buffering = false;
    updateOverlay();
  });
  window.addEventListener('pagehide', () => report());

  /** Breadcrumb for a failure the player replaces with a generic message: category plus redacted, bounded detail. */
  function logFailureDetail(c, source, failure, detail) {
    if (!c) return;
    const text = L.redactDetail(detail, 300);
    const key = source + '|' + (failure && failure.reason) + '|' + text;
    if (c.loggedFailure === key) return;
    c.loggedFailure = key;
    M.api('POST', '/api/logs', { event: 'ui.playback.error', message: JSON.stringify({ video_id: c.videoId, failure: source, reason: failure && failure.reason, detail: text, version: M.boot?.version }) }).catch(() => {});
  }

  function logManualSeek(c, seek, outcome, reason) {
    logPlaybackState(c, 'seek', reason, {
      seek_id: seek.id, seek_outcome: outcome, seek_target: seek.target, seek_media_target: seek.assignment?.mediaTarget ?? null,
    });
  }
  function logPlaybackState(c,event,reason,extra) {
    const entry=c.detail?.entries?.find(e=>e.id===c.playbackEntry);
    const fields={video_id:c.videoId,entry_id:c.playbackEntry,container:entry?.ext,kind:c.kind,source_instance:c.sourceInstance,
      window_offset:c.win?c.win.offset:0,original_time:()=>mediaPos(),local_compatibility:!!c.localEntry,reason,version:M.boot?.version,
      resume_target:c.resumeTarget,resume_pending:c.resumePending?.target,resume_done:c.resumeDone};
    const sample=L.playbackStallSample(video,fields);
    M.api('POST','/api/logs',{event:'ui.playback.'+event,message:JSON.stringify(Object.assign(sample, extra))}).catch(()=>{});
  }
  for(const event of ['play','pause','loadstart','loadedmetadata','waiting','stalled','seeking','seeked','canplay','ratechange'])onVideo(event,()=>{
    const c=cur;if(!c?.sourceSet)return;
    c.stateEvents=c.stateEvents||{};
    if(Date.now()-(c.stateEvents[event]||0)<1000)return;
    c.stateEvents[event]=Date.now();logPlaybackState(c,'state',event);
  });

  // Prepares (or reuses) a local window near `target` (original seconds; default: the
  // resume position). The window is attached by applyStatus once the backend reports it ready.
  // Each prepare carries this page's token and a counter so the backend can refuse one that
  // is handled after a newer one (it would otherwise hand back, and act on, a stale session).
  const prepareClient=Date.now().toString(36)+Math.random().toString(36).slice(2,8);
  let prepareSeq=0;
  async function prepareLocalPlayback(c,entryId,target,keepSeek,exact = isCapturedResume(c)) {
    if (keepSeek) {
      resetSeekAssignment(keepSeek);
      keepSeek.preparing = true;
      keepSeek.ownsWindow = true;
    }
    const seq=++prepareSeq;
    const selection=advanceSourceGeneration(c);
    c.localAttempted=true;c.localEntry=entryId;
    c.localPreparing = true;
    c.acceptedWindow = null;
    c.windowMismatchSince = null;
    c.windowOwnershipLost = false;
    c.metadataPollAttempts = 0;
    clearTimeout(c.seekTimer);c.seekTarget=null;
    const attached=c.sourceSet&&!!video.currentSrc;
    // Null means the saved position is not known to the UI yet. Let the backend choose it.
    const position = target !== undefined ? target : exact ? confirmedPosition(c) : requestedResumePosition(c);
    const rollback = keepSeek ? confirmedPosition(c) : undefined;
    if (exact && !keepSeek && position != null && !c.exactResume) beginExactResume(c, position, SEEK_WAIT_MS);
    if(attached&&!video.ended&&!c.exactResume)c.playIntent=!video.paused;
    c.resumeTarget=keepSeek ? null : position;
    c.resumeTargetExact = !keepSeek && exact;
    detachSource(c,keepSeek);
    if (keepSeek) c.unconfirmedSeek = rollback;
    c.win=null;c.mediaError=null;c.error=null;c.resumeDone=false;
    c.awaitingFrame=true;c.buffering=true;
    c.status=Object.assign({},c.status,{playback:{local:true,state:'resolving',ready:false}});updateOverlay();
    cancelWatchPoll(c);
    try {
      await awaitLocalStop(entryId);
      if(c!==cur||c.sourceGeneration!==selection)return;
      const query = 'client=' + prepareClient + '&seq=' + seq + (position == null ? '' : '&position=' + encodeURIComponent(Math.max(0, Math.floor(position * 1000) / 1000)));
      const playback = await M.api('POST', '/api/entries/' + encodeURIComponent(entryId) + '/playback?' + query, {});
      if(c!==cur||c.sourceGeneration!==selection){stopLocalPlayback(entryId,playback.generation);return;}
      c.localPreparing = false;
      c.acceptedWindow = { entryId, job: playback.job_id, generation: playback.generation };
      c.localGeneration=playback.generation;
      applyStatus(c, { playback });
      if (c.sourceGeneration === selection) pollKick(c);
    } catch (error) {
      if (c === cur && c.sourceGeneration === selection) {
        c.localPreparing = false;
        c.windowOwnershipLost = true;
        c.error = L.failureView('media_error');
        logFailureDetail(c, 'local_prepare', c.error, M.errText(error));
        updateOverlay();
        restartWatchPoll(c);
      }
    }
  }

  /* ------------------------------------------------------------------ resume */

  function clearExactResume(c) {
    clearTimeout(c.exactResume?.timer);
    c.exactResume = null;
  }

  function beginExactResume(c, target, wait = SEEK_SETTLE_MS, { copyEnd, eofRetryEntry } = {}) {
    clearExactResume(c);
    const exact = c.exactResume = { target, copyEnd, eofRetryEntry, deadline: Date.now() + wait };
    const expire = () => {
      if (c !== cur || c.exactResume !== exact) return;
      const remaining = exact.deadline - Date.now();
      if (remaining > 0) exact.timer = setTimeout(expire, remaining);
      else updateControls();
    };
    exact.timer = setTimeout(expire, wait);
  }

  function isCapturedResume(c) {
    return !!c.exactResume || c.unconfirmedSeek != null || (c.resumeDone && !c.resumeFromFallback) || !!c.resumeTargetExact;
  }

  function requestedResumePosition(c, target = c.exactResume?.target ?? c.unconfirmedSeek ?? c.resumeTarget,
    exact = !!c.exactResume || c.unconfirmedSeek != null || !!c.resumeTargetExact) {
    if (target != null) {
      // A replacement's native extent is not the bound of the original request.
      const original = L.effectiveDuration({ duration_seconds: c.declaredDuration }, c.detail?.meta, c.verifiedDuration);
      return Math.max(0, exact || !original ? target : Math.min(target, original));
    }
    if (c.detail) {
      const saved = c.detail.position_seconds;
      const duration = originalDuration(c);
      // A saved point beyond this timeline isn't the usual near-end restart.
      return L.resumePosition(saved, saved > duration ? 0 : duration);
    }
    return c.detailFailed ? c.backendResumeTarget ?? 0 : null;
  }

  function maybeResume() {
    const c = cur;
    if (!c || c.manualSeek) return;
    if (c.resumeFromFallback && c.detail) {
      c.resumeFromFallback = false;
      c.resumeDone = false;
      c.resumePending = null;
    }
    if (c.resumeDone) return;
    const exact = c.exactResume;
    if (exact && (Date.now() >= exact.deadline || seekPlaybackFailed(c))) {
      recoveryFailed(c, 'Could not restore the previous playback position. Retry to reopen the video.');
      return;
    }
    if (!hasAttachmentMetadata(c) || seekPlaybackFailed(c) || (c.win && !ownsAttachedWindow(c))) return;
    let target = exact?.target ?? c.unconfirmedSeek ?? c.resumeTarget;
    if (target == null && !c.detail && !c.detailFailed) return;
    if (exact?.copyEnd != null && (!sameEndpoint(nativeEndpoint(video, RESTORE_EPSILON), exact.copyEnd, RESTORE_EPSILON) || !(video.duration > exact.target))) return;
    if (exact?.eofRetryEntry && c.attachedFinalFile && c.playbackEntry === exact.eofRetryEntry) {
      const endpoint = nativeEndpoint(video, RESTORE_EPSILON);
      if (endpoint == null) return;
      // Range verification allows rounding; the duration must match exactly.
      if (endpoint === target) target = 0;
    }
    const pos = requestedResumePosition(c, target);
    const completedWindow = c.win?.complete && ownsAttachedWindow(c);
    const nativeEnd = completedWindow ? nativeEndpoint(video) : null;
    const completedEnd = completedWindow
      ? Math.min(c.win.until, nativeEnd == null ? Infinity : L.toOriginal(c.win, nativeEnd)) : finalFileDuration(c);
    // An attachment that is still growing may yet cover the forward target.
    // A completed short one cannot: retry the owned local window or show Retry,
    // rather than waiting forever or clamping the requested point to EOF.
    if (Number.isFinite(completedEnd) && pos > completedEnd) {
      if (completedWindow && c.localEntry && c.localEntry === c.playbackEntry && L.mayRestartLocal(c)) {
        c.localRestarts = (c.localRestarts || 0) + 1;
        prepareLocalPlayback(c, c.localEntry, pos, undefined, true);
      } else {
        recoveryFailed(c, 'The completed copy does not reach the requested playback position. Retry to reopen the video.', pos);
      }
      return;
    }
    if (c.win && c.localEntry && pos + 0.001 < c.win.offset) {
      if (L.mayRestartLocal(c)) {
        c.localRestarts = (c.localRestarts || 0) + 1;
        prepareLocalPlayback(c, c.localEntry, pos, undefined, true);
      }
      return;
    }
    const windowPos = L.toWindow(c.win, pos);
    const pending = c.resumePending;
    // Even a resume to zero is a seek if native playback chose a live edge.
    // Exact rollback/recovery must not accept a nearby rounded/clamped frame.
    const assignment = pending?.target === pos ? pending : positionAssignment(c, windowPos);
    const nearInitialStart = !exact && !pending && target == null && pos === 0 && video.readyState >= 2
      && !video.seeking && !video.ended && Math.abs(mediaPos() - pos) < 1;
    if (nearInitialStart || positionSettled(c, assignment)) {
      // Even seeked at the exact clock is not a restored frame at a provisional
      // EOF. A rollback must never confirm the event or advance the queue.
      if (exact && (video.ended || (Number.isFinite(video.duration) && !(video.currentTime < video.duration)))) return;
      const fallback = target == null && !c.detail;
      if (!exact && assignment === pending && !fallback) confirmEndAssignment(c, pending);
      c.resumeFromFallback = fallback;
      c.resumeDone = true;
      c.resumePending = null;
      c.unconfirmedSeek = undefined;
      clearExactResume(c);
      releaseTerminalLatch(c);
      if (exact) startPlayback(c);
      if (c.resumeFromFallback) pollKick(c);
      if (pos > 0 && !exact) notice('Resumed at ' + L.fmtClock(pos));
      return;
    }
    if (video.seeking || (pending && Date.now() - pending.at < 3000)) return;
    if (c.win && !(c.win.until >= pos)) return;
    if (L.manualSeekReadiness(video, windowPos).reason) return;
    c.resumePending = { ...positionAssignment(c, windowPos), target: pos, at: Date.now() };
    if (exact) c.resumePending.tolerance = Math.min(RESTORE_EPSILON, c.resumePending.tolerance);
    try { assignPosition(c.resumePending); } catch (_) { c.resumePending = null; }
  }

  /* ------------------------------------------------------------------ source + status */

  let hlsLoad = null;
  /** Loads the vendored hls.js on demand when selected. */
  function loadHlsJs() {
    if (window.Hls) return Promise.resolve(window.Hls);
    if (!hlsLoad) {
      hlsLoad = new Promise((resolve, reject) => {
        const s = document.createElement('script');
        s.src = '/ui/hls.min.js';
        s.onload = () => (window.Hls ? resolve(window.Hls) : reject(new Error('hls.js did not initialise')));
        s.onerror = () => { hlsLoad = null; reject(new Error('could not load hls.js')); };
        document.head.append(s);
      });
    }
    return hlsLoad;
  }
  function ownsAttachment(c, attachment) {
    return !!attachment && c === cur && c.sourceSet && c.attachment === attachment && !attachment.retired
      && attachment.media === video;
  }

  function retirePlayer(c) {
    const old = video, attachment = c.attachment;
    if (!attachment) return;
    attachment.retired = true;
    c.attachment = null;
    c.pipPending = null;
    c.pipSessionStarted = false;
    clearTimeout(attachment.fileRecovery);
    c.sourceInstance = null;
    stopReporter();
    // Native events have no resource identity. Replace the event target before
    // destroying MSE or reloading, even when the new resource uses the same URL.
    if (inPip()) exitPip();
    video = playerVideo();
    Object.assign(video, { volume: old.volume, muted: old.muted, loop: old.loop, playbackRate: prefs.speed });
    for (const [event, handler] of mediaHandlers) bindMediaEvent(video, event, handler);
    old.replaceWith(video);
    old.pause();
    if (attachment.engine) { try { attachment.engine.destroy(); } catch (_) { /* already detached */ } }
    old.removeAttribute('src');
    old.load();
  }

  function setEngine(c, name) {
    c.engine = name;
    setAttr(player, 'data-engine', name || null);
    setText(notes.engine, '');
  }

  function startPlayback(c) {
    const attachment = c.attachment;
    if (!ownsAttachment(c, attachment) || c.loadingEngine || c.windowOwnershipLost) return;
    const media = attachment.media;
    if (c.playIntent === false || c.exactResume || c.recoveryError) { media.pause(); return; }
    const p = media.play();
    if (p && p.catch) p.catch(error => {
      if (!ownsAttachment(c, attachment) || c.windowOwnershipLost) return;
      logPlaybackState(c, 'state', 'play-rejected:' + (error?.name || 'unknown'));
      c.needsClick = true; updateOverlay();
    });
  }

  function setSource(c, st) {
    const pb = st.playback;
    const ext = pb.ext || c.detail?.entries?.find(e => e.id === pb.entry_id)?.ext;
    if (pb.kind === 'file' && ['mkv','webm'].includes(ext) && !c.localAttempted && c.exactResume?.copyEnd == null) {
      c.playbackEntry = pb.entry_id;
      const seek = c.manualSeek;
      if (seek) { seek.preparing = true; seek.ownsWindow = true; }
      prepareLocalPlayback(c, pb.entry_id, seek?.target, seek);
      return;
    }
    const url = L.mediaUrl(pb, M.origin, M.token);
    if (!url) return;
    c.attachedPlayback = { ...pb };
    c.kind = pb.kind;
    c.attachedFinalFile = pb.kind === 'file' && pb.state === 'cached'
      && !!pb.entry_id && pb.url_path === '/media/' + pb.entry_id;
    rememberDuration(c, pb);
    c.lastProgressPosition=video.currentTime||0;c.lastProgressAt=Date.now();c.stallReported=false;
    const attachment = c.attachment = { media: video, url, openedAt: Date.now(), window: pb.local ? c.acceptedWindow : null };
    c.sourceInstance = String(++attachmentSequence);
    c.stateEvents = {};
    c.sourceSet = true;
    c.playbackEntry = pb.entry_id;
    sourceChoice.value=pb.entry_id||'';
    if(pb.local){
      c.localEntry=pb.entry_id;c.localAttempted=true;c.localGeneration=pb.generation;
      c.win={offset:pb.offset_seconds||0,until:pb.prepared_until,complete:!!pb.window_complete};
      // Attaching is not playing: keep the loading feedback until a frame is decoded.
      c.awaitingFrame=true;c.buffering=true;updateOverlay();
    } else {c.win=null;c.awaitingFrame=false;}
    c.seekTarget=null;
    c.playbackHeight = pb.height;
    video.defaultPlaybackRate = prefs.speed;
    if (pb.kind !== 'hls') { setEngine(c, 'file'); attachment.nativeSrc = url; video.src = url; startPlayback(c); return; }
    // The test opt-in must select hls.js even on browsers with built-in HLS.
    const forceHlsJs = M.isMock && M.mockHlsJs;
    const native = !!video.canPlayType?.('application/vnd.apple.mpegurl');
    if (!forceHlsJs && (native || M.isMock)) {
      c.hlsOk = true;
      setEngine(c, M.isMock && !native ? 'mock' : 'native HLS');
      attachment.nativeSrc = url; video.src = url; startPlayback(c); return;
    }
    // No native HLS (or the mock explicitly requested hls.js): load it on demand.
    c.hlsOk = false;
    c.loadingEngine = true;
    updateOverlay();
    loadHlsJs().then(Hls => {
      if (!ownsAttachment(c, attachment) || c.windowOwnershipLost) return;
      attachment.Hls = Hls;
      attachHlsIfReady(c);
    }).catch(error => hlsInitFailed(c, attachment, error));
  }

  let attachmentSequence = 0;
  function hlsInitFailed(c, attachment, error) {
    if (!ownsAttachment(c, attachment) || c.windowOwnershipLost) return;
    c.loadingEngine = false;
    c.mediaError = L.failureView('engine_unsupported');
    logFailureDetail(c, 'engine', c.mediaError, M.errText(error));
    updateOverlay();
  }

  function attachHlsIfReady(c) {
    const attachment = c.attachment, Hls = attachment?.Hls;
    if (!Hls || !ownsAttachment(c, attachment) || c.windowOwnershipLost || c.error || c.recoveryError) return;
    // Loading the script isn't permission to attach. After any observed
    // mismatch, wait for a ready response for this accepted job/generation.
    if (attachment.window && (!ownsAttachedWindow(c) || !c.status.playback?.ready)) return;
    delete attachment.Hls;
    try {
      if (!Hls.isSupported()) throw new Error('this browser supports neither native HLS nor Media Source');
      const engine = attachment.engine = new Hls({ startPosition: 0, maxBufferLength: 30, maxMaxBufferLength: 60, backBufferLength: 30, lowLatencyMode: false, enableWorker: false });
      const media = attachment.media;
      const ownsEngine = () => ownsAttachment(c, attachment) && attachment.engine === engine && !c.windowOwnershipLost;
      engine.on(Hls.Events.MEDIA_ATTACHED, (_e, data) => {
        if (!ownsEngine() || data?.media !== media || engine.media !== media) return;
        attachment.mediaSource = data.mediaSource;
        attachment.nativeSrc = media.querySelector('source')?.src || media.src;
        updateControls();
      });
      // hls.js registers its buffer controller before our listeners; its
      // MEDIA_DETACHING handler can reset currentTime before our listener runs.
      // Intercept dispatch on this engine, before any controller sees the event.
      const trigger = engine.trigger;
      engine.trigger = function (event, ...args) {
        if (event === Hls.Events.MEDIA_DETACHING) beforeHlsDetach();
        return trigger.call(this, event, ...args);
      };
      function beforeHlsDetach() {
        if (!ownsAttachment(c, attachment) || attachment.engine !== engine) return;
        // hls.js can detach/reattach the same DOM node in recoverMediaError().
        // Do not let that internal replacement inherit native evidence. Stop
        // this instance after its synchronous detach finishes; Retry gets a
        // new player element and a new engine.
        const position = c.exactResume?.target ?? confirmedPosition(c);
        attachment.retired = true;
        clearEndSignal(c);
        c.resumePending = null;
        Promise.resolve().then(() => {
          if (c !== cur || c.attachment !== attachment) return;
          finishSeek(c, 'ignored', 'playback_error', 'Cannot seek because playback failed.');
          recoveryFailed(c, 'The video engine detached. Retry to reopen the video.', position);
          c.sourceSet = false;
          retirePlayer(c);
          updateControls();
        });
      }
      engine.on(Hls.Events.ERROR, (_e, data) => {
        if (!ownsEngine() || !data?.fatal) return;
        c.mediaError = L.failureView('media_error');
        logFailureDetail(c, 'hls', c.mediaError, [data.type, data.details].filter(Boolean).join(' '));
        c.buffering = false;
        updateOverlay();
      });
      c.hlsOk = true;
      c.loadingEngine = false;
      setEngine(c, 'hls.js');
      engine.loadSource(attachment.url);
      engine.attachMedia(media);
      startPlayback(c);
    } catch (error) { hlsInitFailed(c, attachment, error); }
  }

  function ownsWindowStatus(c, pb) {
    if (c.localPreparing || c.windowOwnershipLost) return false;
    if (!c.acceptedWindow) return !pb?.local;
    return pb?.local && pb.entry_id === c.acceptedWindow.entryId
      && pb.job_id != null && pb.generation != null && pb.job_id === c.acceptedWindow.job && pb.generation === c.acceptedWindow.generation;
  }

  function ownsAttachedWindow(c) {
    return c.windowMismatchSince == null && ownsAttachment(c, c.attachment) && c.attachment.window === c.acceptedWindow
      && !!c.acceptedWindow && ownsWindowStatus(c, c.status?.playback);
  }

  function applyStatus(c, st) {
    if (c !== cur || !st || !ownsWindowStatus(c, st.playback)) return;
    c.status = st;
    rememberDuration(c, st.playback);
    if (st.completion_policy) c.completionPolicy = st.completion_policy;
    const failure = L.playbackFailure(st);
    if (failure) {
      c.error = failure;
      if (c.sourceSet) video.pause();
      logFailureDetail(c, st.playback.local ? 'local_status' : 'status', failure, st.playback.error || st.playback.phase);
    } else {
      c.error = null;
      const pb = { ...st.playback };
      if(pb.local && c.win && ownsAttachedWindow(c)){          // keep the attached window's extent current
        c.win.until=pb.prepared_until;c.win.complete=!!pb.window_complete;c.localGeneration=pb.generation;
      }
      if(pb.local && !c.sourceSet && pb.state!=='error'){
        const seek = c.manualSeek;
        const backendTarget = Number.isFinite(pb.target_seconds) ? pb.target_seconds : null;
        const detailPosition = c.detail ? requestedResumePosition(c, null) : null;
        const saved = seek?.target ?? (c.exactResume || c.unconfirmedSeek != null || c.resumeTarget != null
          ? requestedResumePosition(c) : detailPosition ?? backendTarget);
        // A backend-selected target is authoritative until saved detail is available.
        c.backendResumeTarget = backendTarget;
        if (saved == null) pb.ready = false;
        else if(!L.localFits(pb,saved) && pb.entry_id && L.mayRestartLocal(c)){
          c.localRestarts=(c.localRestarts||0)+1;
          // The backend prepared another window (for example from the saved position of an
          // earlier session): ask for one that covers where this session resumes.
          if (seek) { seek.ownsWindow = true; seek.preparing = true; }
          c.localRestarting=true;prepareLocalPlayback(c,pb.entry_id,saved,seek || undefined).finally(()=>{c.localRestarting=false;});return;
        }
        if(pb.ready && !L.localReady(pb,saved))pb.ready=false;
      }
      if (pb.state === 'none') {
        c.noneSince = c.noneSince || Date.now();
        if (Date.now() - c.noneSince > 6000) c.error = L.failureView('start_stalled');
      } else c.noneSince = 0;
      if (!c.error && !c.sourceSet && L.startStalled(c.beganAt, Date.now(), st)) c.error = L.failureView('start_stalled');
      if (pb.ready && !c.sourceSet && !c.recoveryError) setSource(c, { playback: pb });
      else attachHlsIfReady(c);
    }
    updateOverlay();
    updateControls();
  }

  // These fields describe the video, not who owns its playback. In particular,
  // neither a foreign playback object nor its policy can reach applyStatus.
  function applyMetadataStatus(c, st, commentsRevision) {
    if (c !== cur || !st || (st.video_id != null && st.video_id !== c.videoId)) return;
    const prev = c.metadataStatus;
    const { meta_state, meta_error, comments_count, comments_revision, comments_loading } = st;
    if (commentsRevision !== c.commentsRevision && st.comments_failed && !comments_loading) {
      c.commentsStatusRecheck = true;
    }
    const comments_failed = commentsRevision === c.commentsRevision ? st.comments_failed : prev?.comments_failed;
    // A pre-mutation Watch response can still update unrelated metadata, but
    // it must not replace the cursor flag returned by successful pagination.
    const has_more_comments = (commentsRevision === c.commentsRevision ? st.has_more_comments : null) ?? prev?.has_more_comments;
    c.metadataStatus = { meta_state, meta_error, comments_count, comments_revision, comments_loading, comments_failed, has_more_comments };
    if (!c.commentsBusy && has_more_comments != null) setHidden(W.commentsMore, !has_more_comments || c.commentsRetryReason === 'pagination_unconfirmed');
    renderMetaState(c);
    if (comments_failed && !prev?.comments_failed && !c.commentsBusy && !c.commentsRetryAction) {
      commentFailure(c, 'refresh', { reason: 'background_fetch' });
    }
    if (!comments_failed && prev?.comments_failed && c.commentsRetryReason === 'background_fetch') {
      c.commentsRetryAction = c.commentsRetryReason = null;
      setText(W.commentsMsg, '');
      setHidden(W.commentsRetry, true);
    }
    if (prev?.comments_loading !== comments_loading || prev?.meta_state !== meta_state) renderComments(c);
    if (meta_state === 'ready' && (prev?.meta_state !== 'ready' || prev.comments_count !== comments_count
        || prev.comments_loading && !comments_loading)) fetchDetail(c);
    else if (pendingCommentsDetail(c) && !c.detailRequest && Date.now() - c.detailAt >= DETAIL_RETRY_MS) fetchDetail(c);
  }

  function pendingCommentsDetail(c) {
    return c.metadataStatus?.comments_revision !== c.appliedCommentsRevision
      || (c.commentsRevision || 0) !== (c.appliedCommentsMutation || 0);
  }
  const DETAIL_RETRY_MS = 3000;
  const METADATA_POLL_LIMIT = 6;
  function needsMetadataPoll(c) {
    const st = c.metadataStatus;
    return (c.metadataPollAttempts || 0) < METADATA_POLL_LIMIT
      && (!(st?.meta_state === 'ready' || st?.meta_state === 'error') || st.comments_loading);
  }

  function loseWindowOwnership(c) {
    c.windowOwnershipLost = true;
    c.loadingEngine = false;
    if (c.attachment) delete c.attachment.Hls;
    c.error = L.failureView('media_error');
    if (c.sourceSet) video.pause();
    updateOverlay();
  }

  function cancelWatchPoll(c) {
    clearTimeout(c.pollTimer);
    c.pollTimer = null;
    c.statusRead?.abort();
    c.statusRead = null;
  }

  // The service waits up to 1250ms for playable media. A stalled status read
  // must not strand the player behind that request. Only retry GETs.
  async function readWatchStatus(c, wait) {
    const path = '/api/watch/' + c.videoId;
    if (!wait || typeof AbortController === 'undefined') return M.api('GET', path);
    const controller = new AbortController();
    c.statusRead = controller;
    const timeout = setTimeout(() => controller.abort(), c.readTimeouts ? 4500 : 1800);
    try {
      const status = await M.api('GET', path + '?wait=1', undefined, {signal: controller.signal, priority:'high'});
      if (!status?.playback) throw new Error('Missing playback status');
      c.readTimeouts = 0;
      return status;
    } catch (e) {
      if (controller.signal.aborted && c.statusRead === controller) c.readTimeouts = (c.readTimeouts || 0) + 1;
      throw e;
    } finally {
      clearTimeout(timeout);
      if (c.statusRead === controller) c.statusRead = null;
    }
  }

  function waitingForStream(c) {
    const pb = c.status?.playback;
    return !M.isMock && !c.sourceSet && !c.localEntry && !c.windowOwnershipLost &&
      pb?.kind === 'hls' && !pb.local && !pb.ready && !c.error &&
      ['resolving', 'starting', 'caching'].includes(pb.phase);
  }
  function pollLoop(c) {
    if (c !== cur) return;
    cancelWatchPoll(c);
    const selection = c.sourceGeneration || 0;
    const wait = waitingForStream(c);
    const fastPoll = wait && c.pollDelayMs !== 2000;
    // Register the first readiness request immediately. Later reads retain
    // a short delay, including when connected to an older service.
    const firstRead = fastPoll && !c.waitStarted;
    if (firstRead) c.waitStarted = true;
    const timer = c.pollTimer = setTimeout(async () => {
      const current = () => c === cur && !c.localPreparing && (c.sourceGeneration || 0) === selection && c.pollTimer === timer;
      if (!current()) return;
      const active = c.detail?.entries?.some(L.isActiveEntry);
      if ((active || !c.detail || c.resumeFromFallback || pendingCommentsDetail(c)) && Date.now() - c.detailAt >= DETAIL_RETRY_MS
          && c.detailRequest?.selection !== selection) fetchDetail(c);
      const metadataOnly = c.windowOwnershipLost;
      if (c.commentsStatusRecheck || !metadataOnly || needsMetadataPoll(c)) {
        if (metadataOnly) c.metadataPollAttempts = (c.metadataPollAttempts || 0) + 1; // count attempts, not successes
        try {
          const commentsRevision = c.commentsRevision;
          const st = await readWatchStatus(c, wait);
          if (!current()) return;
          if ((c.commentsStatusRecheck || c.commentsStatusUnresolved) && (!st || typeof st.comments_failed !== 'boolean' ||
              (st.video_id != null && st.video_id !== c.videoId))) throw new Error('Invalid comments status');
          if (commentsRevision === c.commentsRevision) {
            c.commentsStatusRecheck = false;
            c.commentsStatusFailures = 0;
            c.commentsStatusUnresolved = false;
            if (c.commentsRetryAction === 'status') {
              c.commentsRetryAction = c.commentsRetryReason = null;
              setText(W.commentsMsg, '');
              setHidden(W.commentsRetry, true);
            }
          }
          applyMetadataStatus(c, st, commentsRevision);
          if (!metadataOnly) {
            let playback = st?.playback;
            if (c.localEntry) {
              try {
                playback = await M.api('GET', '/api/entries/' + encodeURIComponent(c.localEntry) + '/playback');
              } catch (e) {
                if (e.status !== 404 || !c.acceptedWindow) throw e;
                playback = null; // No window remains for this entry; use the ownership watchdog.
              }
            } else if (c.explicitPlayback) playback = c.explicitPlayback;
            if (!current()) return;
            if (!ownsWindowStatus(c, playback)) {
              c.windowMismatchSince ??= Date.now();
              c.pollDelayMs = 2000;
            } else {
              c.windowMismatchSince = null;
              // The per-entry lookup can recover owned playback even when Watch
              // describes a different attachment. It cannot validate that policy.
              const watchPlayback = st?.playback;
              const ownsPolicy = ownsWindowStatus(c, watchPlayback)
                && (!c.explicitPlayback || watchPlayback?.entry_id === c.explicitPlayback.entry_id);
              const status = { playback, completion_policy: ownsPolicy ? st?.completion_policy : undefined };
              applyStatus(c, status);
              if (!current()) return;
              c.pollDelayMs = L.pollDelay(status);
            }
          } else c.pollDelayMs = 2000;
        } catch (e) {
          if (!current()) return;
          if (c.commentsStatusRecheck) {
            c.commentsStatusFailures = (c.commentsStatusFailures || 0) + 1;
            if (c.commentsStatusFailures >= 3) {
              c.commentsStatusRecheck = false;
              c.commentsStatusUnresolved = true;
              if (!c.commentsRetryAction) commentFailure(c, 'status', { reason: 'status_unavailable' });
            }
          }
          c.pollDelayMs = wait && c.readTimeouts === 1 ? 80 : 2000;
        }
      }
      // A transport failure after a mismatch does not give ownership back.
      if (!metadataOnly && c.windowMismatchSince != null && Date.now() - c.windowMismatchSince >= 4000) loseWindowOwnership(c);
      if (needsWatchPoll(c)) pollLoop(c);
      else c.pollTimer = null;
    }, firstRead ? 0 : fastPoll ? 80 : (c.pollDelayMs || 700));
  }

  async function completedPlaybackForRetry(c, entryId) {
    let timer;
    try {
      const entry = await Promise.race([
        M.api('GET', '/api/entries/' + encodeURIComponent(entryId)),
        new Promise(resolve => { timer = setTimeout(resolve, 2000); }),
      ]);
      if (!isCompletedEntry(c, entryId, entry) || entry.streamable === false) return;
      const playback = filePlayback(entry);
      if (L.mediaUrl(playback, M.origin, M.token)) return playback;
    } catch (_) {
      // A lookup failure must not block the ordinary Watch reopen.
    } finally { clearTimeout(timer); }
  }

  async function startWatch(c) {
    const selection=c.sourceGeneration||0;
    const current = () => c === cur && (c.sourceGeneration || 0) === selection;
    const seq = ++prepareSeq;
    try {
      await pendingStops.waitVideo(c.videoId);
      if (!current()) return;
      const eofRetryEntry = c.exactResume?.eofRetryEntry;
      if (eofRetryEntry) {
        // Generic Watch may select a higher quality than the copy whose EOF we saw.
        const playback = await completedPlaybackForRetry(c, eofRetryEntry);
        if (!current()) return;
        if (playback) {
          c.openingWatch = false;
          c.explicitPlayback = playback;
          applyStatus(c, { playback });
          pollKick(c);
          return;
        }
      }
      const commentsRevision = c.commentsRevision;
      const st = await M.api('POST', '/api/watch/' + c.videoId + '?client=' + prepareClient + '&seq=' + seq, undefined, {priority:'high'});
      if (!current()) {
        if (st.playback?.local) stopLocalPlayback(st.playback.entry_id, st.playback.generation);
        return;
      }
      c.openingWatch = false;
      if (st.playback?.local) {
        const pb = st.playback;
        c.localEntry = pb.entry_id;
        c.localAttempted = true;
        c.localGeneration = pb.generation;
        c.acceptedWindow = { entryId: pb.entry_id, job: pb.job_id, generation: pb.generation };
      }
      applyMetadataStatus(c, st, commentsRevision);
      applyStatus(c, { playback: st.playback, completion_policy: st.completion_policy });
      // Overlap loading the player with stream resolution on non-native browsers.
      if (current() && waitingForStream(c) && !video.canPlayType?.('application/vnd.apple.mpegurl')) {
        loadHlsJs().catch(() => {}); // Attachment retries on demand.
      }
      if (current() && needsWatchPoll(c)) pollLoop(c);
    } catch (e) {
      if (!current()) return;
      c.openingWatch = false;
      c.windowOwnershipLost = true;
      c.error = L.failureView('unknown');
      logFailureDetail(c, 'status_poll', c.error, M.errText(e));
      updateOverlay();
      pollKick(c);
    }
  }

  function commentDiagnostic(event, fields = {}) {
    M.api('POST', '/api/logs', { event: 'ui.comments.' + event, message: JSON.stringify(fields) }).catch(() => {});
  }
  function commentFailure(c, action, error) {
    if (c.commentsRetryReason !== 'pagination_unconfirmed' || error?.reason === 'pagination_unconfirmed') {
      if (action === 'more' && c.manualCommentsRefreshFailure) {
        action = 'refresh';
        error = c.manualCommentsRefreshFailure;
      }
      c.commentsRetryAction = action;
      c.commentsRetryReason = error?.reason || null;
    }
    setText(W.commentsMsg, 'Comments could not load.');
    setHidden(W.commentsRetry, false);
    commentDiagnostic('failed', { action, reason: error?.reason || (error?.status === 0 ? 'transport' : error?.status >= 400 ? 'http_error' : 'invalid_response') });
  }
  const commentDelay = attempt => new Promise(resolve => setTimeout(resolve, 250 * 2 ** attempt));
  const retryableComments = error => !error?.status || error.status === 429 || error.status >= 500;

  async function fetchDetail(c, explicit = false) {
    const selection = c.sourceGeneration || 0;
    if (!explicit && c.commentsBusy && c.commentsMutationApplied) return false;
    const reconcileCursor = c.commentsRetryReason === 'pagination_unconfirmed' && !commentMutations.has(c.videoId);
    const request = c.detailRequest = {
      selection, commentsRevision: c.metadataStatus?.comments_revision,
      commentsMutation: c.commentsRevision || 0,
    };
    const current = () => c === cur && c.detailRequest === request && (c.sourceGeneration || 0) === selection;
    try {
      for (let attempt = 0; attempt < 3 && current(); attempt++) {
        commentDiagnostic('requested', { action: 'detail', attempt: attempt + 1 });
        let d;
        try {
          d = await M.api('GET', '/api/video/' + c.videoId);
          if (!d || typeof d !== 'object' || Array.isArray(d) ||
              d.video_id !== c.videoId || !Object.hasOwn(d, 'comments') ||
              (d.comments != null && (!Array.isArray(d.comments.comments) ||
                d.comments.comments.some(cm => !cm || typeof cm !== 'object' || Array.isArray(cm) || typeof cm.text !== 'string')))) {
            throw new Error('Invalid video detail');
          }
        } catch (error) {
          if (!current()) return false;
          c.detailAt = Date.now();
          c.detailFailed = !c.detail;
          if (c.detailFailed) maybeResume();
          if (attempt < 2 && retryableComments(error)) { await commentDelay(attempt); continue; }
          commentFailure(c, 'detail', error);
          maybeResume();
          return false;
        }
        if (!current()) return false;
        if (c.detail?.comments && d.comments == null) d.comments = c.detail.comments;
        c.detail = d;
        if (c.playbackEntry) {
          const native = c.tabMediaState;
          const complete = d.entries?.some((e) => e.id === c.playbackEntry && e.status === 'complete');
          if (complete) {
            (c.seenComplete || (c.seenComplete = new Set())).add(c.playbackEntry);
            c.goneEntries?.delete(c.playbackEntry);
          } else if ((native === 'missing' || native === 'failed') && Array.isArray(d.entries)
              && !d.entries.some((e) => e.id === c.playbackEntry) && c.seenComplete?.has(c.playbackEntry)) {
            // Only a copy this player saw finished can have been removed; one that never completed was never "gone".
            (c.goneEntries || (c.goneEntries = new Set())).add(c.playbackEntry);
          }
          if (c === cur) { updateKeepPoint(); updateControlsNote(c); }
        }
        const reconciled = reconcileCursor && typeof d.has_more_comments === 'boolean';
        if (reconciled) {
          unconfirmedPagination.delete(c.videoId);
          syncCommentMutationControls(c);
          c.commentsRevision++;
          request.commentsMutation = c.commentsRevision;
          c.metadataStatus = { ...c.metadataStatus, has_more_comments: d.has_more_comments };
        }
        c.appliedCommentsRevision = request.commentsRevision;
        c.appliedCommentsMutation = request.commentsMutation;
        c.detailFailed = false;
        c.detailAt = Date.now();
        if (c.commentsRetryAction === 'detail' &&
            (c.commentsRetryReason !== 'pagination_unconfirmed' ||
             reconciled)) {
          if (reconciled) c.commentsRetryReason = null;
          if (c.manualCommentsRefreshFailure) {
            commentFailure(c, 'refresh', c.manualCommentsRefreshFailure);
          } else if (c.metadataStatus?.comments_failed) {
            commentFailure(c, 'refresh', { reason: 'background_fetch' });
          } else if (c.commentsStatusUnresolved) {
            commentFailure(c, 'status', { reason: 'status_unavailable' });
          } else {
            c.commentsRetryAction = c.commentsRetryReason = null;
            setText(W.commentsMsg, '');
            setHidden(W.commentsRetry, true);
          }
        }
        renderDetail(c);
        commentDiagnostic('loaded', { action: 'detail', count: d.comments?.comments?.filter(cm => !cm.is_reply).length || 0 });
        maybeResume();
        return true;
      }
    } finally {
      if (c.detailRequest === request) {
        c.detailRequest = null;
        if (c === cur) pollKick(c);
        if (c.detailRecheck) { c.detailRecheck = false; if (c === cur) fetchDetail(c); }
      }
    }
    return false;
  }

  /* ------------------------------------------------------------------ detail rendering */

  function renderMetaState(c) {
    const st = c.metadataStatus;
    const meta = c.detail && c.detail.meta;
    let note = '';
    if (st && st.meta_state === 'error') note = 'Could not load video info: ' + (st.meta_error || 'unknown error');
    else if (!meta && (!st || st.meta_state === 'loading')) note = 'Loading video info...';
    setText(W.metaNote, note);
    setHidden(W.metaNote, !note);
    setAttr(W.metaNote, 'data-kind', st && st.meta_state === 'error' ? 'error' : null);
  }

  function renderDetail(c) {
    const d = c.detail;
    if (!d) return;
    const meta = d.meta || {};
    const entries = d.entries || [];
    const e0 = entries[0] || {};
    setText(W.title, meta.title || e0.title || (c.metadataStatus?.meta_state === 'error' ? c.videoId : 'Loading...'));
    const chName = meta.channel || e0.channel || '';
    M.rememberTabChannel?.(c.videoId, chName);
    setText(W.channel, chName);
    setHidden(W.channel, !chName);
    W.channel.disabled = !meta.channel_id;
    setAttr(W.channel, 'title', meta.channel_id ? 'Open channel' : null);
    setText(W.views, L.viewsLine(meta));
    // description
    const desc = meta.description || '';
    if (W.desc.textContent !== desc) {
      W.desc.textContent = desc;
      W.desc.classList.add('collapsed');
      setText(W.descToggle, 'more');
      requestAnimationFrame(() => setHidden(W.descToggle, !(W.desc.scrollHeight > W.desc.clientHeight + 2)));
    }
    renderMetaState(c);
    renderCache(c);
    renderComments(c);
    renderRelated(c);
    updateControls();
  }

  W.descToggle.addEventListener('click', () => {
    const col = W.desc.classList.toggle('collapsed');
    setText(W.descToggle, col ? 'more' : 'less');
  });
  W.channel.addEventListener('click', () => { const m = cur && cur.detail && cur.detail.meta; if (m && m.channel_id) M.openChannel(m.channel_id); });

  let cacheSig = '';
  function renderCache(c) {
    const entries = (c.detail && c.detail.entries) || [];
    const views = entries.map(L.entryView);
    const sig = JSON.stringify(views.map((v) => [v.id, v.status, v.size, v.progress, v.protected]));
    if (sig !== cacheSig) {
      cacheSig = sig;
      W.cacheRows.replaceChildren(...(views.length ? views.map((v) => h('li', { class: 'cache-row' },
        h('span', { class: 'cbadge ' + (v.protected ? 'protected' : (v.complete ? 'complete' : (v.failed ? 'failed' : 'partial'))), text: v.label }),
        h('span', { class: 'cache-status', text: (v.protected ? 'Kept' : v.complete ? 'Ready · temporary' : v.status) }),
        v.active ? h('span', { class: 'cache-prog' }, (() => { const i = h('i'); i.style.width = v.progress + '%'; return i; })()) : h('span', { class: 'cache-prog off' }),
        h('span', { class: 'cache-size muted', text: v.size }),
        !v.protected && v.complete ? h('button',{text:'Keep',class:'small primary',onclick:()=>cacheRequest('Copy kept',null,()=>M.api('POST','/api/entries/'+encodeURIComponent(v.id)+'/promote'))}) : null,
        savedActions(entries.find((e) => e.id === v.id), c))) : [h('li', { class: 'cache-empty muted', text: 'Nothing cached for this video yet.' })]));
    }
    const lib = L.inLibrary(entries);
    setText(W.save, lib ? 'Kept in library' : 'Keep video');
    updateCacheButtons();
    setHidden(cacheBar,entries.some(e=>e.status==='complete'));
    const signature = entries.filter((e) => e.status === 'complete').map((e) => e.id + ':' + e.actual_height).join('|');
    if (sourceChoice.dataset.signature !== signature) {
      sourceChoice.dataset.signature = signature;
      sourceChoice.replaceChildren(h('option', { value: '', text: 'Playback source' }),
        ...entries.filter((e) => e.status === 'complete').map((e) => h('option', { value: e.id, text: (e.variant==='audio'?'Audio':(e.actual_height||e.variant)+'p') + ' · on disk' })),
        ...['360', '480', '720', '1080', 'audio'].map((q) => h('option', { value: 'download:' + q, text: 'Download ' + L.qLabel(q) + ' copy…' })));
    }
    sourceChoice.value = c.playbackEntry || '';
  }
  function savedActions(e, c) {
    const actions = h('div', { class: 'saved-actions' });
    const action = (text, fn) => h('button', { text, onclick: () => cacheRequest(text, null, fn) });
    if (e.status === 'complete') {
      actions.append(h('button', { text: 'Play this copy', onclick: () => playCopy(e) }));
      const retention = h('select', { 'aria-label': 'Retention for ' + e.id },
        h('option', { value: '', text: e.protected ? 'Kept indefinitely' : 'Change retention…' }),
        h('option', { value: '0', text: 'Until watched · then cleanup' }),
        ...[1, 3, 7, 30, 90].map((n) => h('option', { value: String(n), text: 'Temporary cache · up to ' + n + ' days' })),
        h('option', { value: 'keep', text: 'Keep indefinitely' }));
      retention.addEventListener('change', () => {
        if (!retention.value) return;
        const value = retention.value;
        cacheRequest('Retention updated', null, () => M.api('POST', '/api/entries/' + encodeURIComponent(e.id) + '/retention', { protect: value === 'keep', retention_days: value === 'keep' ? null : Number(value) }));
      });
      actions.append(retention);
      const quality = h('select', { 'aria-label': 'Change quality of ' + e.id }, h('option', { value: '', text: 'Create another quality…' }),
        ...['360', '480', '720', '1080', 'audio'].filter((q) => q !== e.variant).map((q) => h('option', { value: q, text: L.qLabel(q) })));
      quality.addEventListener('change', () => {
        if (!quality.value) return;
        const q = quality.value;
        cacheRequest('New ' + L.qLabel(q) + ' copy queued; delete the old copy after it finishes.', null, () => M.api('POST', '/api/cache', cacheBody(c.detail?.meta || {}, { quality: q, protect: !!e.protected })));
      });
      actions.append(quality);
    }
    if (!e.protected && e.status!=='complete') actions.append(action('Keep', () => M.api('POST', '/api/entries/' + encodeURIComponent(e.id) + '/promote')));
    if (e.status === 'failed' || e.status === 'canceled') actions.append(action('Retry', () => M.api('POST', '/api/entries/' + encodeURIComponent(e.id) + '/retry')));
    if (e.status === 'downloading' || e.status === 'queued') { actions.append(action('Cancel', () => M.api('POST', '/api/entries/' + encodeURIComponent(e.id) + '/cancel'))); return actions; }
    actions.append(h('button', { text: 'Delete copy', class: 'danger', onclick: async () => {
      if (!(await M.confirm('Delete this ' + L.entryView(e).label + ' copy' + (e.protected ? ' from your library' : '') + '? Other copies and metadata remain.', 'Delete copy', true))) return;
      if (c !== cur) return;
      cacheRequest('Copy deleted', null, async () => {
        const playing = c.playbackEntry === e.id;
        if (playing) detachSource(c);
        try { await M.api('POST', '/api/entries/' + encodeURIComponent(e.id) + '/evict' + (e.protected ? '?force=1' : '')); }
        catch (error) { if (playing && e.status === 'complete') playCopy(e); throw error; }
        if (playing) { c.error = { title: 'This copy was deleted', detail: 'Select another saved copy or download a new one.', reason: 'deleted', retryable: true }; updateOverlay(); }
      });
    } }));
    return h('details',{class:'copy-manage'},h('summary',{text:'Manage copy'}),actions);
  }
  function updateCacheButtons() {
    const busy = !!(cur && cur.cacheBusy);
    const entries = (cur && cur.detail && cur.detail.entries) || [];
    for (const b of cacheButtons) b.disabled = busy || !cur;
    if (L.inLibrary(entries)) W.save.disabled = true;
  }

  async function cacheRequest(label, body, after) {
    const c = cur;
    if (!c || c.cacheBusy) return;
    c.cacheBusy = true; updateCacheButtons();
    const meta = (c.detail && c.detail.meta) || {};
    try {
      await after(body, meta);
      if (c === cur) cacheMsg(label);
    } catch (e) {
      if (c === cur) cacheMsg(M.errText(e), 'error');
    } finally {
      c.cacheBusy = false;
      if (c === cur) { updateCacheButtons(); fetchDetail(c); pollKick(c); }
    }
  }
  function cacheBody(meta, extra) {
    return Object.assign({ video_id: cur.videoId, title: meta.title || null, channel: meta.channel || null, channel_id: meta.channel_id || null, duration_seconds: meta.duration_seconds || null }, extra);
  }
  function cacheQuality(q) {
    return cacheRequest(q === 'audio' ? 'Queued audio' : `Queued ${q}p`, null, (_b, meta) => M.api('POST', '/api/cache', cacheBody(meta, { quality: q })));
  }
  function saveToLibrary() {
    const c = cur;
    if (!c) return;
    const entries = (c.detail && c.detail.entries) || [];
    const ent = L.promotableEntry(entries) || entries.find((e) => !e.protected && e.status === 'downloading');
    if (ent) return cacheRequest('Saved to library', null, () => M.api('POST', '/api/entries/' + encodeURIComponent(ent.id) + '/promote'));
    return cacheRequest('Saving to library (480p)', null, (_b, meta) => M.api('POST', '/api/cache', cacheBody(meta, { quality: '480', protect: true })));
  }
  function needsWatchPoll(c) {
    if (c.commentsStatusRecheck) return true;
    const active = !!c.detail?.entries?.some(L.isActiveEntry);
    const needsDetail = active || !c.detail || c.resumeFromFallback || pendingCommentsDetail(c);
    if (c.windowOwnershipLost) return needsDetail || needsMetadataPoll(c);
    const playback = c.status?.playback;
    return needsDetail || c.loadingEngine || c.windowMismatchSince != null || !!c.status && (!L.watchSettled({ ...c.metadataStatus, playback }) ||
      (playback?.local && !c.error && (!c.sourceSet || !playback.ready)));
  }
  function pollKick(c) {
    if (c === cur && !c.openingWatch && !c.localPreparing && !c.pollTimer && needsWatchPoll(c)) { c.pollDelayMs = 700; pollLoop(c); }
  }
  function restartWatchPoll(c) {
    cancelWatchPoll(c);
    pollKick(c);
  }

  let commentsSig = '';
  const commentMutations = new Set(), unconfirmedPagination = new Set();
  function syncCommentMutationControls(c) {
    W.commentsMore.disabled = W.commentsRefresh.disabled =
      commentMutations.has(c.videoId) || unconfirmedPagination.has(c.videoId);
  }
  function retireAcknowledgedCommentMutation(c) {
    if (!c.commentsMutationApplied || c.commentsMutationReleased) return false;
    unconfirmedPagination.add(c.videoId);
    releaseCommentMutation(c);
    c.commentsMutationApplied = c.commentsBusy = false;
    return true;
  }
  function advanceSourceGeneration(c) {
    c.sourceGeneration = (c.sourceGeneration || 0) + 1;
    if (retireAcknowledgedCommentMutation(c)) {
      commentFailure(c, 'detail', { reason: 'pagination_unconfirmed' });
      fetchDetail(c);
    }
    return c.sourceGeneration;
  }
  function releaseCommentMutation(c) {
    if (c.commentsMutationReleased) return;
    c.commentsMutationReleased = true;
    commentMutations.delete(c.videoId);
  }
  function commentNode(cm, c, withReplies) {
    const article = window.MuninnComments.render(cm);
    if (!withReplies) article.classList.add('reply');
    if (withReplies && cm.replies && cm.id) {
      const replies = h('div', { hidden: true });
      const message = h('span', { class: 'muted', role: 'status' });
      const toggle = h('button', { class: 'link', text: cm.replies + ' replies', 'aria-expanded': 'false' });
      const more = h('button', { text: 'Load more replies', hidden: true });
      let loaded = false, hasMore = false;
      async function load(next) {
        toggle.disabled = more.disabled = true; setText(message, 'Loading replies…');
        try {
          const result = await M.api('POST', '/api/video/' + c.videoId + '/comments/' + encodeURIComponent(cm.id) + '/replies' + (next ? '?more=1' : ''));
          if (c !== cur) return;
          replies.replaceChildren(...(result.comments || []).map((r) => commentNode(L.commentView(r), c, false)));
          loaded = true; setHidden(replies, false); setAttr(toggle, 'aria-expanded', 'true');
          hasMore = !!result.has_more;
          setText(toggle, 'Hide replies'); setHidden(more, !hasMore);
          setText(message, result.comments?.length ? '' : 'No replies returned.');
        } catch (e) { if (c === cur) setText(message, M.errText(e)); }
        finally { toggle.disabled = more.disabled = false; }
      }
      toggle.addEventListener('click', () => {
        if (!loaded) { load(false); return; }
        replies.hidden = !replies.hidden;
        setAttr(toggle, 'aria-expanded', String(!replies.hidden));
        setText(toggle, replies.hidden ? cm.replies + ' replies' : 'Hide replies');
        more.hidden = replies.hidden || !hasMore;
      });
      more.addEventListener('click', () => load(true));
      article.append(h('div', { class: 'comment-reply-actions' }, toggle, message), replies, more);
    }
    return article;
  }
  function renderComments(c) {
    const cd = (c.detail && c.detail.comments) || {};
    const list = (cd.comments || []).filter((cm) => !cm.is_reply).map(L.commentView);
    const total = cd.total;
    setText(W.commentsHead, 'Comments' + (total ? ' (' + total.toLocaleString('en-US') + ')' : (list.length ? ' (' + list.length + ' loaded)' : '')));
    const placeholder = !c.detail?.comments && (c.metadataStatus?.comments_loading || c.metadataStatus?.meta_state === 'loading')
      ? 'Loading comments...' : 'No comments cached for this video.';
    const sig = JSON.stringify(list.length ? list : placeholder);
    if (sig !== commentsSig) {
      commentsSig = sig;
      c.commentNodes = c.commentNodes || new Map();
      W.comments.replaceChildren(...(list.length ? list.map((cm) => {
        const key = cm.id || cm.author + ':' + cm.text;
        const signature = JSON.stringify(cm);
        let cached = c.commentNodes.get(key);
        if (cached?.signature !== signature) {
          cached = {signature, node: commentNode(cm, c, true)};
          c.commentNodes.set(key, cached);
        }
        return cached.node;
      })
        : [h('p', { class: 'muted comment-empty', text: placeholder })]));
    }
    if (c.detail && !c.commentsBusy) setHidden(W.commentsMore, c.commentsRetryReason === 'pagination_unconfirmed' || !(c.metadataStatus?.has_more_comments ?? c.detail.has_more_comments));
  }

  async function loadComments(refresh) {
    const c = cur;
    if (!c) return;
    if (c.commentsBusy || commentMutations.has(c.videoId) || unconfirmedPagination.has(c.videoId)) return;
    if (M.settings?.offline_mode || window.navigator?.onLine === false) {
      const error = { reason: 'offline' };
      if (refresh) c.manualCommentsRefreshFailure = error;
      commentFailure(c, refresh ? 'refresh' : 'more', error);
      return;
    }
    commentMutations.add(c.videoId);
    c.commentsMutationReleased = false;
    c.commentsBusy = true;
    c.commentsMutationApplied = false;
    W.commentsMore.disabled = W.commentsRefresh.disabled = true;
    setText(W.commentsMsg, 'Loading...');
    setHidden(W.commentsRetry, true);
    c.commentsRetryAction = c.commentsRetryReason = null;
    const mutation = c.commentMutation = {};
    const action = refresh ? 'refresh' : 'more';
    try {
      const before = c.detail?.comments?.comments?.length || 0;
      let r;
      for (let attempt = 0; attempt < 3 && c === cur; attempt++) {
        commentDiagnostic('requested', { action, attempt: attempt + 1 });
        try {
          r = await M.api('POST', '/api/video/' + c.videoId + '/comments/more' + (refresh ? '?refresh=1' : ''));
          if (r?.ok !== true || (!refresh && typeof r.has_more !== 'boolean')) throw new Error('Invalid comments response');
          break;
        } catch (error) {
          if (!refresh || attempt === 2 || !retryableComments(error)) throw error;
          await commentDelay(attempt);
        }
      }
      if (refresh) c.manualCommentsRefreshFailure = null;
      c.commentsMutationApplied = true;
      if (c !== cur) return;
      c.commentsRevision++;
      c.metadataStatus = { ...c.metadataStatus, ...(refresh ? { comments_failed: false } : {}), has_more_comments: !!r.has_more };
      setHidden(W.commentsMore, !r.has_more);
      const selection = c.sourceGeneration || 0;
      if (await fetchDetail(c, true) && c === cur) {
        setText(W.commentsMsg, r.stored > before ? `${r.stored - before} more loaded` : refresh ? 'Comments refreshed.' : 'No more comments');
      } else if (!c.commentsMutationReleased && c === cur && (c.sourceGeneration || 0) !== selection) {
        commentFailure(c, 'detail', { reason: 'source_changed' });
      }
    } catch (error) {
      if (!refresh && retryableComments(error)) {
        unconfirmedPagination.add(c.videoId);
        if (cur?.videoId === c.videoId) commentFailure(cur, 'detail', { reason: 'pagination_unconfirmed' });
      } else if (c === cur) {
        if (refresh) c.manualCommentsRefreshFailure = error;
        commentFailure(c, action, error);
      }
    } finally {
      if (c.commentMutation === mutation) {
        const ownsMutation = !c.commentsMutationReleased;
        if (ownsMutation && c !== cur && c.commentsMutationApplied) {
          unconfirmedPagination.add(c.videoId);
          if (cur?.videoId === c.videoId) {
            commentFailure(cur, 'detail', { reason: 'pagination_unconfirmed' });
          }
        }
        releaseCommentMutation(c);
        c.commentsBusy = false;
        c.commentsMutationApplied = false;
        if (ownsMutation && cur?.videoId === c.videoId && cur !== c) {
          syncCommentMutationControls(cur);
          fetchDetail(cur);
        }
        if (ownsMutation && c === cur) {
          if (!c.commentsRetryAction) {
            if (c.manualCommentsRefreshFailure) commentFailure(c, 'refresh', c.manualCommentsRefreshFailure);
            else if (c.metadataStatus?.comments_failed) commentFailure(c, 'refresh', { reason: 'background_fetch' });
            else if (c.commentsStatusUnresolved) commentFailure(c, 'status', { reason: 'status_unavailable' });
          }
          pollKick(c);
          syncCommentMutationControls(c);
          const hasMore = c.metadataStatus?.has_more_comments ?? c.detail?.has_more_comments;
          if (hasMore != null || c.commentsRetryReason === 'pagination_unconfirmed') {
            setHidden(W.commentsMore, !hasMore || c.commentsRetryReason === 'pagination_unconfirmed');
          }
        }
      }
    }
  }
  W.commentsMore.addEventListener('click', () => loadComments(false));
  W.commentsRefresh.addEventListener('click', () => loadComments(true));
  W.commentsRetry.addEventListener('click', () => {
    if (cur?.commentsRetryAction === 'detail') {
      if (cur.detailRequest?.selection !== (cur.sourceGeneration || 0)) fetchDetail(cur, true);
    } else if (cur?.commentsRetryAction === 'status') {
      cur.commentsStatusFailures = 0;
      cur.commentsStatusRecheck = true;
      pollKick(cur);
    } else if (cur?.commentsRetryAction) loadComments(cur.commentsRetryAction === 'refresh');
  });

  let relatedSig = '';
  function renderRelated(c) {
    const list = ((c.detail && c.detail.related) || []).map(L.itemView);
    const sig = list.map((v) => v.videoId + (v.cache ? v.cache.label : '')).join(',');
    if (sig === relatedSig) return;
    relatedSig = sig;
    W.related.replaceChildren(...(list.length ? list.map((v) => { const link = h('a', { href: 'https://www.youtube.com/watch?v=' + v.videoId, class: 'rel', title: v.title },
      h('span', { class: 'rel-thumb' }, M.thumbImg(v.thumb), v.duration ? h('span', { class: 'vdur', text: v.duration }) : null),
      h('span', { class: 'rel-text' },
        h('span', { class: 'rel-title', text: v.title }),
        h('span', { class: 'rel-chan', text: v.channel || ' ' }),
        h('span', { class: 'rel-meta' }, v.cache ? h('span', { class: 'cbadge ' + v.cache.cls, text: v.cache.label }) : null, v.meta ? h('span', { class: 'muted', text: v.meta }) : null)));
      M.bindVideoLink(link, v.videoId, () => openRelated(v.videoId)); return link; })
      : [h('p', { class: 'muted', text: 'No related videos cached yet.' })]));
  }
  function openRelated(videoId) {
    if (!cur) return;
    navigateWatch(cur, { video_id: videoId }).catch(e => M.flash('error', M.errText(e)));
  }

  /* ------------------------------------------------------------------ lifecycle */

  function resetUi() {
    commentsSig = ''; relatedSig = ''; cacheSig = '';
    setText(W.title, 'Loading...');
    setText(W.channel, ''); setHidden(W.channel, true);
    setText(W.views, '');
    W.desc.textContent = ''; setHidden(W.descToggle, true);
    W.cacheRows.replaceChildren(h('li', { class: 'cache-empty muted', text: 'Nothing cached for this video yet.' }));
    W.comments.replaceChildren(h('p', { class: 'muted comment-empty', text: 'Loading comments...' }));
    setText(W.commentsHead, 'Comments');
    W.related.replaceChildren();
    setHidden(W.commentsMore, true);
    W.commentsMore.disabled = W.commentsRefresh.disabled = false;
    setHidden(W.commentsRetry, true);
    setText(W.commentsMsg, ''); setText(W.cacheMsg, '');
    notice('');
    ctl.seek.value = '0';
    setHidden(keepPrompt.el, true); setHidden(ctl.cleanupPoint, true);
    root.classList.remove('portrait');
    root.scrollTop = 0;
  }

  function tabPlaylist(tab) {
    if (tab?.playlist) return { list_id: tab.playlist.list_id, index: tab.playlist.index };
    if (!tab?.url) return null;
    const u = new URL(tab.url), list = u.searchParams.get('list');
    return list ? { list_id: list, index: u.searchParams.has('index') ? Number(u.searchParams.get('index')) : null } : null;
  }
  async function loadQueue(c) {
    if (c !== cur) return;
    const p = c.playlist;
    const request = c.queueRequest = {};
    const current = () => c === cur && c.queueRequest === request;
    c.queue=null; c.queueError=null; c.queueEmpty=false; W.queue.hidden=true;
    if(!p||!p.list_id)return;
    try {
      const qs=new URLSearchParams({list:p.list_id});
      if(c.videoId)qs.set('video',c.videoId);
      if(p.index!=null)qs.set('index',String(p.index));
      const data=await M.api('GET','/api/playlist?'+qs.toString());
      if(!current())return;
      c.queue={...data,index:Number.isInteger(data.active_index)?data.active_index:-1};
      renderQueue(c);
      // Playlist URLs can open a watch tab before any video has been selected. Resolve
      // that tab from the playlist response; never start watch/detail calls with an empty ID.
      if(!c.videoId){
        const items=Array.isArray(data.items)?data.items:[];
        const preferred=Number.isInteger(p.index)?p.index-1:-1;
        const active=Number.isInteger(data.active_index)&&data.active_index>=0?data.active_index:preferred;
        const selected=(items[active]?.available!==false&&items[active]?.id ? items[active] : null)||items.find(item=>item?.available!==false&&item?.id);
        if(!selected){c.queueEmpty=true;renderQueue(c);return;}
        try { await M.invoke('tab_open_video',{id:c.tabId,video_id:selected.id,playlist:{list_id:p.list_id,index:items.indexOf(selected)+1}}); await M.refreshTabs(); }
        catch(e){if(current()){c.queueError=e;renderQueue(c);}}
      }
    }
    catch(e){if(current()){c.queueError=e;renderQueue(c);}}
  }
  function renderQueue(c) {
    const q = c.queue;
    W.queue.hidden = !q && !c.queueError && !c.queueEmpty;
    if (W.queue.hidden) return;
    const title = q ? (q.warning ? 'Saved playlist' : 'Playlist') :
      c.queueEmpty ? 'No available videos' : 'Playlist queue unavailable';
    const status = q
      ? `${q.index + 1} / ${q.items.length}${q.truncated ? ' · more items not loaded' : ''}`
      : c.queueEmpty ? 'YouTube returned no playable videos.' :
        'Could not load playlist queue. Current video playback is not affected.';
    W.queue.replaceChildren(h('div', {class:'queue-head'},
      h('strong', {text:title}), h('span', {class:'muted',text:status})));
    if (q?.warning) {
      W.queue.append(h('p', {class:'muted playlist-warning',text:q.warning}));
    }
    if (q) W.queue.append(...q.items.map((it,i) =>
      h('button', {type:'button',class:'queue-item'+(i===q.index?' current':''),
        disabled:it.available===false,text:it.title||it.id,onclick:()=>selectQueue(i)},
        it.available===false?' · unavailable':'')));
    if (c.queueError || c.queueEmpty || q?.warning) {
      W.queue.append(h('div', {class:'playlist-actions'},
        h('button', {type:'button',class:'small',text:'Retry',onclick:()=>loadQueue(c)}),
        h('span', {class:'muted',text:c.queueError?M.errText(c.queueError).slice(0,160):''})));
    }
  }
  async function navigateWatch(c, item) {
    c.queueRevision++;
    c.pendingNavigation++;
    try {
      await M.invoke('tab_open_video', { id: c.tabId, ...item });
      await M.refreshTabs();
    } finally {
      c.pendingNavigation--;
    }
  }
  async function selectQueue(index) {
    const c = cur, q = c?.queue, item = q?.items[index];
    if (!item || item.available === false) return;
    try { await navigateWatch(c, { video_id: item.id, playlist: { list_id: q.list_id, index: index + 1 } }); }
    catch (e) { if (c === cur && c.queue === q) notice('Could not open playlist video: ' + M.errText(e)); }
  }
  function advanceQueue(direction, ended){const c=cur,q=c&&c.queue;if(!c||!q)return false;const i=window.MuninnQueue.next(q.items,q.index,direction);if(i==null){notice(ended?'End of available playlist items':'No more available playlist items');return false;}selectQueue(i);return true;}

  function begin(tab) {
    playerLinks.replaceChildren(...(tab.video_id && M.mediaLinks ? [M.mediaLinks(tab.video_id)] : []));
    const c = {
      key: tab.id + ':' + tab.video_id, tabId: tab.id, videoId: tab.video_id || null, playlistOnly: !tab.video_id, gen: ++gen,
      status: null, openingWatch: !!tab.video_id, detail: null, detailAt: 0, detailFailed: false, error: null, mediaError: null,
      sourceSet: false, kind: null, hlsOk: true, resumeDone: false, needsClick: false, buffering: false,
      pollTimer: null, pollDelayMs: 700, noneSince: 0, beganAt: Date.now(), retrying: false, cacheBusy: false,
      queueRevision: 0, pendingNavigation: 0, commentsRevision: 0,
      playlist: tabPlaylist(tab),
    };
    cur = c;
    resetUi();
    syncCommentMutationControls(c);
    if (unconfirmedPagination.has(c.videoId)) commentFailure(c, 'detail', { reason: 'pagination_unconfirmed' });
    updateOverlay();
    updateControls();
    clearInterval(uiTimer);
    uiTimer = setInterval(() => { recoverHlsStartup(cur); updateControls(); }, 500);
    if(c.videoId){fetchDetail(c);startWatch(c);}
    else {setText(W.title,'Loading playlist…');setText(W.commentsHead,'Playlist');setHidden(W.commentsMore,true);}
    loadQueue(c);
  }

  function leave() {
    const c = cur;
    if (!c) return;
    retireAcknowledgedCommentMutation(c);
    if(c.localEntry)stopLocalPlayback(c.localEntry,c.localGeneration);
    if (c.sourceSet) report();
    finishSeek(c, 'ignored', 'watch_closed');
    clearTimeout(c.seekTimer);
    stopReporter();
    clearEndSignal(c);
    clearExactResume(c);
    cur = null;
    syncTabPlaybackState();
    exitPip(); updateNowPlaying(); root.classList.remove('in-background');
    if(M.page || M.tabs.list.find(tab=>tab.id===M.tabs.active)?.face!=='watch')root.hidden=true;
    cancelWatchPoll(c);
    clearInterval(uiTimer); uiTimer = null;
    if (fsEl()) { try { (document.exitFullscreen || document.webkitExitFullscreen).call(document); } catch (e) { /* ignore */ } }
    player.classList.remove('expanded');
    retirePlayer(c);
    dragging = false;
    setAttr(player, 'data-engine', null);
    setText(notes.engine, '');
    ctl.played.style.width = '0%'; ctl.avail.style.width = '0%';
    ctl.seek.value = '0'; ctl.seek.disabled = true;
    setHidden(keepPrompt.el, true); setHidden(ctl.cleanupPoint, true);
    setText(ctl.time, '0:00 / --:--');
    setText(notes.stream, '');
    notice('');
    updateOverlay();
  }

  function retry() {
    const c = cur;
    if (!c) return;
    const tab = { id: c.tabId, video_id: c.videoId, playlist: c.playlist };
    const position=c.recoveryPosition ?? c.exactResume?.target ?? (!c.resumeDone&&c.resumeTarget!=null ? c.resumeTarget : confirmedPosition(c));
    const playing=c.recoveryError || c.exactResume ? c.playIntent!==false : c.sourceSet&&video.currentSrc ? !video.paused : c.playIntent!==false;
    const verifiedDuration = finalFileDuration(c) ?? c.verifiedDuration;
    const recovering = c.recoveryPosition != null || !!c.exactResume;
    const exact = recovering || isCapturedResume(c);
    const eofRetryEntry = c.recoveryEofEntry ?? c.exactResume?.eofRetryEntry;
    leave();
    begin(tab);
    cur.resumeTarget=position;cur.resumeTargetExact=exact;cur.playIntent=playing;
    cur.declaredDuration = c.declaredDuration;
    cur.verifiedDuration = verifiedDuration;
    cur.terminal = c.terminal;
    if (exact && position != null) beginExactResume(cur, position, SEEK_WAIT_MS, { eofRetryEntry });
    cur.retrying = true;
    updateOverlay();
  }

  let appliedPipMode=null;
  M.watch = {
    loadHlsJs,
    playingTab, errorTab, mediaStateChanged,
    sync(tab) {
      if (cur && !M.tabs.list.some((t) => t.id === cur.tabId)) leave();
      if (!tab) {
        if (!cur) return;
        prepareBackground();
        const policy = L.watchLeavePolicy(cur, M.settings, video.readyState, inPip(), cur.pipPending);
        if (policy === 'discard-loading') {
          // The backend may continue filling the cache; only the unfinished UI
          // player is discarded. Returning to this tab joins the saved work.
          leave(); return;
        }
        if (policy === 'pause') {
          // The default is NOT silent background playback when changing tabs.
          cur.playIntent = false;
          video.pause();
        }
        if (!cur.background) cur.queueRevision++;
        cur.background = true;
        updateNowPlaying();
        return;
      }
      const key = tab.id + ':' + tab.video_id;
      if (cur && cur.videoId === tab.video_id) {
        const returning = cur.background;
        const playlist = tabPlaylist(tab);
        const changedQueue = cur.tabId !== tab.id || cur.playlist?.list_id !== playlist?.list_id || cur.playlist?.index !== playlist?.index;
        cur.tabId = tab.id; cur.key = key; cur.background = false;
        if (changedQueue) {
          cur.playlist = playlist;
          cur.queueRevision++;
          loadQueue(cur);
        }
        if (returning && M.settings.pip_return_to_inline !== false) exitPip();
        updateNowPlaying(); return;
      }
      if (cur) leave();
      begin(tab);
    },
    prepareBackground,
    closeTab(id) { if (cur?.tabId === id) leave(); },
    applySettings() {
      const changed=appliedPipMode!==M.settings.pip_mode;appliedPipMode=M.settings.pip_mode;
      if(changed && appliedPipMode==='automatic' && cur?.background && !video.paused && !inPip())enterPip(true);
      if (M.settings.pip_mode === 'disabled' && inPip()) {
        exitPip();
        if (cur?.background && !M.settings.background_playback) video.pause();
      }
      updateNowPlaying();
    },
    leave,
    retry,
    get video() { return video; }, // for tests
    state: () => cur,
  };
})();
