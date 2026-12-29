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
  function postLink(id) {
    // Always start with a clean URL. The desktop WebView's location is local.
    const origin = M.boot?.public_origin || M.boot?.social_origin || location.origin;
    const url = new URL('/ui/',origin);
    url.searchParams.set('library','social');
    url.searchParams.set('post',id);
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
  function links(post,compact=false) {
    const group=el('div','social-links');
    const source=providers[post.platform];
    if(!post.live || post.saved)group.append(copyButton('Copy Muninn link',postLink(post.id),compact && 'Muninn'));
    group.append(copyButton('Copy original '+source+' link',post.url,compact && 'Original'));
    return group;
  }
  function socialPanel(standaloneLibrary=false) {
    const label='Instagram & TikTok';
    let requested=M.socialPost;
    M.socialPost=null;
    const root=el('section','social');
    const libraryPane=el('div','social-library');
    const panes={instagram:el('div','mn-provider-feed'),tiktok:el('div','mn-provider-feed'),library:libraryPane};
    const grid = el('div','social-grid');
    const message = el('p','social-status');
    message.setAttribute('role','status');
    const count = el('span','muted');
    const accounts=el('details','social-accounts');
    accounts.append(el('summary','','Accounts & sync'));
    const sources = Object.entries(providers).map(([key,title])=>{
      const row=el('div','social-row');
      const status=el('span','muted');
      const account=button('Sign in',()=>{
        if(window.MuninnMobile)window.open('/'+key+'/signin','_blank','noopener');
        else M.invoke('open_external',{url:source.signin}).catch(e=>show(String(e)));
      });
      const sync=button('Sync saved & liked',()=>send(key,'sync',{}));
      account.disabled=sync.disabled=true;
      row.append(M.icon(key),el('strong','',title),status,account,sync);
      accounts.append(row);
      const source={key,title,account,sync,status,posts:[]};
      return source;
    });
    const provider=el('select');
    provider.setAttribute('aria-label','Filter by platform');
    provider.add(new Option('Both platforms',''));
    for(const source of sources)provider.add(new Option(source.title,source.key));
    provider.onchange=()=>{limit=36;render();};
    const filters = el('div','social-row');
    const search = field('search','Search creators, captions, speech and screen text');
    const category = el('select');
    category.setAttribute('aria-label','Filter by category');
    category.onchange=()=>{limit=36;render();};
    const topics = post => [post.category,post.subcategory].filter(Boolean);
    const link = field('url','Paste an Instagram or TikTok link');
    const more = button('Show more',()=>{limit+=36; render();});
    const viewer = el('dialog','social-viewer');
    viewer.setAttribute('aria-label',label+' post');
    viewer.onclose = () => viewer.replaceChildren();
    viewer.onclick = e=>{if(e.target===viewer) viewer.close();};
    let rows = [], filter = 'All', limit = 36, timer, closed=false;
    let serial = 0;
    function show(text) { message.textContent = text; }
    let discussion;
    function commentsButton(post) {
      const count = Number.isSafeInteger(post.comment_count) ? ' · '+post.comment_count.toLocaleString() : '';
      return button('Comments'+count,()=>openComments(post),'social-comments-button');
    }
    function openComments(post) {
      const label=providers[post.platform];
      if(discussion?.open)return;
      const sheet=discussion=el('dialog','social-comments');
      sheet.setAttribute('aria-label',label+' comments');
      const header=el('div','social-row');
      const title=el('strong','','Comments');
      header.append(title,button('Close',()=>sheet.close()));
      const body=el('div','social-discussion');
      sheet.append(header,body);
      sheet.onclose=()=>{sheet.remove();if(discussion===sheet)discussion=null;};
      sheet.onclick=e=>{if(e.target===sheet)sheet.close();};
      document.body.append(sheet);
      sheet.showModal();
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
            const result=await M.api('POST',endpoint(post.platform)+'/comments',{id:post.id,parent,cursor});
            if(!sheet.open)return;
            if(!parent && Number.isSafeInteger(result.total))title.textContent='Comments · '+result.total.toLocaleString();
            for(const item of result.comments){
              if(seen.has(item.id))continue;
              seen.add(item.id);
              const time=item.created?new Date(item.created*1000).toLocaleDateString():'';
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
            if(!sheet.open)return;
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
    function detail(post) {
      const label=providers[post.platform];
      viewer.setAttribute('aria-label',label+' post');
      const card = el('article');
      const head = el('div','social-row');
      head.append(el('strong','',post.author || label),button('Close',()=>viewer.close()));
      const frame = el('div','social-frame');
      const slides = el('div','social-row');
      function slide(index) {
        const file = post.files[index];
        const video = file.endsWith('.mp4');
        const media = el(video ? 'video' : 'img');
        if (video) { media.controls=true; media.playsInline=true; media.preload='metadata'; }
        else media.alt=post.caption || label+' photo';
        media.src=asset(post,file);
        frame.replaceChildren(media);
        if(post.files.length>1) {
          const move = delta => slide((index+delta+post.files.length)%post.files.length);
          slides.replaceChildren(button('Previous',()=>move(-1)),el('span','',(index+1)+' / '+post.files.length),button('Next',()=>move(1)));
          let start;
          media.ontouchstart=e=>{start=e.touches[0];};
          media.ontouchend=e=>{
            if (!start || video) return;
            const dx=e.changedTouches[0].clientX-start.clientX;
            if(Math.abs(dx)>55 && Math.abs(dx)>Math.abs(e.changedTouches[0].clientY-start.clientY)) move(dx>0?-1:1);
          };
        }
      }
      card.append(head,links(post));
      if(post.files.length){slide(0);card.append(frame,slides);}
      card.append(commentsButton(post));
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
            else M.invoke('open_external',{url:recipe.url}).catch(e=>show(String(e)));
          }));
        }
      }
      card.append(el('p','',post.caption));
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
      edit.onsubmit=async e=>{e.preventDefault(); if(await send(post.platform,'edit',{id:post.id,tags:tags.value}))viewer.close();};
      const tools=el('div','social-row');
      tools.append(button('Open on '+label,()=>{
        if(window.MuninnMobile)window.open(post.url,'_blank','noopener,noreferrer');
        else M.invoke('open_external',{url:post.url}).catch(M.flashError);
      }));
      if(post.state!=='pending') tools.append(button(post.files.length?'Refresh media':'Download',()=>{
        viewer.close();send(post.platform,'retry',{id:post.id});
      }));
      card.append(edit,tools);
      viewer.replaceChildren(card);
      viewer.showModal();
    }
    let playing, host, filtered=[], selected;
    const feeds=new Map();
    const tabs=el('div','mn-provider-tabs');
    function select(mode) {
      if(!Object.hasOwn(panes,mode))return;
      if(selected===mode)return;
      feeds.get(selected)?.pause();
      clearTimeout(timer);
      selected=mode;
      for(const [key,pane] of Object.entries(panes))pane.hidden=key!==mode;
      for(const tab of tabs.children){
        const current=tab.dataset.mode===mode;
        tab.setAttribute('aria-selected',String(current));
        tab.tabIndex=current?0:-1;
      }
      if(mode==='library'){
        if(!rows.length)show('Opening your library…');
        load();
      }else{
        lastFeed=mode;
        if(!feeds.has(mode))feeds.set(mode,watch(null,mode));
        else feeds.get(mode).resume();
      }
      if(!standaloneLibrary && window.MuninnMobile)window.dispatchEvent(new Event('muninn-social-tab'));
    }
    function watch(start,platform) {
      const live = !start;
      const feedPane=panes[platform];
      const liveName=platform==='instagram'?'Reels':'For You';
      if (!live && playing) return;
      const posts = live ? [] : filtered.slice();
      const dlg = live ? el('section','reel-player reel-inline') : el('dialog','reel-player');
      const open=()=>!closed && (live ? dlg.isConnected : dlg.open);
      const visible=()=>open() && !document.hidden && (!live || !feedPane.hidden);
      dlg.setAttribute('aria-label',live?providers[platform]+' '+liveName:label+' library');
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
      if(!live)head.append(button('Close',()=>dlg.close()),el('strong','',label));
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
      if(live){
        feedPane.append(dlg);
      }else{
        playing=dlg;
        document.body.append(dlg);
        dlg.showModal();
      }
      function stop() {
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
        else if(live)resume();
      }
      document.addEventListener('visibilitychange',visibility);
      function dispose(){
        document.removeEventListener('visibilitychange',visibility);
        if(live)document.removeEventListener('keydown',keys);
        cancelAnimationFrame(frame);
        stop();dlg.remove();
        if(!live)playing=null;
      }
      if(!live)dlg.onclose=()=>{dispose();if(!closed)address();};
      function placeholders(batch) {
        for(const post of batch) track.append(el('section','reel-slide'));
      }
      async function morePosts(reset=false) {
        if(waiting || !open()) return;
        waiting=true;failed=false;
        status.textContent=posts.length?'Loading more…':'Opening '+liveName+'…';
        try{
          const data=await M.api('POST',endpoint(platform)+'/feed',{reset},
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
        position.textContent=live?String(i+1):(i+1)+' / '+posts.length;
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
        tools.append(commentsButton(post));
        if(live){
          const save=button('Save to library',async()=>{
            save.disabled=true;
            post.saved=await send(platform,'add',{url:post.url});
            if(post.saved)tools.querySelector('.social-links')?.replaceWith(links(post));
            save.textContent=post.saved?'Queued':'Retry save';save.disabled=post.saved;
          });
          if(post.saved){
            save.disabled=true;save.textContent='In library';
          }
          tools.append(save);
        } else tools.append(button('Details',()=>{
          node.pause?.();audio?.pause();detail(post);
        }));
        tools.append(links(post));
        const source=providers[post.platform];
        footer.prepend(el('strong','',post.author?'@'+post.author+' · '+source:source),caption,tools);
        if(!live)address(post.id);
        box.append(node,state,footer);
        node.src=live?M.url('/api/social/stream/'+post.id+'/'+file):asset(post,file);
        if(video)node.play().catch(()=>{if(node===media&&!node.error)state.textContent='Tap to play';});
        if(live && i>=posts.length-3 && !failed)morePosts();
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
        if(!visible() || discussion?.open || e.defaultPrevented || e.target.closest('input,textarea,select') ||
           (live && document.querySelector('dialog[open]')))return;
        if(['ArrowDown','ArrowUp','PageDown','PageUp'].includes(e.key)){
          e.preventDefault();e.stopPropagation();move(e.key.endsWith('Down')?1:-1);
        }
      }
      if(live){
        document.addEventListener('keydown',keys);
        morePosts(true);
        return {pause,resume,dispose};
      } else {
        dlg.onkeydown=keys;
        placeholders(posts);
        const i=Math.max(0,posts.indexOf(start));
        track.scrollTop=i*track.clientHeight;
        activate(i);
      }
    }
    function address(id) {
      if(!window.MuninnMobile)return;
      const url=new URL(location.href);
      url.searchParams.set('library','social');
      url.searchParams.delete('feed');
      if(!standaloneLibrary)url.searchParams.set('tab','library');
      if(id)url.searchParams.set('post',id);
      else url.searchParams.delete('post');
      history.replaceState(history.state,'',url);
    }
    function openPost(post){
      if(post.files.length)watch(post);
      else {
        address(post.id);
        viewer.addEventListener('close',()=>{if(!closed)address();},{once:true});
        detail(post);
      }
    }
    const playLibrary=button('Play library',()=>watch(filtered[0]));
    playLibrary.disabled=true;
    function render() {
      const query=search.value.toLowerCase().trim();
      const matches=rows.filter(r=>(!provider.value || r.platform===provider.value) &&
        (!category.value || r.category===category.value) &&
        (filter==='All' || (filter==='Downloaded' ? r.files.length :
        r.labels.includes(filter.toLowerCase()))) && (!query ||
        [r.author,r.caption,r.tags,r.transcript,r.ocr,...topics(r),r.url,r.mealie?.name,
          r.mealie && 'Mealie '+r.mealie.status].join(' ').toLowerCase().includes(query)));
      count.textContent=matches.length+' post'+(matches.length===1?'':'s');
      filtered=matches.filter(r=>r.files.length);
      playLibrary.disabled=!filtered.length;
      grid.replaceChildren();
      for(const post of matches.slice(0,limit)){
        const tile=button('',()=>openPost(post),'social-tile');
        const label=providers[post.platform];
        const badge=el('span','social-source',label);
        badge.prepend(M.icon(post.platform));
        const cover=el('div','social-cover');
        const poster=post.poster || post.files.find(f=>!f.endsWith('.mp4'));
        if(poster) {
          const img=el('img');
          img.alt='';img.loading='lazy';img.src=asset(post,poster);cover.append(img);
        } else cover.append(el('span','',post.files.length?'▶':label));
        cover.append(badge,el('small','',post.state==='pending'?'Queued':post.files.length>1?
          post.files.length+' slides':post.files.length?post.files[0].endsWith('.mp4')?'Video':'Photo':post.error?'Retry':'Link'));
        tile.append(cover,el('strong','',post.author || label),el('span','',post.caption || post.url),
          el('small','',[...new Set([...post.labels,...topics(post),...post.tags.split(', ').filter(Boolean)])].join(' · ')));
        const card=el('article','social-card');
        card.append(tile,links(post,true));
        grid.append(card);
      }
      if (!matches.length) grid.append(el('p','muted',rows.length?'No matching posts.':
        'Save a public link above, or sign in to bring in saved and liked posts.'));
      more.hidden=matches.length<=limit;
    }
    async function load() {
      if(selected!=='library' || closed)return;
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
      if(changed){
        rows=sources.flatMap(s=>s.posts).sort((a,b)=>b.created-a.created || a.id.localeCompare(b.id));
        const current=category.value;
        const counts=new Map();
        for(const row of rows) if(row.category) counts.set(row.category,(counts.get(row.category)||0)+1);
        category.replaceChildren(new Option('All categories',''));
        for(const name of [...counts.keys()].sort())
          category.add(new Option(name+' ('+counts.get(name)+')',name));
        if(counts.has(current)) category.value=current;
        render();
      }
      if(requested){
        const post=rows.find(row=>row.id===requested);
        if(post){
          requested=null;
          openPost(post);
        } else if(!errors.length){
          requested=null;
          address();
          show('Saved post unavailable in this library.');
        }
      }
      if(selected==='library')timer=setTimeout(load,sources.some(s=>s.busy)?3000:errors.length?15000:60000);
    }
    async function send(source,action,body) {
      try {
        await M.api('POST',endpoint(source)+'/'+action,body);
        if(selected==='library')await load();
        return true;
      }catch(e){if(selected!=='library')M.flashError(e);else show(e.message);return false;}
    }
    function focus(){if(!closed)load();}
    return {
      select,
      mount(container,mode){
        host=container;
        if(!standaloneLibrary){
          host.classList.add('mn-provider-workspace');
          tabs.setAttribute('role','tablist');
          tabs.setAttribute('aria-label','Social');
          for(const [key,pane] of Object.entries(panes)){
            const tab=button(providers[key] || 'Library',()=>select(key));
            tab.prepend(M.icon(key));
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
          host.append(tabs,panes.instagram,panes.tiktok);
        }
        const bar=el('div','social-row social-overview');
        bar.append(count,playLibrary);
        const note=el('p','social-retention','Saved and liked posts stay here permanently. Playback cleanup does not apply.');
        const form=el('form','social-row');
        const submit=el('button','primary','Save link');
        link.required=true;
        link.maxLength=2048;
        form.append(link,submit);
        form.onsubmit=async e=>{
          e.preventDefault();submit.disabled=true;
          const url=link.value.trim();
          const source=url.match(/^https:\/\/(?:[a-z0-9-]+\.)*(instagram|tiktok)\.com\//i)?.[1]?.toLowerCase();
          if(!source)show('Paste a direct Instagram or TikTok post link.');
          else if(await send(source,'add',{url})){
            link.value='';search.value='';category.value='';provider.value='';filters.firstChild.click();
          }
          submit.disabled=false;
        };
        search.oninput=()=>{limit=36;render();};
        for(const name of ['All','Saved','Liked','Links','Downloaded']){
          const b=button(name,()=>{
            filter=name;limit=36;
            for(const f of filters.children) f.setAttribute('aria-pressed',String(f===b));
            render();
          });
          b.setAttribute('aria-pressed',String(filter===name));
          filters.append(b);
        }
        const find=el('div','social-row social-find');
        find.append(search,provider,category);
        bar.prepend(filters);
        root.append(find,bar,form,accounts,note,message,grid,more,viewer);
        libraryPane.append(root);
        host.append(libraryPane);
        if(standaloneLibrary)address(requested);
        select(standaloneLibrary?'library':mode);
        window.addEventListener('focus',focus);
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
        closed=true;clearTimeout(timer);window.removeEventListener('focus',focus);
        discussion?.close();
        for(const feed of feeds.values())feed.dispose();
        playing?.close();viewer.close();host.classList.remove('mn-provider-workspace');
        tabs.remove();
        for(const pane of Object.values(panes))pane.remove();
      }
    };
  }
  let panel, lastFeed='instagram';
  M.socialLibrary=()=>socialPanel(true);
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
