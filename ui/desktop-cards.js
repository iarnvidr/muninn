// Connected builds use the server account for personalized cards. Native
// browsing, the player, downloads and standalone installations stay local.
(() => {
  'use strict';
  const M = window.Muninn;
  const switcher = document.getElementById('renderer');
  const kinds = new Set(['home','subscriptions','search','channel']);
  let view, page, lastKey, wasLoading, serverFeed=false, session={state:'unknown'};
  const pause = ms => new Promise(resolve=>setTimeout(resolve,ms));
  const connected = () => M.boot?.server_youtube === true && !window.MuninnMobile;
  const personal = tab => connected() && ['home','subscriptions'].includes(tab.kind);
  const accountState = () => connected()
    ? M.api('GET','/api/social/youtube/session')
    : M.invoke('youtube_session_status');
  async function signIn() {
    if(!connected())return M.invoke('signin_popup');
    const state=await accountState();
    if(state.active)throw Error('The server sign-in window is already open.');
    await M.invoke('open_external',{url:state.signin});
  }
  async function refreshFeed(kind){
    if(!personal({kind}))throw Error('Only Home and Subscriptions use the server account.');
    const requested_at=Date.now();
    const data=await M.api('POST','/api/social/youtube/'+kind,{depth:0,refresh:true});
    if(!data.items?.length || data.youtube?.state!=='present')throw Error('No signed-in feed available.');
    await M.api('POST','/api/ingest/feed',{kind,items:data.items,
      source_url:'https://www.youtube.com/'+(kind==='home'?'':'feed/subscriptions')});
    return {requested_at};
  }
  M.serverYouTube={connected,accountState,signIn,refreshFeed};
  window.addEventListener('focus',async()=>{
    if(!serverFeed || !page || view.hidden || M.offline || M.settings?.offline_mode)return;
    const current=page;
    try {
      const state=await accountState();
      if(page!==current)return;
      const changed=state.state!==session.state || state.epoch!==session.epoch;
      session=state;
      if(changed && !state.active){lastKey=null;M.render();}
      else account(page.root);
    }catch{ /* The local browser remains available without the server. */ }
  });
  function matches(tab, doc) {
    if (!doc?.items?.length) return false;
    const url = new URL(tab.url);
    if (tab.kind === 'channel' && /^UC[\w-]{22}$/.test(doc.owner) && /^\/@[^/]+\/videos\/?$/.test(doc.path))
      return url.pathname.replace(/\/$/,'') === '/channel/'+doc.owner+'/videos' ||
        url.pathname.replace(/\/$/,'') === doc.path.replace(/\/$/,'');
    return doc.path.replace(/\/$/,'') === url.pathname.replace(/\/$/,'') &&
      (tab.kind !== 'search' || doc.query === url.searchParams.get('search_query'));
  }

  async function localCapture(tab) {
    if (['home','subscriptions'].includes(tab.kind)) {
      return M.api('GET','/api/feeds/latest?kind='+tab.kind).catch(()=>null);
    }
    const meta=await M.api('GET','/api/feeds?kind='+tab.kind+'&limit=40');
    const hit=meta.find(x=>x.kind===tab.kind && x.count &&
      (tab.kind==='search' ? x.query && x.query===tab.query :
        x.source_url && x.source_url.split('?')[0]===tab.url.split('?')[0]));
    return hit ? M.api('GET','/api/feeds/'+hit.id) : null;
  }

  function adapter(tab, key, refresh) {
    const seen=new Set();
    let depth=0,offset=0;
    return async ({id,more})=>{
      if(tab.kind==='channel' && tab.uploads_ref){
        const path='/api/channels/'+encodeURIComponent(tab.uploads_ref)+'/videos?source=uploads&offset=';
        try {
          const result=await M.api('GET',path+(more?offset:0)+(!more&&refresh?'&refresh=1':''));
          offset=result.next_offset;
          return {...result,channel:result.items?.[0]?.channel || tab.uploads_ref,more:offset!=null};
        } catch(error) {
          if(more)throw error;
          const saved=await localCapture(tab).catch(()=>null);
          if(!saved?.items?.length)throw error;
          return {items:saved.items,channel:tab.title || tab.uploads_ref,cached:true,more:false};
        }
      }
      if(personal(tab)){
        const result=await M.api('POST','/api/social/youtube/'+tab.kind,{depth:more?Math.min(depth+1,3):0});
        if(view.hidden || key!==lastKey)throw Error('Tab changed');
        depth=result.depth;
        session=result.youtube;
        if(page)account(page.root);
        return {...result,server:true};
      }
      const items=[];
      const add=rows=>{
        for(const row of rows||[]){
          if(!/^[\w-]{11}$/.test(row.video_id))continue;
          if(seen.has(row.video_id)){
            const existing=items.find(item=>item.video_id===row.video_id);
            if(existing)for(const field of ['published_text','channel','channel_id','creator_handle'])
              if(!existing[field] && row[field])existing[field]=row[field];
            continue;
          }
          seen.add(row.video_id);
          items.push(row);
        }
      };
      const snapshot=more ? null : await localCapture(tab).catch(()=>null);
      let cached=!!snapshot?.items?.length;
      if(cached)add(snapshot.items);
      let current=false,channel;
      const deadline=Date.now()+9000;
      for(let attempt=0;attempt<10 && Date.now()<deadline;attempt++){
        if(lastKey!==key || view.hidden)throw Error('Tab changed');
        const request=M.invoke('tab_cards',{id,more:more && attempt===0}).catch(()=>null);
        const doc=cached ? await Promise.race([request,pause(400)]) : await request;
        if(matches(tab,doc)){
          current=true;
          if(tab.kind==='channel')channel=doc.channel;
          add(doc.items);
        }
        // A hidden source view can receive the proxy capture before WebKit
        // lays out the grid. The first lookup often predates that response.
        if((more && attempt===2) || (!more && !items.length && tab.kind==='channel' && attempt%2===1)) {
          const next=await localCapture(tab).catch(()=>null);
          if(next?.items?.length){add(next.items);cached=true;}
        }
        if(items.length && (!more || attempt>0))break;
        await pause(450);
      }
      return {items,channel,cached:cached&&!current,failed:!cached&&!current,
        more:items.length>0 && seen.size<400};
    };
  }

  switcher.addEventListener('click',async e=>{
    const choice=e.target.closest('button')?.dataset.renderer;
    if(!choice || !M.boot?.local_cards)return;
    const target=choice==='cards';
    if(target===M.settings.youtube_cards)return;
    try{
      M.settings=await M.api('PUT','/api/settings',{youtube_cards:target});
      M.render();
    }catch(error){M.flashError(error);}
  });
  function account(root) {
    const btn=root.querySelector('.yt-account');
    if(!btn)return;
    if(serverFeed){
      btn.textContent=session.active?'Sign-in in progress…':
        session.state==='present'?'Manage server account':'Sign in on server';
      btn.disabled=!!session.active;
      btn.title='Home and Subscriptions use the YouTube session on the Muninn server';
      return;
    }
    btn.hidden=true;
  }
  let refreshTab;
  M.desktopCards={
    layout(height){if(view)view.style.top=height+'px';},
    display(tab, native) {
      const offered=!!(M.boot?.local_cards && native && tab?.face==='yt' && kinds.has(tab.kind));
      // Channel tabs always use Muninn, independently of the preference for ordinary browsing.
      const channel=offered && tab.kind==='channel';
      switcher.hidden=!offered || channel;
      const active=!!(offered && (channel || M.settings?.youtube_cards));
      if(!switcher.hidden)for(const button of switcher.children){
        button.setAttribute('aria-pressed',String((button.dataset.renderer==='cards')===active));
      }
      if(!active){
        if(view && !view.hidden){view.hidden=true;view.replaceChildren();page=null;lastKey=null;}
        return false;
      }
      if(!view){
        view=document.createElement('section');
        view.id='youtube-browse';
        view.className='view view-internal';
        view.setAttribute('aria-label','Browse YouTube');
        document.getElementById('content').prepend(view);
      }
      view.hidden=false;
      const key=tab.id+' '+tab.url;
      if(!page || key!==lastKey || (wasLoading && tab.state==='live')){
        lastKey=key;
        serverFeed=personal(tab);
        session={state:serverFeed?'unknown':'absent'};
        page=M.makeBrowseCards(tab,{
          capture:adapter(tab,key,refreshTab===tab.id), signIn:serverFeed ? signIn : null, updateAccount:account,
          session:()=>session
        });
        refreshTab=undefined;
        view.replaceChildren(page.root);
        view.scrollTop=0;
      }
      wasLoading=tab.state==='loading';
      return true;
    },
    invalidate(tab){lastKey=null;refreshTab=tab?.id;}
  };
})();
