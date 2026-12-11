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

  const video = h('video', { class: 'pv-video', preload: 'auto' });
  video.setAttribute('playsinline', '');
  video.setAttribute('aria-label', 'Video');
  video.disablePictureInPicture = false;

  const ov = {
    spinner: h('span', { class: 'spinner big' }),
    text: h('p', { class: 'pv-ov-text' }),
    detail: h('p', { class: 'pv-ov-detail' }),
    bigPlay: h('button', { type: 'button', class: 'pv-bigplay', 'aria-label': 'Play' }),
    retry: h('button', { type: 'button', class: 'primary', text: 'Retry' }),
    ext: h('button', { type: 'button', text: 'Open on youtube.com' }),
  };
  ov.bigPlay.append(icon('play'));
  ov.actions = h('div', { class: 'pv-ov-actions' }, ov.retry, ov.ext);
  ov.el = h('div', { class: 'pv-overlay', hidden: true }, ov.spinner, ov.text, ov.detail, ov.bigPlay, ov.actions);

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
  ctl.cleanupPoint = h('span', { id: 'player-cleanup-point', class: 'pc-cleanup-point', role: 'img', hidden: true });
  ctl.seekWrap = h('div', { class: 'pc-seek' }, h('span', { class: 'pc-track' }, ctl.avail, ctl.played), ctl.cleanupPoint, ctl.seek);
  ctl.bar = h('div', { class: 'pc-bar' }, ctl.play, ctl.time, ctl.seekWrap, ctl.mute, ctl.vol, ctl.speed, ctl.fs);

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
  ctl.bar.replaceChildren(ctl.seekWrap,h('div',{class:'pc-control-row'},
    h('div',{class:'pc-controls-main'},ctl.play,actionIcon('Back 10 seconds','skipBack',()=>seekBy(-10)),actionIcon('Forward 10 seconds','skipForward',()=>seekBy(10)),ctl.mute,ctl.vol,ctl.time),
    h('div',{class:'pc-controls-options'},sourceChoice,ctl.speed,fit,loop,pip,theatre,ctl.fs)));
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

  root.replaceChildren(
    h('div', { class: 'watch-grid' },
      h('div', { class: 'watch-main' },
        W.queue,
        player,
        h('div', { class: 'player-notes' }, notes.notice, notes.engine, notes.stream),
        W.title,
        h('div', { class: 'w-line' }, W.channel, W.views),
        W.metaNote,
        h('div', { class: 'w-descbox' }, W.desc, W.descToggle),
        h('section', { class: 'panel cache-panel', 'aria-label': 'Offline copy' },
          h('div', { class: 'panel-head' }, h('h2', { class: 'h3', text: 'Offline copy' }), W.cacheMsg),
          W.cacheRows, cacheBar, h('p', { class: 'muted', text: 'Temporary copies stay until mostly played, then follow your cleanup policy. Keep protects a copy.' })),
        h('section', { class: 'comments-sec', 'aria-label': 'Comments' },
          W.commentsHead, W.comments,
          h('div', { class: 'comments-foot' }, W.commentsMore, W.commentsRefresh, W.commentsMsg))),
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
    return c?.sourceSet && video.readyState >= 1 && !!video.currentSrc && (!c.directUrl || video.currentSrc === c.directUrl);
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
    setHidden(ov.retry, !!failure && !failure.retryable);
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
  function updateControls() {
    updateNowPlaying();
    const c = cur;
    if(c?.manualSeek) advanceSeek(c);
    if (c && (!c.resumeDone || c.resumeFromFallback)) maybeResume();
    if (c?.endSignal) advanceEnd(c);
    if(c?.sourceSet&&!c.exactResume&&!video.paused){
      const position=video.currentTime||0;
      if(c.lastProgressPosition!==position){
        c.lastProgressPosition=position;c.lastProgressAt=Date.now();
        if(c.buffering&&!c.awaitingFrame&&video.readyState>=2&&!video.seeking){c.buffering=false;updateOverlay();}
      }
      else if(!c.manualSeek?.assignedAt&&!video.ended&&Date.now()-(c.lastProgressAt||Date.now())>10000&&!c.stallReported){
        c.stallReported=true;
        logPlaybackState(c,'stall');
        if(c.kind==='file'&&!c.localAttempted&&c.playbackEntry&&!seekPlaybackFailed(c)){
          const seek = c.manualSeek;
          prepareLocalPlayback(c, c.playbackEntry, seek?.target, seek || undefined);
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
    setText(notes.stream, c ? L.streamLabel(c.status && c.status.playback) : '');
    updateKeepPoint();
  }

  function updateKeepPoint() {
    const c = cur;
    const entry = c?.detail?.entries?.find(e => e.id === c.playbackEntry);
    const point = c?.sourceSet && c.resumeDone && entry && !entry.protected && !c.keptEntries?.has(entry.id)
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
      c.keepPointError = 'Could not keep this copy. Try again.';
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
      const c = cur, selection = c.sourceGeneration || 0, source = c.sourceKey;
      const p = video.play();
      if (p && p.catch) p.catch(() => {
        // An old rejected play promise cannot update a newly selected video.
        if (c === cur && (c.sourceGeneration || 0) === selection && c.sourceKey === source) {
          c.needsClick = true; updateOverlay();
        }
      });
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
    c.manualSeek = null;
    clearTimeout(c.seekTimer);
    c.seekTarget = null;
    const resumePlay = outcome === 'applied' && (seek.replay || c.exactResume);
    if (outcome !== 'applied') clearEndSignal(c);
    if (outcome === 'applied') {
      c.unconfirmedSeek = undefined; c.resumeFromFallback = false; c.resumeDone = true;
      c.exactResume = null;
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
    if (c.resumeFromFallback) return null;
    if (c.unconfirmedSeek !== undefined || !c.resumeDone) {
      return c.unconfirmedSeek !== undefined ? c.unconfirmedSeek : c.resumeTarget ?? null;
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
    const generation = c.sourceGeneration;
    const entryId = c.playbackEntry;
    if (!entryId) return true;
    M.api('GET', '/api/entries/' + encodeURIComponent(entryId)).then(entry => {
      if (c !== cur || c.manualSeek !== seek || c.sourceGeneration !== generation || seek.statusUntil !== statusUntil || Date.now() >= statusUntil) return;
      if (entry.id !== entryId || entry.status !== 'complete' || !entry.media_url) return;
      const playback = { entry_id: entry.id, kind: 'file', state: 'cached', ready: true,
        ext: entry.ext, height: entry.actual_height, variant: entry.variant, progress: 1, url_path: entry.media_url };
      attachCompletedCopyForSeek(c, seek, playback);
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
    c.exactResume = { target: rollback, deadline: Date.now() + SEEK_SETTLE_MS };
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
    return { attachment: c.sourceInstance, src: video.currentSrc, mediaTarget, before, alreadyThere: delta <= 0.001,
      tolerance: Math.min(SEEK_EPSILON, Math.max(0.001, delta / 2)) };
  }
  function assignPosition(assignment) {
    if (assignment.alreadyThere) return;
    video.currentTime = assignment.mediaTarget;
    assignment.seeking = video.seeking;
  }
  function positionSettled(c, assignment) {
    return !!assignment && assignment.attachment === c.sourceInstance && assignment.src === video.currentSrc
      && hasAttachmentMetadata(c) && video.readyState >= 2 && !video.seeking
      && Math.abs(video.currentTime - assignment.mediaTarget) <= assignment.tolerance
      && (assignment.alreadyThere || (assignment.seeked && video.currentTime !== assignment.before));
  }

  function preservePlayIntent(c, seek) {
    if (seek.replay || !hasAttachmentMetadata(c)) return;
    c.playIntent = c.playIntent !== false && (!video.paused || !c.started
      || (video.ended && (seek.wasPlaying ?? true)));
  }

  function attachCompletedCopyForSeek(c, pending, pb = c.status?.playback) {
    if (pb && c.sourceSet && !seekPlaybackFailed(c)
        && !c.attachedFinalFile && !c.localEntry && pb.ready && pb.kind === 'file' && pb.state === 'cached'
        && pb.entry_id === c.playbackEntry && pb.url_path === '/media/' + c.playbackEntry && !['mkv', 'webm'].includes(pb.ext || c.detail?.entries?.find(e => e.id === pb.entry_id)?.ext)
        && L.mediaUrl(pb, M.origin, M.token)) {
      // A linear response already opened by the media engine cannot gain range support
      // retroactively. Open the finished copy once, preserving pause and the pending seek.
      if (!c.exactResume) preservePlayIntent(c, pending);
      c.sourceGeneration = (c.sourceGeneration || 0) + 1;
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
    if (!seek || c !== cur) return;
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
      if (positionSettled(c, seek.assignment)) {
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
    const target = seek.toEnd ? endTarget(c) || seek.target : seek.target;
    const plan = L.seekPlan(c.win, target, seek.toEnd ? target : originalDuration(c));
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
          const latest = L.seekPlan(c.win, seek.target, originalDuration(c));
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
    const readiness = hasAttachmentMetadata(c) ? L.manualSeekReadiness(video, plan.time, c.attachedFinalFile, endOfCompletedWindow)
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
  async function exitPip() {
    try {
      if (document.pictureInPictureElement === video) await document.exitPictureInPicture();
      else if (video.webkitPresentationMode === 'picture-in-picture') video.webkitSetPresentationMode('inline');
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
    const c = cur;
    if (!c || !c.sourceSet || c.pipPending || M.settings.pip_mode === 'disabled') return;
    c.pipPending = true;
    try {
      if (video.requestPictureInPicture && document.pictureInPictureEnabled) await video.requestPictureInPicture();
      else if (video.webkitSetPresentationMode && (!video.webkitSupportsPresentationMode || video.webkitSupportsPresentationMode('picture-in-picture'))) video.webkitSetPresentationMode('picture-in-picture');
      else throw new Error('Picture in picture is unavailable in this web engine.');
      if (c !== cur) { await exitPip(); return; }
      c.pipSessionStarted = true;
      if (automatic && !c.background && M.settings.pip_return_to_inline !== false) await exitPip();
    } catch (e) {
      if (c === cur) {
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
    } finally { c.pipPending = false; updateNowPlaying(); }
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
  video.addEventListener('enterpictureinpicture', pipChanged);
  video.addEventListener('leavepictureinpicture', pipChanged);
  video.addEventListener('webkitpresentationmodechanged', pipChanged);
  pip.addEventListener('click', togglePip);
  function detachSource(c, keepSeek) {
    report();
    c.verifiedDuration = finalFileDuration(c) ?? c.verifiedDuration;
    if (c.manualSeek !== keepSeek) finishSeek(c, 'ignored', 'source_changed', '');
    c.sourceSet = false;
    clearEndSignal(c);
    c.recoveryError = null;
    c.recoveryPosition = null;
    c.unconfirmedSeek = undefined;
    c.resumeFromFallback = false;
    c.sourceInstance = null;
    c.directUrl = null;
    c.loadingEngine=false;c.buffering=false;c.needsClick=false;c.resumePending=null;
    video.pause(); destroyHls(); video.removeAttribute('src'); video.load();
  }
  function playCopy(entry) {
    const c = cur; if (!c) return;
    if(c.playbackEntry===entry.id&&c.sourceSet){if(video.ended)togglePlay();else startPlayback(c);return;}
    const attached=c.sourceSet&&!!video.currentSrc;
    const position = confirmedPosition(c);
    if(c.localEntry)stopLocalPlayback(c.localEntry,c.localGeneration);
    c.localEntry=null;c.localAttempted=false;c.localGeneration=null;c.localPreparing=false;c.acceptedWindow=null;c.windowOwnershipLost=false;c.openingWatch=false;
    c.sourceGeneration=(c.sourceGeneration||0)+1;
    clearTimeout(c.pollTimer);clearTimeout(c.seekTimer);c.seekTarget=null;
    if(attached)c.playIntent=!video.paused;
    detachSource(c);
    c.exactResume = null;
    c.resumeTarget=position;
    c.win = null; c.resumeDone = false; c.error = c.mediaError = null;
    c.status = Object.assign({}, c.status, { playback: { entry_id: entry.id, kind: 'file', state: 'cached', ready: true, height: entry.actual_height, variant: entry.variant, progress: 1, url_path: entry.media_url } });
    c.explicitPlayback=c.status.playback;
    setSource(c, c.status); updateControls();
    if(!c.localEntry)pollLoop(c);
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
  video.addEventListener('click', togglePlay);
  video.addEventListener('dblclick', toggleFullscreen);
  ctl.vol.addEventListener('input', () => { video.volume = Number(ctl.vol.value); video.muted = false; prefs.volume = video.volume; prefs.muted = false; savePref('volume', video.volume); savePref('muted', '0'); updateControls(); });
  ctl.speed.addEventListener('change', () => { prefs.speed = Number(ctl.speed.value); video.playbackRate = prefs.speed; video.defaultPlaybackRate = prefs.speed; savePref('speed', prefs.speed); });
  ctl.seek.addEventListener('pointerdown', () => { dragging = true; });
  const endDrag = () => { dragging = false; };
  window.addEventListener('pointerup', endDrag);
  ctl.seek.addEventListener('input', () => { setText(ctl.time, `${L.fmtClock(Number(ctl.seek.value))} / ${displayDuration() > 0 ? L.fmtClock(displayDuration()) : '--:--'}`); });
  ctl.seek.addEventListener('change', () => { commitSeek(Number(ctl.seek.value), Number(ctl.seek.value) === originalDuration(cur)); dragging = false; });
  ov.retry.addEventListener('click', () => retry());
  ov.ext.addEventListener('click', () => { if (cur) M.invoke('open_external', { url: 'https://www.youtube.com/watch?v=' + cur.videoId }).catch((e) => M.flash('error', M.errText(e))); });

  document.addEventListener('fullscreenchange', () => { updateControls(); M.scheduleLayout(); });

  // Player keyboard shortcuts: only while the watch view is up and no dialog is open.
  window.addEventListener('keydown', (ev) => {
    if (ev.defaultPrevented || !cur || cur.background || document.querySelector('dialog[open]') || ev.isComposing) return;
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

  function report(terminal = null) {
    const c = cur;
    // While a seek is queued or being restored, don't publish the element's provisional clock.
    if (!hasAttachmentMetadata(c) || !c.resumeDone || c.resumeFromFallback || c.manualSeek || c.exactResume
        || c.unconfirmedSeek !== undefined || seekPlaybackFailed(c) || video.readyState < 2 || video.seeking
        || c.terminal || (!terminal && (video.ended || c.endSignal))) return false;
    if (terminal && (!ownsEndSignal(c, terminal) || !video.ended)) return false;
    const position = terminal ? terminal.edge : confirmedPosition(c);
    if (position == null) return false;
    // Latch in the shared reporter before dispatch or queue navigation: a later
    // pause, pagehide or detach must not turn EOF back into active progress.
    if (terminal) c.terminal = { edge: terminal.edge };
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
    M.api('POST', '/api/ingest/playback', body, { keepalive: true }).then(result => {
      if(c.started&&!c.featuredReported){c.featuredReported=true;M.refreshFeatured?.(true);}
      if (c === cur && result?.completion_policy) { c.completionPolicy = result.completion_policy; updateKeepPoint(); }
    }).catch(() => {});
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
    signal?.cancelProbe?.();
  }

  function recoveryFailed(c, detail) {
    const pos = c.exactResume?.target ?? c.endSignal?.edge ?? c.unconfirmedSeek;
    if (pos != null) c.recoveryPosition = pos;
    clearEndSignal(c);
    c.exactResume = null;
    c.resumeDone = false;
    c.recoveryError = { ...L.failureView('media_error'), detail };
    c.buffering = false;
    stopReporter();
    video.pause();
    updateOverlay();
  }

  function ownsEndSignal(c, signal) {
    return c === cur && c.endSignal === signal && c.sourceSet && c.sourceInstance === signal.attachment
      && c.playbackEntry === signal.entryId && video.currentSrc === signal.src
      && (!c.directUrl || video.currentSrc === c.directUrl);
  }

  function probeCompletedEndpoint(c, signal) {
    const now = Date.now();
    if (signal.probing || now >= signal.deadline || now < (signal.nextProbeAt || 0) || !signal.entryId) return;
    signal.probing = true;
    signal.nextProbeAt = now + 1000;
    const entryId = signal.entryId;
    M.api('GET', '/api/entries/' + encodeURIComponent(entryId)).then(entry => {
      if (!ownsEndSignal(c, signal) || Date.now() >= signal.deadline) return;
      if (entry?.id !== entryId || entry.status !== 'complete' || entry.video_id !== c.videoId
          || entry.media_url !== '/media/' + entryId) {
        signal.probing = false; // The file may still be in the process of finalizing.
        return;
      }
      const playback = { entry_id: entryId, kind: 'file', state: 'cached', ready: true,
        ext: entry.ext, height: entry.actual_height, variant: entry.variant, progress: 1, url_path: entry.media_url };
      const url = L.mediaUrl(playback, M.origin, M.token);
      if (!url) return;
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
    c.sourceGeneration = (c.sourceGeneration || 0) + 1;
    detachSource(c);
    c.resumeDone = false;
    c.resumeTarget = target;
    setSource(c, { playback });
    restartWatchPoll(c);
  }

  function advanceEnd(c) {
    const signal = c.endSignal;
    if (!signal) return;
    if (!ownsEndSignal(c, signal) || c.terminal || !sameEndpoint(mediaPos(), signal.edge, RESTORE_EPSILON)) {
      clearEndSignal(c);
      return;
    }
    // Let an already assigned seek settle (including explicit End), but never
    // accept EOF for a queued seek, an unresolved rollback or an unhealthy source.
    if (c.manualSeek || c.exactResume || !c.resumeDone || c.resumeFromFallback
        || c.unconfirmedSeek !== undefined || video.seeking || seekPlaybackFailed(c)) {
      if (seekPlaybackFailed(c) || (Date.now() >= signal.deadline && !c.manualSeek && !c.exactResume)) {
        recoveryFailed(c, 'Could not verify the end of playback. Retry to reopen the video.');
      }
      return;
    }
    // The element may have recovered without moving its clock yet. Do not
    // replace a playing attachment on the strength of an earlier ended event.
    if (!video.ended) { clearEndSignal(c); return; }
    if (Date.now() >= signal.deadline) {
      recoveryFailed(c, 'Could not verify the end of playback. Retry to reopen the video.');
      return;
    }
    if (!signal.eligible) return;
    if (!c.win && !c.attachedFinalFile) {
      if (!signal.copy) { probeCompletedEndpoint(c, signal); return; }
      const { playback, endpoint: copyEnd } = signal.copy;
      if (copyEnd > signal.edge) {
        c.verifiedDuration = copyEnd;
        const edge = signal.edge; // Never clamp to metadata or apply the saved-resume end reset.
        c.exactResume = { target: edge, copyEnd, deadline: Date.now() + SEEK_SETTLE_MS };
        reopenAt(c, playback, edge);
        return;
      }
      if (!sameEndpoint(copyEnd, signal.edge, RESTORE_EPSILON)) return;
    }
    if (video.readyState < 2 || !sameEndpoint(nativeEndpoint(video), video.currentTime)) return;
    // Compatibility jobs have immutable, job-specific playlist URLs. Still
    // require the attached native timeline to reach the final owned extent.
    if (c.win && (!c.win.complete || c.windowOwnershipLost || !sameEndpoint(c.win.until, signal.edge))) return;
    if (signal.copy) c.verifiedDuration = signal.copy.endpoint;
    if (report(signal)) {
      clearEndSignal(c);
      advanceQueue(1, true);
    }
  }
  function startReporter() { if (!reportTimer) reportTimer = setInterval(() => report(), 5000); }
  function stopReporter() { clearInterval(reportTimer); reportTimer = null; }

  video.addEventListener('play', () => {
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
  video.addEventListener('playing', () => {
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
  video.addEventListener('pause', () => { stopReporter(); report(); updateControls(); updateOverlay(); });

  video.addEventListener('ended', () => {
    const c = cur;
    if (!hasAttachmentMetadata(c) || !video.ended || c.terminal) return;
    c.buffering = false;
    stopReporter();
    // A real EOF can arrive alongside seeked (especially for key End). An
    // EOF before the seek/resume was assigned can only trigger recovery.
    const eligible = c.manualSeek ? !!c.manualSeek.assignment
      : (c.resumeDone && !c.resumeFromFallback && !c.exactResume) || !!c.resumePending;
    c.endSignal ??= { attachment: c.sourceInstance, src: video.currentSrc, entryId: c.playbackEntry,
      edge: mediaPos(), eligible, deadline: Date.now() + EOF_WAIT_MS };
    updateControls();
    updateOverlay();
  });

  video.addEventListener('seeking', () => {
    const assignment = cur?.manualSeek?.assignment || cur?.resumePending;
    if (assignment && assignment.attachment === cur.sourceInstance && assignment.src === video.currentSrc && video.seeking) assignment.seeking = true;
  });
  video.addEventListener('seeked', () => {
    const c = cur;
    const assignment = c?.manualSeek?.assignment || c?.resumePending;
    if (assignment?.seeking && assignment.attachment === c.sourceInstance && assignment.src === video.currentSrc && !video.seeking) assignment.seeked = true;
    // Resolve the seek/rollback and any held EOF before attempting progress ingest.
    updateControls();
    if (c === cur && c?.resumeDone && !c.resumeFromFallback && !c.manualSeek && !c.exactResume
        && c.unconfirmedSeek === undefined && !seekPlaybackFailed(c)) releaseTerminalLatch(c);
    report();
    updateOverlay();
  });
  video.addEventListener('waiting', () => { if (cur && cur.sourceSet) { cur.buffering = true; updateOverlay(); } });
  video.addEventListener('canplay', () => { if (cur) { if (!cur.awaitingFrame) cur.buffering = false; updateControls(); updateOverlay(); } });
  video.addEventListener('timeupdate', updateControls);
  video.addEventListener('durationchange', updateControls);
  video.addEventListener('volumechange', updateControls);
  video.addEventListener('loadedmetadata', () => {
    video.playbackRate = prefs.speed;
    maybeResume();
    updateControls();
  });
  video.addEventListener('error', () => {
    const c = cur;
    if (!c || !c.sourceSet) return;
    const err = video.error;
    const code = err ? err.code : 0;
    logPlaybackState(c,'error');
    if(c.kind==='file' && (code===3||code===4) && !c.recoveryError && c.exactResume?.copyEnd == null && !c.localAttempted && c.playbackEntry){
      const seek = c.manualSeek;
      prepareLocalPlayback(c, c.playbackEntry, seek?.target, seek || undefined);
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
  for(const event of ['play','pause','loadstart','loadedmetadata','waiting','stalled','seeking','seeked','canplay','ratechange'])video.addEventListener(event,()=>{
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
  async function prepareLocalPlayback(c,entryId,target,keepSeek) {
    if (keepSeek) {
      resetSeekAssignment(keepSeek);
      keepSeek.preparing = true;
      keepSeek.ownsWindow = true;
    }
    const seq=++prepareSeq;
    const selection=c.sourceGeneration=(c.sourceGeneration||0)+1;
    c.localAttempted=true;c.localEntry=entryId;
    c.localPreparing = true;
    c.acceptedWindow = null;
    c.windowMismatchSince = null;
    c.windowOwnershipLost = false;
    clearTimeout(c.seekTimer);c.seekTarget=null;
    const attached=c.sourceSet&&!!video.currentSrc;
    // Null means the saved position is not known to the UI yet. Let the backend choose it.
    const position = target !== undefined ? target : confirmedPosition(c);
    const rollback = keepSeek ? confirmedPosition(c) : undefined;
    if(attached&&!video.ended&&!c.exactResume)c.playIntent=!video.paused;
    c.resumeTarget=keepSeek ? null : position;
    detachSource(c,keepSeek);
    if (keepSeek) c.unconfirmedSeek = rollback;
    c.win=null;c.mediaError=null;c.error=null;c.resumeDone=false;
    c.awaitingFrame=true;c.buffering=true;
    c.status=Object.assign({},c.status,{playback:{local:true,state:'resolving',ready:false}});updateOverlay();
    clearTimeout(c.pollTimer);
    c.pollTimer = null;
    try {
      await awaitLocalStop(entryId);
      if(c!==cur||c.sourceGeneration!==selection)return;
      const query = 'client=' + prepareClient + '&seq=' + seq + (position == null ? '' : '&position=' + encodeURIComponent(Math.max(0, Math.floor(position * 1000) / 1000)));
      const playback = await M.api('POST', '/api/entries/' + encodeURIComponent(entryId) + '/playback?' + query, {});
      if(c!==cur||c.sourceGeneration!==selection){stopLocalPlayback(entryId,playback.generation);return;}
      c.localPreparing = false;
      c.acceptedWindow = { job: playback.job_id, generation: playback.generation };
      c.localGeneration=playback.generation;
      applyStatus(c,Object.assign({},c.status,{playback}));pollLoop(c);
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
    if (!hasAttachmentMetadata(c) || seekPlaybackFailed(c)) return;
    const target = exact?.target ?? c.unconfirmedSeek ?? c.resumeTarget;
    if (target == null && !c.detail && !c.detailFailed) return;
    if (exact?.copyEnd != null && (video.ended || !(video.duration > exact.target)
        || !sameEndpoint(nativeEndpoint(video, RESTORE_EPSILON), exact.copyEnd, RESTORE_EPSILON))) return;
    const dur = originalDuration(c);
    const pos = exact ? exact.target : target != null ? Math.max(0, Math.min(target, dur || Infinity))
      : c.detail ? L.resumePosition(c.detail.position_seconds, dur) : (c.backendResumeTarget ?? 0);
    if (c.win && c.localEntry && pos + 0.001 < c.win.offset) {
      if (L.mayRestartLocal(c)) {
        c.localRestarts = (c.localRestarts || 0) + 1;
        prepareLocalPlayback(c, c.localEntry, pos);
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
    if ((nearInitialStart || positionSettled(c, assignment))
        && (exact?.copyEnd == null || mediaPos() < video.duration)) {
      c.resumeFromFallback = target == null && !c.detail;
      c.resumeDone = true;
      c.resumePending = null;
      c.unconfirmedSeek = undefined;
      c.exactResume = null;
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
  /** Loads the vendored hls.js on demand (only when the browser has no native HLS). */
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
  function destroyHls() {
    if (hls) { try { hls.destroy(); } catch (e) { /* ignore */ } hls = null; }
  }
  let hls = null;

  function setEngine(c, name) {
    c.engine = name;
    setAttr(player, 'data-engine', name || null);
    setText(notes.engine, '');
  }

  function startPlayback(c) {
    if(c.playIntent===false || c.exactResume || c.recoveryError){video.pause();return;}
    const selection=c.sourceGeneration||0, source=c.sourceKey;
    const p = video.play();
    if (p && p.catch) p.catch((error) => { if (c === cur && (c.sourceGeneration||0)===selection && c.sourceKey===source) { logPlaybackState(c,'state','play-rejected:'+(error?.name||'unknown'));c.needsClick = true; updateOverlay(); } });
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
    const nextSourceKey = pb.kind + ':' + pb.url_path;
    if (!c.sourceSet || c.sourceKey !== nextSourceKey) c.sourceInstance=Date.now().toString(36)+Math.random().toString(36).slice(2);
    c.stateEvents={};
    c.sourceSet = true;
    c.sourceKey = nextSourceKey;
    const selection=c.sourceGeneration||0, source=c.sourceKey;
    const ownsSource=()=>c===cur && (c.sourceGeneration||0)===selection && c.sourceKey===source;
    c.playbackEntry = pb.entry_id;
    sourceChoice.value=pb.entry_id||'';
    if(pb.local){
      c.localEntry=pb.entry_id;c.localAttempted=true;c.localGeneration=pb.generation;
      c.acceptedWindow = { job: pb.job_id, generation: pb.generation };
      c.win={job:pb.job_id,offset:pb.offset_seconds||0,until:pb.prepared_until,complete:!!pb.window_complete};
      // Attaching is not playing: keep the loading feedback until a frame is decoded.
      c.awaitingFrame=true;c.buffering=true;updateOverlay();
    } else {c.win=null;c.awaitingFrame=false;}
    c.seekTarget=null;
    c.playbackHeight = pb.height;
    video.defaultPlaybackRate = prefs.speed;
    const native = !!(video.canPlayType && video.canPlayType('application/vnd.apple.mpegurl'));
    c.directUrl = null;
    if (pb.kind !== 'hls') { setEngine(c, 'file'); c.directUrl = url; video.src = url; startPlayback(c); return; }
    if (native || M.isMock && !M.mockHlsJs) {
      c.hlsOk = true;
      setEngine(c, M.isMock && !native ? 'mock' : 'native HLS');
      c.directUrl = url; video.src = url; startPlayback(c); return;
    }
    // No native HLS (WebKitGTK, Chromium): fall back to the vendored hls.js, only now.
    c.hlsOk = false;
    c.loadingEngine = true;
    updateOverlay();
    loadHlsJs().then((Hls) => {
      if (!ownsSource()) return;
      c.loadingEngine = false;
      if (!Hls.isSupported()) throw new Error('this browser supports neither native HLS nor Media Source');
      destroyHls();
      hls = new Hls({ startPosition: 0, maxBufferLength: 30, maxMaxBufferLength: 60, backBufferLength: 30, lowLatencyMode: false, enableWorker: false });
      hls.on(Hls.Events.ERROR, (_e, data) => {
        if (!ownsSource() || !data || !data.fatal) return;
        c.mediaError = L.failureView('media_error');
        logFailureDetail(c, 'hls', c.mediaError, [data.type, data.details].filter(Boolean).join(' '));
        c.buffering = false;
        updateOverlay();
      });
      c.hlsOk = true;
      setEngine(c, 'hls.js');
      hls.loadSource(url);
      hls.attachMedia(video);
      startPlayback(c);
    }).catch((e) => {
      if (!ownsSource()) return;
      c.loadingEngine = false;
      c.mediaError = L.failureView('engine_unsupported');
      logFailureDetail(c, 'engine', c.mediaError, M.errText(e));
      updateOverlay();
    });
  }

  function ownsWindowStatus(c, pb) {
    if (c.localPreparing || c.windowOwnershipLost) return false;
    if (!c.acceptedWindow) return !pb?.local;
    return pb?.local && pb.job_id === c.acceptedWindow.job && pb.generation === c.acceptedWindow.generation;
  }

  function applyStatus(c, st) {
    if (c !== cur || !st || !ownsWindowStatus(c, st.playback)) return;
    const prev = c.status;
    c.status = st;
    rememberDuration(c, st.playback);
    if (st.completion_policy) c.completionPolicy = st.completion_policy;
    if (st.meta_state === 'ready' && (!prev || prev.meta_state !== 'ready' || prev.comments_count !== st.comments_count || prev.comments_loading && !st.comments_loading)) fetchDetail(c);
    renderMetaState(c);
    if (!c.commentsBusy) setHidden(W.commentsMore, !st.has_more_comments);
    const failure = L.playbackFailure(st);
    if (failure) {
      c.error = failure;
      if (c.sourceSet) video.pause();
      logFailureDetail(c, st.playback.local ? 'local_status' : 'status', failure, st.playback.error || st.playback.phase);
    } else {
      c.error = null;
      const pb = st.playback || {};
      if(pb.local && c.win && pb.job_id===c.win.job){          // keep the attached window's extent current
        c.win.until=pb.prepared_until;c.win.complete=!!pb.window_complete;c.localGeneration=pb.generation;
      }
      if(pb.local && !c.sourceSet && pb.state!=='error'){
        const seek = c.manualSeek;
        const backendTarget = Number.isFinite(pb.target_seconds) ? pb.target_seconds : null;
        const detailPosition = c.detail ? L.resumePosition(c.detail.position_seconds, originalDuration(c)) : null;
        const saved = seek?.target ?? c.resumeTarget ?? detailPosition ?? backendTarget;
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
      if (pb.ready && !c.sourceSet && !c.recoveryError) setSource(c, st);
    }
    updateOverlay();
    updateControls();
  }

  function pollLoop(c) {
    if (c !== cur) return;
    clearTimeout(c.pollTimer);
    const selection = c.sourceGeneration || 0;
    c.pollTimer = setTimeout(async () => {
      if (c !== cur || c.localPreparing || (c.sourceGeneration || 0) !== selection) return;
      const active = c.detail?.entries?.some(L.isActiveEntry);
      if ((active || c.resumeFromFallback) && Date.now() - c.detailAt > 3000) fetchDetail(c);
      if (c.windowOwnershipLost) {
        if (active) pollLoop(c);
        else c.pollTimer = null;
        return;
      }
      try {
        const st = await M.api('GET', '/api/watch/' + c.videoId);
        if (c.localEntry) {
          try {
            st.playback = await M.api('GET', '/api/entries/' + encodeURIComponent(c.localEntry) + '/playback');
          } catch (e) {
            if (e.status !== 404 || !c.acceptedWindow) throw e;
            st.playback = null; // No window remains for this entry; use the ownership watchdog.
          }
        } else if (c.explicitPlayback) st.playback = c.explicitPlayback;
        if (c !== cur || c.localPreparing || (c.sourceGeneration||0)!==selection) return;
        if (!ownsWindowStatus(c, st.playback)) {
          c.windowMismatchSince ??= Date.now();
          if (Date.now() - c.windowMismatchSince >= 4000) {
            c.error = L.failureView('media_error');
            c.windowOwnershipLost = true;
            c.pollTimer = null;
            updateOverlay();
            if (active) pollLoop(c);
            return;
          }
          c.pollDelayMs = 2000;
          pollLoop(c);
          return;
        }
        c.windowMismatchSince = null;
        applyStatus(c, st);
        if ((c.sourceGeneration || 0) !== selection) return;
        if (!needsWatchPoll(c) && !active) { c.pollTimer = null; return; }
        c.pollDelayMs = L.pollDelay(st);
      } catch (e) { if(c!==cur||(c.sourceGeneration||0)!==selection)return;c.pollDelayMs = 2000; }
      pollLoop(c);
    }, c.pollDelayMs || 700);
  }

  async function startWatch(c) {
    const selection=c.sourceGeneration||0;
    const seq = ++prepareSeq;
    try {
      await pendingStops.waitVideo(c.videoId);
      if(c!==cur||(c.sourceGeneration||0)!==selection)return;
      const st = await M.api('POST', '/api/watch/' + c.videoId + '?client=' + prepareClient + '&seq=' + seq);
      if (c !== cur || (c.sourceGeneration||0)!==selection) {
        if (st.playback?.local) stopLocalPlayback(st.playback.entry_id, st.playback.generation);
        return;
      }
      c.openingWatch = false;
      if (st.playback?.local) {
        const pb = st.playback;
        c.localEntry = pb.entry_id;
        c.localAttempted = true;
        c.localGeneration = pb.generation;
        c.acceptedWindow = { job: pb.job_id, generation: pb.generation };
      }
      applyStatus(c, st);
      if ((c.sourceGeneration||0) === selection && needsWatchPoll(c)) pollLoop(c);
    } catch (e) {
      if (c !== cur || (c.sourceGeneration||0)!==selection) return;
      c.openingWatch = false;
      c.windowOwnershipLost = true;
      c.error = L.failureView('unknown');
      logFailureDetail(c, 'status_poll', c.error, M.errText(e));
      updateOverlay();
      pollKick(c);
    }
  }

  async function fetchDetail(c) {
    try {
      const d = await M.api('GET', '/api/video/' + c.videoId);
      if (c !== cur) return;
      c.detail = d; c.detailAt = Date.now();
      renderDetail(c);
      maybeResume();
      pollKick(c);
    } catch (e) {
      if (c !== cur) return;
      c.detailAt = Date.now();
      if (!c.detail) { c.detailFailed = true; maybeResume(); }
    }
  }

  /* ------------------------------------------------------------------ detail rendering */

  function renderMetaState(c) {
    const st = c.status;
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
    setText(W.title, meta.title || e0.title || (c.status && c.status.meta_state === 'error' ? c.videoId : 'Loading...'));
    const chName = meta.channel || e0.channel || '';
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
    const active = !!c.detail?.entries?.some(L.isActiveEntry);
    if (c.windowOwnershipLost) return active;
    return active || c.resumeFromFallback || !!c.status && (!L.watchSettled(c.status) ||
      (c.status.playback?.local && !c.sourceSet && !c.error));
  }
  function pollKick(c) {
    if (c === cur && !c.openingWatch && !c.localPreparing && !c.pollTimer && needsWatchPoll(c)) { c.pollDelayMs = 700; pollLoop(c); }
  }
  function restartWatchPoll(c) {
    clearTimeout(c.pollTimer);
    c.pollTimer = null;
    pollKick(c);
  }

  let commentsSig = '';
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
    const sig = JSON.stringify(list);
    if (sig !== commentsSig) {
      commentsSig = sig;
      c.commentNodes = c.commentNodes || new Map();
      W.comments.replaceChildren(...(list.length ? list.map((cm) => {
        const key = cm.id || cm.author + ':' + cm.text;
        if (!c.commentNodes.has(key)) c.commentNodes.set(key, commentNode(cm, c, true));
        return c.commentNodes.get(key);
      })
        : [h('p', { class: 'muted comment-empty', text: c.status && c.status.meta_state === 'loading' ? 'Loading comments...' : 'No comments cached for this video.' })]));
    }
    if (c.detail && !c.commentsBusy) setHidden(W.commentsMore, !c.detail.has_more_comments);
  }

  async function loadComments(refresh) {
    const c = cur;
    if (!c) return;
    if (c.commentsBusy) return;
    c.commentsBusy = true;
    W.commentsMore.disabled = W.commentsRefresh.disabled = true;
    setText(W.commentsMsg, 'Loading...');
    try {
      const before = c.detail?.comments?.comments?.length || 0;
      const r = await M.api('POST', '/api/video/' + c.videoId + '/comments/more' + (refresh ? '?refresh=1' : ''));
      if (c !== cur) return;
      setText(W.commentsMsg, r && r.stored > before ? `${r.stored - before} more loaded` : (r?.has_more ? 'Page refreshed. Load more for the next page.' : 'No more comments'));
      if (c.status) c.status.has_more_comments = !!(r && r.has_more);
      setHidden(W.commentsMore, !(r && r.has_more));
      await fetchDetail(c);
    } catch (e) {
      if (c === cur) setText(W.commentsMsg, M.errText(e));
    } finally {
      c.commentsBusy = false;
      W.commentsMore.disabled = W.commentsRefresh.disabled = false;
    }
  }
  W.commentsMore.addEventListener('click', () => loadComments(false));
  W.commentsRefresh.addEventListener('click', () => loadComments(true));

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
    M.invoke('tab_open_video', { id: cur.tabId, video_id: videoId }).then(() => M.refreshTabs()).catch((e) => M.flash('error', M.errText(e)));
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
    setText(W.commentsMsg, ''); setText(W.cacheMsg, '');
    notice('');
    ctl.seek.value = '0';
    setHidden(keepPrompt.el, true); setHidden(ctl.cleanupPoint, true);
    root.scrollTop = 0;
  }

  async function loadQueue(c) {
    const tab=M.tabs.list.find(t=>t.id===c.tabId);
    let p=tab&&tab.playlist;
    if(!p&&tab?.url){const u=new URL(tab.url);const list=u.searchParams.get('list');if(list)p={list_id:list,index:u.searchParams.has('index')?Number(u.searchParams.get('index')):null};}
    c.queue=null; c.queueError=null; c.queueEmpty=false; W.queue.hidden=true;
    if(!p||!p.list_id)return;
    try {
      const qs=new URLSearchParams({list:p.list_id});
      if(c.videoId)qs.set('video',c.videoId);
      if(p.index!=null)qs.set('index',String(p.index));
      const data=await M.api('GET','/api/playlist?'+qs.toString());
      if(c!==cur)return;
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
        catch(e){if(c===cur){c.queueError=e;renderQueue(c);}}
      }
    }
    catch(e){if(c===cur){c.queueError=e;renderQueue(c);}}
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
  async function selectQueue(index){const c=cur,q=c&&c.queue,item=q&&q.items[index];if(!c||!item||item.available===false)return;try{await M.invoke('tab_open_video',{id:c.tabId,video_id:item.id,playlist:{list_id:q.list_id,index:index+1}});await M.refreshTabs();}catch(e){notice('Could not open playlist video: '+M.errText(e));}}
  function advanceQueue(direction, ended){const c=cur,q=c&&c.queue;if(!c||!q)return false;const i=window.MuninnQueue.next(q.items,q.index,direction);if(i==null){notice(ended?'End of available playlist items':'No more available playlist items');return false;}selectQueue(i);return true;}

  function begin(tab) {
    const c = {
      key: tab.id + ':' + tab.video_id, tabId: tab.id, videoId: tab.video_id || null, playlistOnly: !tab.video_id, gen: ++gen,
      status: null, openingWatch: !!tab.video_id, detail: null, detailAt: 0, detailFailed: false, error: null, mediaError: null,
      sourceSet: false, sourceKey: '', kind: null, hlsOk: true, resumeDone: false, needsClick: false, buffering: false,
      pollTimer: null, pollDelayMs: 700, noneSince: 0, beganAt: Date.now(), retrying: false, cacheBusy: false,
    };
    cur = c;
    resetUi();
    updateOverlay();
    updateControls();
    clearInterval(uiTimer);
    uiTimer = setInterval(updateControls, 500);
    if(c.videoId){fetchDetail(c);startWatch(c);}
    else {setText(W.title,'Loading playlist…');setText(W.commentsHead,'Playlist');setHidden(W.commentsMore,true);}
    loadQueue(c);
  }

  function leave() {
    const c = cur;
    if (!c) return;
    if(c.localEntry)stopLocalPlayback(c.localEntry,c.localGeneration);
    if (c.sourceSet) report();
    finishSeek(c, 'ignored', 'watch_closed');
    clearTimeout(c.seekTimer);
    stopReporter();
    clearEndSignal(c);
    cur = null;
    exitPip(); updateNowPlaying(); root.classList.remove('in-background');
    if(M.page || M.tabs.list.find(tab=>tab.id===M.tabs.active)?.face!=='watch')root.hidden=true;
    clearTimeout(c.pollTimer);
    clearInterval(uiTimer); uiTimer = null;
    if (fsEl()) { try { (document.exitFullscreen || document.webkitExitFullscreen).call(document); } catch (e) { /* ignore */ } }
    player.classList.remove('expanded');
    // Detach: only one player may exist, RAM stays bounded.
    try { video.pause(); } catch (e) { /* ignore */ }
    destroyHls();
    video.removeAttribute('src');
    video.load();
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
    const tab = { id: c.tabId, video_id: c.videoId };
    const position=c.recoveryPosition ?? c.exactResume?.target ?? (!c.resumeDone&&c.resumeTarget!=null ? c.resumeTarget : confirmedPosition(c));
    const playing=c.recoveryError || c.exactResume ? c.playIntent!==false : c.sourceSet&&video.currentSrc ? !video.paused : c.playIntent!==false;
    const verifiedDuration = finalFileDuration(c) ?? c.verifiedDuration;
    leave();
    begin(tab);
    cur.resumeTarget=position;cur.playIntent=playing;
    cur.declaredDuration = c.declaredDuration;
    cur.verifiedDuration = verifiedDuration;
    cur.terminal = c.terminal;
    if (c.recoveryPosition != null || c.exactResume) cur.exactResume = { target: position, deadline: Date.now() + SEEK_WAIT_MS };
    cur.retrying = true;
    updateOverlay();
  }

  let appliedPipMode=null;
  M.watch = {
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
        cur.background = true;
        updateNowPlaying();
        return;
      }
      const key = tab.id + ':' + tab.video_id;
      if (cur && cur.videoId === tab.video_id) {
        const returning = cur.background;
        cur.tabId = tab.id; cur.key = key; cur.background = false;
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
    video,                      // for tests
    state: () => cur,
  };
})();
