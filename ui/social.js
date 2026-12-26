// Shared library for desktop and PWA.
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
  M.socialPanel = platform => {
    const label = platform === 'instagram' ? 'Instagram' : 'TikTok';
    const path = '/api/social/'+platform;
    const root = el('section','social');
    const grid = el('div','social-grid');
    const message = el('p','social-status');
    message.setAttribute('role','status');
    const count = el('span','muted');
    const account = button('Sign in', () => {
      if (window.MuninnMobile) window.open('/youtube/signin?platform='+platform, '_blank','noopener');
      else M.invoke('open_external',{url:signin}).catch(e=>show(String(e)));
    });
    const sync = button('Sync saved & liked',()=>send('sync',{}));
    const filters = el('div','social-row');
    const search = field('search','Search captions, creators, tags and transcripts');
    const link = field('url','Paste a '+label+' link');
    const more = button('Show more',()=>{limit+=36; render();});
    const viewer = el('dialog','social-viewer');
    viewer.setAttribute('aria-label',label+' post');
    viewer.onclose = () => viewer.replaceChildren();
    viewer.onclick = e=>{if(e.target===viewer) viewer.close();};
    let rows = [], filter = 'All', limit = 36, timer, closed=false, signin, revision;
    let serial = 0;
    function show(text) { message.textContent = text; }
    function detail(post) {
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
      card.append(head);
      if(post.files.length){slide(0);card.append(frame,slides);}
      if(post.error) card.append(el('p','',post.error));
      card.append(el('p','',post.caption));
      if(post.transcript){
        const transcript=el('details');
        transcript.append(el('summary','','Transcript'),el('p','',post.transcript));
        card.append(transcript);
      }
      const edit = el('form','social-row');
      const tags = field('text','Tags, separated by commas');
      tags.value=post.tags;
      tags.maxLength=250;
      const save=el('button','primary','Save tags');
      edit.append(tags,save);
      edit.onsubmit=async e=>{e.preventDefault(); if(await send('edit',{id:post.id,tags:tags.value}))viewer.close();};
      const tools=el('div','social-row');
      tools.append(button('Copy link',async()=>{
        try {await navigator.clipboard.writeText(post.url);tools.firstChild.textContent='Copied';}
        catch {tools.replaceChildren(el('p','',post.url));}
      }));
      if(post.state!=='pending') tools.append(button(post.files.length?'Refresh media':'Download',()=>{
        viewer.close();send('retry',{id:post.id});
      }));
      card.append(edit,tools);
      viewer.replaceChildren(card);
      viewer.showModal();
    }
    function render() {
      const query=search.value.toLowerCase().trim();
      const matches=rows.filter(r=>(filter==='All' || (filter==='Downloaded' ? r.files.length :
        r.labels.includes(filter.toLowerCase()))) && (!query ||
        [r.author,r.caption,r.tags,r.transcript,r.url].join(' ').toLowerCase().includes(query)));
      count.textContent=matches.length+' post'+(matches.length===1?'':'s');
      grid.replaceChildren();
      for(const post of matches.slice(0,limit)){
        const tile=button('',()=>detail(post),'social-tile');
        const cover=el('div','social-cover');
        const poster=post.poster || post.files.find(f=>!f.endsWith('.mp4'));
        if(poster) {
          const img=el('img');
          img.alt='';img.loading='lazy';img.src=asset(post,poster);cover.append(img);
        } else cover.append(el('span','',post.files.length?'▶':label));
        cover.append(el('small','',post.state==='pending'?'Queued':post.files.length>1?
          post.files.length+' slides':post.files.length?post.files[0].endsWith('.mp4')?'Video':'Photo':post.error?'Retry':'Link'));
        tile.append(cover,el('strong','',post.author || label),el('span','',post.caption || post.url),
          el('small','',post.labels.join(' · ')+(post.tags?' · '+post.tags:'')));
        grid.append(tile);
      }
      if (!matches.length) grid.append(el('p','muted',rows.length?'No matching posts.':
        'Save a public link above, or sign in to bring in saved and liked posts.'));
      more.hidden=matches.length<=limit;
    }
    async function load() {
      clearTimeout(timer);
      const seq=++serial;
      try {
        const data = await M.api('GET',path);
        if(closed || seq!==serial)return;
        signin=data.signin;
        account.disabled=false;
        account.textContent=data.connected?'Manage account':'Sign in';
        sync.disabled=data.busy || !data.connected;
        show(data.status || (data.connected?'Connected · Automatic sync every 12 hours':'Public links work without an account when '+label+' allows access.'));
        if (revision!==data.revision) {
          revision=data.revision;
          rows=data.posts;
          render();
        }
        timer=setTimeout(load,data.busy?3000:60000);
      }catch(e){if(!closed)show(e.message);}
    }
    async function send(action,body) {
      try {
        await M.api('POST',path+'/'+action,body);
        await load();
        return true;
      }catch(e){show(e.message);return false;}
    }
    function focus(){if(!closed)load();}
    return {
      mount(host){
        const bar=el('div','social-row');
        account.disabled=sync.disabled=true;
        bar.append(el('h2','h2',label),count,account,sync);
        const form=el('form','social-row');
        const submit=el('button','primary','Save link');
        link.required=true;
        link.maxLength=2048;
        form.append(link,submit);
        form.onsubmit=async e=>{
          e.preventDefault();submit.disabled=true;
          if(await send('add',{url:link.value.trim()})){link.value='';search.value='';filters.firstChild.click();}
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
        root.append(bar,form,message,search,filters,grid,more,viewer);
        host.append(root);
        window.addEventListener('focus',focus);
        show('Opening your library…');
        load();
      },
      unmount(){closed=true;clearTimeout(timer);window.removeEventListener('focus',focus);viewer.close();root.remove();}
    };
  };
})();
