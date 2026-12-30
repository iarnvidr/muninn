// Shared social destinations for desktop and PWA.
(() => {
  'use strict';
  const M = window.Muninn;
  const el = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text) n.textContent = text;
    return n;
  };
  const button = (label, click, cls = '') => {
    const b = el('button', cls, label);
    b.type = 'button';
    b.onclick = click;
    return b;
  };
  const field = (type, hint) => {
    const input = el('input');
    input.type = type;
    input.placeholder = hint;
    input.setAttribute('aria-label', hint);
    return input;
  };
  const asset = (post, file) => M.url('/api/social/file/'+post.id+'/'+file);
  const providers = {instagram:'Instagram', tiktok:'TikTok'};
  const endpoint = source => '/api/social/'+source;
  function playerLink(kind,id) {
    const url=new URL('/ui/',M.boot?.public_origin || M.boot?.social_origin || location.origin);
    url.searchParams.set(kind,id);
    return url.href;
  }
  function copyButton(text,url,compact) {
    const b=button('', async()=>{
      try {
        await navigator.clipboard.writeText(url);
        b.classList.add('copied');
        name.textContent='Copied';
        setTimeout(()=>{name.textContent=caption;b.classList.remove('copied');},1800);
      } catch {
        // Keep a selectable URL available inside the current modal on WebKit.
        const input=field('text',text);
        input.readOnly=true;
        input.value=url;
        input.className='social-copy-value';
        b.after(input);
        input.focus();input.select();
        input.onblur=()=>input.remove();
      }
    },'social-copy');
    const caption=compact || text;
    const name=el('span','',caption);
    b.title=text;
    b.setAttribute('aria-label',text);
    b.append(M.icon('copy'),name);
    return b;
  }
  M.mediaLinks=(id,compact=false)=>{
    const group=el('div','social-links');
    group.append(copyButton('Copy Muninn link',playerLink('video',id),compact?'Muninn':'Muninn link'),
      copyButton('Copy original YouTube link','https://www.youtube.com/watch?v='+id,compact?'Original':'YouTube link'));
    return group;
  };
  function links(post,compact=false) {
    if(post.platform==='youtube') return M.mediaLinks(post.id,compact);
    const group=el('div','social-links');
    const source=providers[post.platform];
    if(!post.live || post.saved)group.append(copyButton('Copy Muninn link',playerLink('post',post.id),compact && 'Muninn'));
    group.append(copyButton('Copy original '+source+' link',post.url,compact && 'Original'));
    return group;
  }
  M.openMediaLink=async value=>{
    const ref=M.L.mediaLink(value,[location.origin,M.boot?.public_origin,M.boot?.social_origin].filter(Boolean));
    if(!ref)return false;
    try{
      if(ref.video)await M.openVideo(ref.video);
      else if(ref.post)await M.openPost(await M.api('GET','/api/social/post/'+ref.post));
      else {
        const {id}=await M.api('POST',endpoint(ref.platform)+'/add',{url:ref.url});
        await M.openPost({id,url:ref.url,platform:ref.platform,state:'pending',files:[]});
      }
    }catch(error){M.flashError(error);}
    return true;
  };

  const topics = post => [post.category,post.subcategory].filter(Boolean);
  async function send(source,action,body){
    try {await M.api('POST',endpoint(source)+'/'+action,body);return true;}
    catch(e){M.flashError(e);return false;}
  }
  let discussion;
  function commentsButton(post) {
    const count = Number.isSafeInteger(post.comment_count) ? ' · '+post.comment_count.toLocaleString() : '';
    return button('Comments'+count,()=>openComments(post),'social-comments-button');
  }
  function openComments(post) {
    if(discussion?.open)return;
    const sheet=discussion=el('dialog','social-comments');
    const request=new AbortController();
    sheet.onclose=()=>{request.abort();sheet.remove();if(discussion===sheet)discussion=null;};
    sheet.onclick=e=>{if(e.target===sheet)sheet.close();};
    document.body.append(sheet);
    renderComments(post,sheet,request.signal);
    sheet.showModal();
  }
  // Measure the actual workspace. The two navigation bars can independently take space.
  function sideDiscussion(host) {
    let post, panel, request, timer;
    function clear(){
      clearTimeout(timer);
      request?.abort();
      panel?.remove();
      panel=null;
      host.classList.remove('has-discussion');
    }
    function layout(){
      if(!post || host.clientWidth<740 || !host.isConnected){
        if(panel)clear();
        return;
      }
      if(panel)return;
      discussion?.close();
      host.classList.add('has-discussion');
      panel=el('aside','social-comments');
      panel.setAttribute('aria-label','Comments');
      panel.append(el('div','social-row','Comments'));
      host.append(panel);
      request=new AbortController();
      // Don't start provider requests for every clip that scrolls past.
      timer=setTimeout(()=>renderComments(post,panel,request.signal),350);
    }
    // Changing columns can change the host height. Keep layout writes outside
    // ResizeObserver delivery so WebKit doesn't drop other resize notifications.
    let frame;
    const observer=new ResizeObserver(()=>{
      cancelAnimationFrame(frame);
      frame=requestAnimationFrame(layout);
    });
    observer.observe(host);
    return {
      show(next){if(post!==next){clear();post=next;}layout();},
      dispose(){observer.disconnect();cancelAnimationFrame(frame);clear();post=null;}
    };
  }
  async function shortComments(id,parent,cursor,signal){
    const path='/api/video/'+id;
    const call=(method,url)=>M.api(method,url,undefined,{signal});
    if(parent){
      const page=await call('POST',path+'/comments/'+encodeURIComponent(parent)+'/replies'+(cursor?'?more=1':''));
      return {comments:(page.comments||[]).map(M.L.commentView),cursor:page.has_more};
    }
    let more;
    if(cursor)more=(await call('POST',path+'/comments/more')).has_more;
    else {
      // attachShort starts metadata collection. Read that work without starting another watch.
      for(let attempt=0;;attempt++){
        const status=await call('GET','/api/watch/'+id);
        if(status.comments_failed || status.meta_state==='error' || attempt>=15)throw Error('Comments unavailable');
        if(!status.comments_loading && status.meta_state==='ready')break;
        await new Promise(resolve=>setTimeout(resolve,800));
        if(signal.aborted)throw signal.reason;
      }
    }
    const detail=await call('GET',path);
    const comments=(detail.comments?.comments||[]).filter(c=>!c.is_reply).map(M.L.commentView);
    return {comments,total:detail.comments?.total,cursor:more??detail.has_more_comments};
  }
  function renderComments(post,sheet,signal) {
    const shorts=post.platform==='youtube';
    const label=shorts?'YouTube':providers[post.platform];
    sheet.setAttribute('aria-label',label+' comments');
    const header=el('div','social-row');
    const title=el('strong','','Comments');
    header.append(title);
    if(sheet.tagName==='DIALOG')header.append(button('Close',()=>sheet.close()));
    const body=el('div','social-discussion');
    body.tabIndex=0;
    sheet.replaceChildren(header,body);
    function thread(container,parent) {
      const list=el('div'), status=el('div','muted'), more=button('',load);
      const seen=new Set();
      let cursor=null;
      status.setAttribute('role','status');
      container.append(list,status,more);
      async function load(){
        more.hidden=true;
        status.textContent=parent?'Loading replies…':'Loading comments…';
        try {
          const result=shorts ? await shortComments(post.id,parent,cursor,signal) :
            await M.api('POST',endpoint(post.platform)+'/comments',{id:post.id,parent,cursor},{signal});
          if(signal.aborted || !sheet.isConnected)return;
          if(!parent && Number.isSafeInteger(result.total))title.textContent='Comments · '+result.total.toLocaleString();
          for(const item of result.comments){
            const key=item.id || JSON.stringify([item.author,item.time,item.text]);
            if(seen.has(key))continue;
            seen.add(key);
            const time=item.created?new Date(item.created*1000).toLocaleDateString():item.time||'';
            const article=window.MuninnComments.render({...item,time});
            if(!parent && item.replies){
              const nested=el('div','social-replies');
              nested.hidden=true;
              const name=item.replies.toLocaleString()+(item.replies===1?' reply':' replies');
              const toggle=button('View '+name,()=>{
                nested.hidden=!nested.hidden;
                toggle.setAttribute('aria-expanded',String(!nested.hidden));
                toggle.textContent=nested.hidden?'View '+name:'Hide replies';
                if(!nested.childElementCount)thread(nested,item.id);
              },'link');
              toggle.setAttribute('aria-expanded','false');
              article.append(toggle,nested);
            }
            list.append(article);
          }
          cursor=result.cursor;
          more.hidden=!cursor;
          more.textContent=parent?'Load more replies':'Load more comments';
          status.textContent=seen.size || cursor?'':parent?'No replies available.':'No comments yet.';
        } catch(e) {
          if(signal.aborted || !sheet.isConnected)return;
          status.textContent=e.status===409?'Library busy. Try again shortly.':
            e.status===410?'This post has expired. Reopen the feed to refresh it.':
            e.status===403?'Check your '+label+' sign-in in Library.':
            label+' couldn’t load '+(parent?'replies.':'comments.');
          more.textContent='Retry';
          more.hidden=false;
        }
      }
      load();
    }
    thread(body,null);
  }
  function detail(session,refresh) {
    const {tab,viewer,comments}=session;
    const post=tab.post;
      const label=providers[post.platform];
      viewer.setAttribute('aria-label',label+' post');
      const card = el('article');
      const head = el('div','social-row');
      const keep=button('',async()=>{
        keep.disabled=true;
        const kept=!post.kept;
        if(await send(post.platform,'keep',{id:post.id,kept})){
          post.kept=kept;
          updateKeep();
          M.flash('info',kept?'Kept in Library':'Keep mark removed. Post remains in Library.');
        }
        keep.disabled=false;
      },'post-keep');
      function updateKeep(){
        keep.classList.toggle('primary',!post.kept);
        keep.setAttribute('aria-pressed',String(!!post.kept));
        keep.textContent=post.kept?'Kept in library':'Keep';
        keep.title=post.kept?'Remove Keep mark and leave the post in Library':'Show this post under Kept in Library';
      }
      updateKeep();
      head.append(el('strong','',post.author || label),el('span','muted',label),keep,commentsButton(post));
      const frame = el('div','social-frame');
      const slides = el('div','social-row');
      function slide(index) {
        session.stopMedia();
        frame.classList.remove('portrait');
        tab.slide=index;
        const file = post.files[index];
        const video = file.endsWith('.mp4');
        const media = el(video ? 'video' : 'img');
        if(video) {
          media.playsInline=true;media.preload='auto';
          session.controls=new AbortController();
          frame.append(M.postVideo(media,session.controls.signal));
          media.onerror=()=>{if(media.isConnected)M.flash('error','Video unavailable. Try Refresh media.');};
          media.onloadedmetadata=()=>{
            frame.classList.toggle('portrait',media.videoHeight>media.videoWidth);
            if(tab.seconds && tab.seconds<media.duration)media.currentTime=tab.seconds;
          };
          media.ontimeupdate=()=>{tab.seconds=media.currentTime;};
        }
        else {
          media.alt=post.caption || label+' photo';
          frame.append(media);
        }
        media.src=asset(post,file);
        if(video)media.play().catch(()=>{});
        if(post.files.length>1) {
          const move = delta => slide((index+delta+post.files.length)%post.files.length);
          const step=delta=>{tab.seconds=0;move(delta);};
          slides.replaceChildren(button('Previous slide',()=>step(-1)),el('span','',(index+1)+' / '+post.files.length),button('Next slide',()=>step(1)));
        }
      }
      session.stopMedia=()=>{
        session.controls?.abort();
        const previous=frame.querySelector('video');
        if(previous){previous.pause();previous.removeAttribute('src');previous.load();}
        frame.replaceChildren();
      };
      if(post.files.length){slide(post.files[tab.slide]?tab.slide:0);card.append(frame,slides);}
      else card.append(el('p','',post.state==='pending'?'Preparing video…':'Media unavailable.'));
      card.append(head);
      if(post.caption)card.append(el('h1','w-title',post.caption));
      card.append(links(post,true));
      if(post.audio){
        const audio = el('audio');
        audio.controls=true;
        audio.preload='none';
        audio.src=asset(post,post.audio);
        card.append(audio);
      }
      if(post.category) card.append(el('small','muted',
        (post.classifier==='imported'?'Imported category · ':'Category · ')+topics(post).join(' / ')));
      if(post.error) card.append(el('p','',post.error));
      if(post.mealie){
        const recipe=post.mealie;
        card.append(el('small','muted',recipe.status==='drafted'?'Mealie · Drafted':'Mealie · Skipped'));
        if(recipe.status==='drafted' && /^https:\/\/recipes\.ginnungagaps\.xyz\//.test(recipe.url)){
          card.append(button(recipe.name || 'Open recipe',()=>{
            if (window.MuninnMobile) window.open(recipe.url,'_blank','noopener,noreferrer');
            else M.invoke('open_external',{url:recipe.url}).catch(M.flashError);
          }));
        }
      }
      if(post.transcript){
        const transcript=el('details');
        transcript.append(el('summary','','Transcript'),el('p','',post.transcript));
        card.append(transcript);
      }
      if(post.ocr){
        const text=el('details');
        text.append(el('summary','','Text on screen'),el('p','',post.ocr));
        card.append(text);
      }
      if(post.speech_state==='failed'||post.ocr_state==='failed')
        card.append(el('small','muted','Some processing failed. The server will retry automatically.'));
      else if(post.state==='ready' && !post.ocr_state)
        card.append(el('small','muted','Queued for analysis on the server.'));
      const edit = el('form','social-row');
      const tags = field('text','Tags, separated by commas');
      tags.value=post.tags;
      tags.maxLength=250;
      const save=el('button','primary','Save tags');
      edit.append(tags,save);
      edit.onsubmit=async e=>{
        e.preventDefault();
        const value=tags.value;
        if(await send(post.platform,'edit',{id:post.id,tags:value})){
          post.tags=value;
          M.flash('info','Tags saved');
        }
      };
      const tools=el('div','social-row');
      tools.append(button('Open on '+label,()=>{
        if(window.MuninnMobile)window.open(post.url,'_blank','noopener,noreferrer');
        else M.invoke('open_external',{url:post.url}).catch(M.flashError);
      }));
      if(post.state!=='pending') tools.append(button(post.files.length?'Refresh media':'Download',async()=>{
        if(await send(post.platform,'retry',{id:post.id})) refresh();
      }));
      card.append(edit,tools);
      viewer.replaceChildren(card);
      comments.show(post);
  }

  let current;
  M.postPlayer={
    sync(tab,host){
      if(current?.tab===tab || (!tab&&!current))return;
      if(current){
        clearTimeout(current.timer);
        current.comments.dispose();
        current.stopMedia?.();
        current.viewer.querySelectorAll('video,audio').forEach(n=>{n.pause();n.removeAttribute('src');n.load();});
        current.viewer.remove();
        discussion?.close();
        current=null;
      }
      if(!tab)return;
      const viewer=el('section','post-player');
      const session=current={tab,viewer,comments:sideDiscussion(viewer)};
      host.replaceChildren(viewer);
      host.scrollTop=0;
      const refresh=async()=>{
        if(current!==session)return;
        try{
          const post=await M.api('GET','/api/social/post/'+tab.post.id);
          if(current!==session)return;
          session.stopMedia?.();
          session.comments.show(null);
          tab.post=post;tab.url=post.url;
          tab.title=post.caption?.trim().slice(0,100)||post.author||providers[post.platform];
          M.refreshTabAppearance();
          if(post.state==='pending'){
            viewer.replaceChildren(el('p','muted','Preparing video…'));
            session.timer=setTimeout(refresh,1500);
          }else detail(session,refresh);
        }catch(e){
          if(current===session){
            session.stopMedia?.();session.comments.show(null);
            viewer.replaceChildren(el('p','',e.message),button('Retry',refresh));
          }
        }
      };
      if(tab.post.state==='pending'){
        viewer.append(el('p','muted','Preparing video…'));
        refresh();
      }else detail(session,refresh);
    },
    restart(){
      const node=current?.viewer.querySelector('video');
      if(node){node.currentTime=0;node.play().catch(()=>{});}
      else if(current){const {tab,viewer}=current,host=viewer.parentNode;this.sync(null);this.sync(tab,host);}
    }
  };

  M.socialLibrary = onChange=>{
    const root=el('div','library-sources');
    const message = el('p','social-status');
    message.setAttribute('role','status');
    let closed=false,timer,serial=0;
    function show(text){message.textContent=text;}
    const accounts=el('details','social-accounts');
    accounts.append(el('summary','','Accounts & sync'));
    const sources = Object.entries(providers).map(([key,title])=>{
      const row=el('div','social-row');
      const status=el('span','muted');
      const account=button('Sign in',()=>{
        if(window.MuninnMobile)window.open('/'+key+'/signin','_blank','noopener');
        else M.invoke('open_external',{url:source.signin}).catch(e=>show(String(e)));
      });
      const sync=button('Sync saved & liked',async()=>{if(await send(key,'sync',{}))load();});
      account.disabled=sync.disabled=true;
      row.append(M.icon(key),el('strong','',title),status,account,sync);
      accounts.append(row);
      const source={key,title,account,sync,status,posts:[]};
      return source;
    });
    async function load() {
      if(closed)return;
      clearTimeout(timer);
      const seq=++serial;
      let changed=false;
      await Promise.all(sources.map(async source=>{
        const path=endpoint(source.key);
        const revision=source.revision;
        try {
          const data=revision ? await M.api('POST',path+'/library',{revision}) : await M.api('GET',path);
          if(closed || seq!==serial)return;
          source.signin=data.signin;
          source.account.disabled=false;
          source.account.textContent=data.connected?'Manage account':'Sign in';
          source.sync.disabled=data.busy || !data.connected;
          source.busy=data.busy;
          source.status.textContent=data.status || (data.connected?'Connected · Syncs every 12 hours':'Signed out');
          source.error=false;
          if(!revision || revision!==data.revision){
            source.posts=data.posts;
            source.revision=data.revision;
            changed=true;
          }
        } catch(e) {
          if(closed || seq!==serial)return;
          source.status.textContent=e.message;
          source.error=true;
        }
      }));
      if(closed || seq!==serial)return;
      const errors=sources.filter(s=>s.error);
      show(errors.length?'Could not refresh '+errors.map(s=>s.title).join(' and ')+'. Check Accounts & sync.':'');
      if(changed)onChange(sources.flatMap(s=>s.posts).map(M.L.socialEntry));
      timer=setTimeout(load,sources.some(s=>s.busy)?3000:errors.length?15000:60000);
    }
    const form=el('form','social-row'), link=field('url','Muninn, YouTube, Instagram or TikTok link');
    const submit=el('button','primary','Open link');
    link.required=true;link.maxLength=2048;
    form.append(link,submit);
    form.onsubmit=async e=>{
      e.preventDefault();submit.disabled=true;
      if(!await M.openMediaLink(link.value.trim()))show('Enter a video or post link.');
      submit.disabled=false;
    };
    root.append(form,accounts,message);
    return {
      mount(container){container.append(root);window.addEventListener('focus',load);load();},
      unmount(){closed=true;clearTimeout(timer);window.removeEventListener('focus',load);}
    };
  };
  M.postCard=(post,browse)=>{
    const showPost=()=>M.openPost(post);
    const label=providers[post.platform];
    const poster=post.poster || post.files.find(f=>!f.endsWith('.mp4'));
    const img=poster?M.thumbImg(null,'row-thumb'):el('span','',label);
    if(poster){img.loading='lazy';img.src=asset(post,poster);}
    const title=post.caption || post.author || post.url;
    const sub=[label,post.author,post.kept?'Kept':'',...new Set([...post.labels,...topics(post),...post.tags.split(', ').filter(Boolean)])].filter(Boolean).join(' · ');
    const status=post.state==='pending'?'Queued':post.files.length>1?post.files.length+' slides':
      post.files.length?post.files[0].endsWith('.mp4')?'Video':'Photo':post.error?'Retry':'Link';
    if(browse){
      const tile=button('',showPost,'social-tile');
        const badge=el('span','social-source',label);
        badge.prepend(M.icon(post.platform));
        const cover=el('div','social-cover');
      if(poster)cover.append(img);
      cover.append(badge,el('small','',status));
      tile.append(cover,el('strong','',title),el('span','',sub));
      const card=el('article','social-card');
      card.append(tile,links(post,true));
      return card;
    }
    const row=el('tr','social-card-row');
    const add=(...nodes)=>{const cell=el('td');cell.append(...nodes);row.append(cell);};
    const cover=button('',showPost,'thumb-box sm');
    cover.setAttribute('aria-label','Open '+title);
    cover.append(M.icon(post.platform));
    if(poster)cover.append(img);
    const name=button(title,showPost,'link ell strong');
    name.title=title;
    const meta=el('div','ell line2',sub);
    meta.title=sub;
    add(cover);
    add(name,meta);
    add(status);add('—');add('Permanent');
    const actions=el('div','rowbtns');
    actions.append(button('Open',showPost,'small'),links(post,true));
    add(actions);
    return row;
  };
  async function attachShort(node,id,signal,detach){
    const path='/api/watch/'+id;
    let {playback}=await M.api('POST',path,undefined,{signal});
    for(let i=0;!playback?.ready && i<45;i++){
      if(signal.aborted || playback?.phase==='failed')break;
      await new Promise(resolve=>setTimeout(resolve,300));
      ({playback}=await M.api('GET',path+'?wait=1',undefined,{signal}));
    }
    if(signal.aborted)return;
    if(!playback?.ready)throw Error('Short unavailable');
    const url=M.L.mediaUrl(playback,M.origin,M.token);
    if(playback.kind==='hls' && !node.canPlayType('application/vnd.apple.mpegurl')){
      const Hls=await M.watch.loadHlsJs();
      if(signal.aborted)return;
      const engine=new Hls();
      detach(()=>engine.destroy());
      engine.on(Hls.Events.ERROR,(_,data)=>{if(data.fatal && !signal.aborted)node.onerror();});
      engine.loadSource(url);engine.attachMedia(node);
    }else node.src=url;
    node.play().catch(()=>{});
  }

  function socialPanel(){
    const label='Social';
    let selected,host,closed=false;
    const panes={instagram:el('div','mn-provider-feed'),tiktok:el('div','mn-provider-feed'),youtube:el('div','mn-provider-feed')};
    const feeds=new Map();
    const tabs=el('div','mn-provider-tabs');
    function select(mode) {
      if(!Object.hasOwn(panes,mode))return;
      if(selected===mode)return;
      feeds.get(selected)?.pause();
      selected=mode;
      for(const [key,pane] of Object.entries(panes))pane.hidden=key!==mode;
      for(const tab of tabs.children){
        const current=tab.dataset.mode===mode;
        tab.setAttribute('aria-selected',String(current));
        tab.tabIndex=current?0:-1;
      }
      lastFeed=mode;
      if(!feeds.has(mode))feeds.set(mode,watch(mode));
      else feeds.get(mode).resume();
      if(window.MuninnMobile)window.dispatchEvent(new Event('muninn-social-tab'));
    }
    function watch(platform) {
      const shorts=platform==='youtube';
      const feedPane=panes[platform];
      const liveName=shorts?'Shorts':platform==='instagram'?'Reels':'For You';
      const posts=[], dlg=el('section','reel-player reel-inline');
      const open=()=>!closed && dlg.isConnected;
      const visible=()=>open() && !document.hidden && !feedPane.hidden;
      dlg.setAttribute('aria-label',shorts?'YouTube Shorts':providers[platform]+' '+liveName);
      let controller,detach;
      const track=el('div','reel-track'), head=el('div','reel-head');
      const status=el('div','reel-status'), position=el('small');
      status.setAttribute('role','status');
      let active=-1, slide=0, sound=false, waiting=false, media, audio, frame, failed=false;
      const soundButton=button('Unmute',()=>{
        sound=!sound;
        if(media?.tagName==='VIDEO') media.muted=!sound;
        if(audio) {audio.muted=!sound;if(sound)audio.play().catch(()=>{});}
        soundButton.textContent=sound?'Mute':'Unmute';
      });
      head.append(position,soundButton);
      function move(delta) {
        const to=Math.max(0,Math.min(posts.length-1,active+delta));
        track.scrollTo({top:to*track.clientHeight,behavior:'smooth'});
      }
      const arrows=el('div','reel-arrows');
      for(const [delta,name] of [[-1,'Previous'],[1,'Next']]){
        const b=button(delta<0?'↑':'↓',()=>move(delta));
        b.setAttribute('aria-label',name+' post');
        arrows.append(b);
      }
      dlg.append(track,head,arrows,status);
      feedPane.append(dlg);
      const comments=sideDiscussion(feedPane);
      function stop(){
        controller?.abort();detach?.();detach=null;
        for(const n of [media,audio]) if(n){
          n.pause?.();n.removeAttribute('src');n.load?.();
        }
        media=audio=null;
        if(active>=0) track.children[active]?.replaceChildren();
      }
      let wasPlaying=false;
      function pause(){
        if((media?.tagName==='VIDEO' && !media.paused) || (audio && !audio.paused))wasPlaying=true;
        media?.pause?.();audio?.pause();
      }
      function resume(){
        if(!visible())return;
        if(active<0 && posts.length)activate(0);
        if(active>=0)track.scrollTop=active*track.clientHeight;
        if(wasPlaying && media?.tagName==='VIDEO')media.play().catch(()=>{});
        if(wasPlaying && audio && sound)audio.play().catch(()=>{});
        wasPlaying=false;
      }
      function visibility(){
        if(document.hidden)pause();
        else resume();
      }
      document.addEventListener('visibilitychange',visibility);
      function dispose(){
        document.removeEventListener('visibilitychange',visibility);
        document.removeEventListener('keydown',keys);
        cancelAnimationFrame(frame);
        comments.dispose();stop();dlg.remove();
      }
      function placeholders(batch) {
        for(const post of batch) track.append(el('section','reel-slide'));
      }
      async function morePosts(reset=false) {
        if(waiting || !open()) return;
        waiting=true;failed=false;
        status.textContent=posts.length?'Loading more…':'Opening '+liveName+'…';
        try{
          const data=await M.api('POST',endpoint(platform)+'/feed',shorts?{reset,seen:posts.slice(-100).map(p=>p.id)}:{reset},
            {signal:AbortSignal.timeout?.(45000)});
          if(!open()) return;
          const batch=data.posts.filter(item=>!posts.some(old=>old.id===item.id));
          if(!batch.length) throw Error('No new posts.');
          posts.push(...batch.map(post=>({...post,platform})));
          placeholders(batch);
          status.replaceChildren();
          if(active<0 && visible()) activate(0);
        }catch(e){
          failed=true;
          const message=e.name==='TimeoutError'?'Feed timed out. Try again.':e.message;
          status.replaceChildren(el('span','',message),button('Retry',()=>morePosts(true)));
        }finally{waiting=false;}
      }
      function activate(i,index=0) {
        if(!posts[i] || !visible()) return;
        stop();active=i;slide=index;
        const post=posts[i], box=track.children[i], file=post.files[index];
        const video=file.endsWith('.mp4');
        const node=media=el(video?'video':'img','reel-media');
        const footer=el('div','reel-footer'), tools=el('div','reel-tools');
        position.textContent=String(i+1);
        const caption=button(post.caption || '',()=>caption.classList.toggle('expanded'),'reel-caption');
        const state=el('div','reel-hint',video?'Loading…':'');
        const toggle=()=>{
          if(video) {
            if(node.paused) node.play().catch(()=>{state.textContent='Tap to play';});
            else node.pause();
          } else if(post.files.length>1) changeSlide(1);
        };
        const changeSlide=delta=>activate(i,(slide+delta+post.files.length)%post.files.length);
        if(video) {
          node.playsInline=true;node.loop=true;node.muted=!sound;node.preload='auto';
          node.onplaying=()=>{state.textContent='';};
          node.onpause=()=>{state.textContent='▶';};
          const seek=field('range','Seek');
          seek.min=0;seek.max=1000;seek.value=0;
          seek.oninput=()=>{if(node.duration)node.currentTime=node.duration*seek.value/1000;};
          node.ontimeupdate=()=>{if(node.duration)seek.value=1000*node.currentTime/node.duration;};
          footer.append(seek);
        } else {
          node.alt=post.author || label;
          if(post.audio){
            audio=el('audio');audio.loop=true;audio.muted=!sound;audio.src=asset(post,post.audio);
            box.append(audio);
            if(sound)audio.play().catch(()=>{});
          }
        }
        soundButton.disabled=!video && !audio;
        node.onclick=toggle;
        node.onerror=()=>{
          if(node!==media) return;
          state.replaceChildren(button('Retry playback',()=>activate(i,index)));
        };
        if(post.files.length>1){
          let touch;
          node.ontouchstart=e=>{touch=e.touches[0];};
          node.ontouchend=e=>{
            const end=e.changedTouches[0];
            if(!touch)return;
            const dx=end.clientX-touch.clientX;
            if(Math.abs(dx)>50 && Math.abs(dx)>Math.abs(end.clientY-touch.clientY))changeSlide(dx<0?1:-1);
          };
          tools.append(button('‹',()=>changeSlide(-1)),el('small','',(index+1)+' / '+post.files.length),
            button('›',()=>changeSlide(1)));
        }
        tools.append(button('Open in tab',async()=>{
          pause();
          if(shorts)await M.openVideo(post.id);
          else if(post.saved)await M.openMediaLink(playerLink('post',post.id));
          else await M.openMediaLink(post.url);
        }));
        tools.append(commentsButton(post));
        comments.show(post);
        {
          const save=button('Save to library',async()=>{
            save.disabled=true;
            if(shorts){
              try{
                await M.api('POST','/api/cache',{video_id:post.id,title:post.caption,quality:'480',protect:true});
                post.saved=true;
              }catch(e){M.flashError(e);}
            }else post.saved=await send(platform,'add',{url:post.url});
            if(post.saved)tools.querySelector('.social-links')?.replaceWith(links(post));
            save.textContent=post.saved?'Queued':'Retry save';save.disabled=post.saved;
          });
          if(post.saved){
            save.disabled=true;save.textContent='In library';
          }
          tools.append(save);
        }
        tools.append(links(post));
        const source=shorts?'YouTube Shorts':providers[post.platform];
        footer.prepend(el('strong','',post.author?'@'+post.author+' · '+source:source),caption,tools);
        box.append(node,state,footer);
        if(shorts){
          controller=new AbortController();
          attachShort(node,post.id,controller.signal,fn=>{detach=fn;}).catch(()=>{if(node===media)node.onerror();});
        }else{
          node.src=M.url('/api/social/stream/'+post.id+'/'+file);
          if(video)node.play().catch(()=>{if(node===media&&!node.error)state.textContent='Tap to play';});
        }
        if(i>=posts.length-3 && !failed)morePosts();
      }
      track.onscroll=()=>{
        cancelAnimationFrame(frame);
        frame=requestAnimationFrame(()=>{
          if(!visible() || !track.clientHeight)return;
          const i=Math.round(track.scrollTop/track.clientHeight);
          if(i!==active)activate(i);
        });
      };
      function keys(e){
        if(!visible() || discussion?.open || e.defaultPrevented || e.target.closest('input,textarea,select,.social-comments') ||
           (document.querySelector('dialog[open]')))return;
        if(['ArrowDown','ArrowUp','PageDown','PageUp'].includes(e.key)){
          e.preventDefault();e.stopPropagation();move(e.key.endsWith('Down')?1:-1);
        }
      }
        document.addEventListener('keydown',keys);
        morePosts(true);
        return {pause,resume,dispose};
    }
    return {
      select,
      mount(container,mode){
        host=container;
          host.classList.add('mn-provider-workspace');
          tabs.setAttribute('role','tablist');
          tabs.setAttribute('aria-label','Social');
          for(const [key,pane] of Object.entries(panes)){
            const tab=button(key==='youtube'?'YouTube Shorts':providers[key],()=>select(key));
            tab.prepend(M.icon(key==='youtube'?'play':key));
            tab.dataset.mode=key;
            tab.id='social-tab-'+key;
            tab.setAttribute('role','tab');
            pane.id='social-pane-'+key;
            pane.setAttribute('role','tabpanel');
            pane.setAttribute('aria-labelledby',tab.id);
            tab.setAttribute('aria-controls',pane.id);
            tabs.append(tab);
          }
          tabs.onkeydown=e=>{
            const buttons=Array.from(tabs.children);
            const i=buttons.indexOf(e.target), n=buttons.length;
            const next={ArrowLeft:(i+n-1)%n,ArrowRight:(i+1)%n,Home:0,End:n-1}[e.key];
            if(!Number.isInteger(next))return;
            e.preventDefault();buttons[next].focus();buttons[next].click();
          };
          host.append(tabs,...Object.values(panes));
        select(mode);
      },
      unmount(){
        if(window.MuninnMobile){
          const url=new URL(location.href);
          if(url.searchParams.get('library')==='social' || url.searchParams.has('feed')){
            url.searchParams.delete('feed');
            url.searchParams.delete('tab');
            url.searchParams.delete('library');
            url.searchParams.delete('post');
            history.replaceState(history.state,'',url);
          }
        }
        closed=true;
        discussion?.close();
        for(const feed of feeds.values())feed.dispose();
        host.classList.remove('mn-provider-workspace');
        tabs.remove();
        for(const pane of Object.values(panes))pane.remove();
      }
    };
  }
  let panel, lastFeed='instagram';
  M.pages.social={
    title:'Social',
    mount(host){
      panel=socialPanel();
      panel.mount(host,M.socialStart || lastFeed);
      M.socialStart=null;
    },
    showFeed(mode){panel?.select(mode || lastFeed);},
    unmount(){panel?.unmount();panel=null;}
  };
})();
