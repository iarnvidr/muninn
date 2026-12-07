'use strict';
const test=require('node:test'), assert=require('node:assert/strict'), vm=require('node:vm');
const fs=require('node:fs'),path=require('node:path');
const M=require('../pwa/model.js');
const source=fs.readFileSync(path.join(__dirname,'../pwa/app.js'),'utf8');
// Unit harness for the real application logic. This is not browser/PWA acceptance.
class Element {
  constructor(tag='div'){this.tag=tag;this.children=[];this.listeners={};this.attrs={};this.dataset={};this.hidden=false;this.value='';this.textContent='';this.classList={toggle(){}};this.currentTime=0;this.duration=12;}
  append(...nodes){for(const node of nodes)node.parent=this;this.children.push(...nodes);}
  replaceChildren(...nodes){for(const child of this.children)child.parent=null;this.children=[];this.append(...nodes);}
  remove(){if(this.parent)this.parent.children=this.parent.children.filter(child=>child!==this);this.parent=null;}
  setAttribute(k,v){this.attrs[k]=String(v);}
  getAttribute(k){return this.attrs[k]??null;}
  removeAttribute(k){delete this.attrs[k];if(k==='src')this.src=undefined;}
  addEventListener(name,fn){(this.listeners[name]??=[]).push(fn);}
  pause(){} load(){} focus(){} select(){}
  async play(){this.played=true;}
  async emit(name){for(const fn of this.listeners[name]||[])await fn({preventDefault(){}});}
}
const flatten=node=>[node,...node.children.flatMap(flatten)];
function deferred(){
  let resolve,reject;
  const promise=new Promise((yes,no)=>{resolve=yes;reject=no;});
  return {promise,resolve,reject};
}
async function app({complete=true,truncate=false,browseProbe=false,failAssetOnce=null,marked=false,missingInitial=[],search='',online=true,nativeHls=false,watchResponses=null,watchRequest=null,libraryRequest=null,hlsSupport=true,snapshots={},deferPage=false,deferSnapshot=false,deferFirstSnapshot=false,desktopResponse=null,feedsRequest=null,searchRequest=null,clientProxy=false,sourceResponse=new Response('',{status:404})}={}){
  const nodes=new Map();
  const get=id=>{if(!nodes.has(id)){const element=new Element();if(id==='#player')element.canPlayType=()=>nativeHls?'probably':'';nodes.set(id,element);}return nodes.get(id);};
  const picker=get('#source-picker');
  picker.children=[...['server','desktop'].map(source=>{const b=new Element('button');b.dataset.sourceChoice=source;b.textContent=source==='server'?'This server':'Desktop';return b;})];
  const siteButton=get('#pwa-toolbar-websites');
  siteButton.setAttribute('aria-pressed','false');
  siteButton.click=()=>{siteButton.clickCount=(siteButton.clickCount||0)+1;siteButton.setAttribute('aria-pressed','true');};
  const tabs=['browse','server','device','feeds','home','subscriptions'].map(view=>{const b=new Element('button');b.dataset.view=view;b.hidden=view==='browse';return b;});
  const head=new Element('head');
  head.append=(...elements)=>{
    head.children.push(...elements);
    for(const element of elements)element.remove=()=>{head.children=head.children.filter(child=>child!==element);};
    for(const element of elements)if(element.tag==='script'||element.tag==='link')queueMicrotask(()=>{
      const url=element.src||element.href;
      const failed=url===failAssetOnce;
      if(failed)failAssetOnce=null;
      for(const fn of element.listeners[failed?'error':'load']||[])fn();
    });
  };
  const bytes=new Uint8Array(64).fill(5);
  const entry={id:'test-entry',video_id:'aBcD_efg-12',title:'A saved video',channel:'A channel',status:complete?'complete':'downloading',size_bytes:64};
  const stored=new Map(),requests=[],events={},copied=[],saved=[],deviceCalls=[];
  let resolvePage,rejectPage,resolveSnapshot,rejectSnapshot,latestRequests=0;
  const pendingPage=new Promise((resolve,reject)=>{resolvePage=resolve;rejectPage=reject;});
  const pendingSnapshot=new Promise((resolve,reject)=>{resolveSnapshot=resolve;rejectSnapshot=reject;});
  let authed=true;
  const DB={
    list:async()=>[...stored.values()].map(x=>x.meta),get:async id=>stored.get(id)?.blob,
    save:async(e,blob)=>{saved.push(e.id);stored.set(e.id,{meta:{...e},blob});},
    clear:async()=>stored.clear(),remove:async id=>stored.delete(id),position:async()=>{}
  };
  for(const [method,run] of Object.entries(DB))DB[method]=(...args)=>{
    deviceCalls.push([method,...args]);
    return run(...args);
  };
  const navigator={onLine:online,storage:{estimate:async()=>({quota:1000000000,usage:0}),persist:async()=>true},clipboard:{writeText:async url=>copied.push(url)}};
  const hlsInstances=[];
  const context={document:{hidden:false,head,readyState:'interactive',
      querySelector:selector=>{
        if(selector==='meta[name="muninn-source-browser"]')return marked?{content:'enabled'}:null;
        if(selector==='meta[name="muninn-client-proxy"]')return clientProxy?{content:'enabled'}:null;
        if(selector==='link[href="/app/browser.css"]')return marked&&!missingInitial.includes('css')?{sheet:{}}:null;
        if(selector==='.muninn-discover')return marked&&!missingInitial.includes('discovery')?new Element():null;
        if(selector==='.remote-browser')return marked&&!missingInitial.includes('browser')?new Element():null;
        return selector.startsWith('#')?get(selector):{value:'720'};
      },
      querySelectorAll:()=>tabs,createElement:tag=>new Element(tag),dispatchEvent:()=>{},
      addEventListener:(name,fn)=>{events[name]=fn;}},
    navigator,location:{search},URLSearchParams,MuninnWebModel:M,MuninnWebStore:DB,Blob,AbortController,DOMException,
    Hls:hlsSupport?class{static isSupported(){return true;}constructor(){hlsInstances.push(this);}loadSource(url){this.url=url;}attachMedia(player){this.player=player;}destroy(){this.destroyed=true;}}:undefined,
    setTimeout:fn=>{queueMicrotask(fn);return 1;},clearTimeout:()=>{},
    CustomEvent:class{constructor(type,options){this.type=type;this.detail=options?.detail;}},
    URL:class extends URL{static createObjectURL(blob){assert.ok(blob instanceof Blob);return 'blob:device-copy';}static revokeObjectURL(){}},
    isSecureContext:true,confirm:()=>true,setInterval:()=>0,
    addEventListener:(type,fn)=>{events[type]=fn;},
    fetch:async(url,options={})=>{
      requests.push({url,options});
      if(!navigator.onLine)throw new Error('offline');
      if(url==='/browser/state')return browseProbe?
        Response.json({running:false,tabs:[],width:1280,height:800}):new Response('',{status:404});
      if(url==='/api/sources')return typeof sourceResponse==='function'?sourceResponse():sourceResponse;
      if(url==='/api/session'){
        if(options.method==='DELETE')authed=false;
        if(options.method==='POST')authed=true;
        return new Response(JSON.stringify(authed||options.method==='DELETE'?{ok:true}:{error:'unauthorized'}),{status:authed||options.method==='DELETE'?200:401});
      }
      if(url==='/api/library'&&libraryRequest){const response=libraryRequest(options);if(response)return response;}
      if(url==='/api/entries'||url==='/api/library')return Response.json([entry]);
      if(url==='/api/search')return searchRequest?searchRequest(options):Response.json({items:[{id:'aBcD_efg-12',title:'Search result'},{id:'B_video-1234',title:'Second result'}]});
      if(url.startsWith('/api/watch/')){if(watchRequest)return watchRequest(url,options);const next=watchResponses?.shift();return Response.json(next||{playback:{ready:true,kind:'hls',url:`${url}/playlist.m3u8`}});}
      if(url==='/api/ingest/playback'&&options.method==='POST')return Response.json({ok:true});
      if(url==='/media/aBcD_efg-12')return new Response(bytes,{headers:{'content-type':'video/mp4'}});
      if(url.startsWith('/desktop/api/')){
        const route=new URL(url,'https://muninn.test');
        if(options.method==='POST'&&options.headers?.['X-Muninn-Client']!=='pwa')return new Response('',{status:403});
        if(desktopResponse)return desktopResponse(route,options);
        if(route.pathname==='/desktop/api/feeds/latest')return desktopCapture(route.searchParams.get('kind'));
        if(['/desktop/api/library','/desktop/api/feeds'].includes(route.pathname))return Response.json([]);
        throw new Error('Unexpected Desktop route '+url);
      }
      if(url.startsWith('/api/feeds/latest?')){
        latestRequests++;
        const query=new URLSearchParams(url.split('?')[1]),kind=query.get('kind');
        if(!navigator.onLine)throw new Error('offline');
        if(deferPage&&query.has('offset'))return pendingPage;
        if(deferFirstSnapshot&&latestRequests===1)return pendingSnapshot;
        if(deferSnapshot&&latestRequests>1)return pendingSnapshot;
        const snapshot=typeof snapshots[kind]==='function'?snapshots[kind](query):snapshots[kind];
        if(snapshot instanceof Error)return Promise.reject(snapshot);
        return snapshot instanceof Response?snapshot:Response.json(snapshot||{snapshot:null});
      }
      if(url.startsWith('/api/feeds'))return feedsRequest?feedsRequest(url):Response.json([]);
      if(url==='/api/cache')return Response.json({entry:{...entry,status:'queued'}});
      if(url==='/media/test-entry')return new Response(truncate?bytes.subarray(0,20):bytes,{headers:{'content-length':'64','content-type':'video/mp4'}});
      throw new Error('Unexpected request '+url);
    }
  };
  context.window=context;
  vm.runInNewContext(source,context);
  if(marked)events.DOMContentLoaded?.();
  const flush=async()=>{for(let i=0;i<5;i++)await new Promise(resolve=>setImmediate(resolve));};
  await flush();
  const find=text=>flatten(get('#content')).find(e=>e.tag==='button'&&e.textContent===text);
  return {get,tabs,requests,stored,events,navigator,copied,saved,deviceCalls,entry,flush,find,head,hlsInstances,resolvePage,rejectPage,resolveSnapshot,rejectSnapshot};
}
test('YouTube snapshot views use distinct captures, labels, no-snapshot and unreachable states, and shared Desktop watch',async()=>{
  const home={snapshot:{id:'home-1',source:'Desktop account',captured_at:'2025-01-02T03:04:05Z',items:[{video_id:'aBcD_efg-12',title:'Home video',channel:'Home creator',source_url:'https://youtube.com/feed/home'}]},stale:true};
  const subscriptions={snapshot:{id:'subs-1',source:'Desktop account',captured_at:'2025-02-03T04:05:06Z',items:[{video_id:'B_video-1234',title:'Subscription video',channel:'Subscribed creator'}]},stale:false};
  const h=await app({snapshots:{home,subscriptions}});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/feeds/latest?kind=home'));
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent==='Home video'));
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent==='Stale capture'));
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent.includes('2025-01-02')));
  await h.find('Watch').emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method==='POST'));
  await h.tabs.find(t=>t.dataset.view==='subscriptions').emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/feeds/latest?kind=subscriptions'));
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent==='Subscription video'));
  assert.ok(!flatten(h.get('#content')).some(e=>e.textContent==='Home video'));
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent==='Latest capture'));
});
test('snapshot page response is discarded after switching views',async()=>{
  const home={snapshot:{id:'home-1',source:'YouTube Home',captured_at:'2025-01-02T03:04:05Z',items:[{video_id:'aBcD_efg-12',title:'Home video'}]},next_offset:10};
  const h=await app({snapshots:{home},deferPage:true});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  const more=h.find('More captured videos');assert.ok(more);
  const loading=more.emit('click');
  await h.tabs.find(t=>t.dataset.view==='server').emit('click');
  h.resolvePage(Response.json({snapshot:home.snapshot,items:[{video_id:'B_video-1234',title:'Late page'}]}));
  await loading;
  assert.ok(!flatten(h.get('#content')).some(e=>e.textContent==='Late page'));
});
test('snapshot page response is discarded when a newer capture loads for the same view and source',async()=>{
  const homeA={snapshot:{id:'home-A',source:'YouTube Home',captured_at:'2025-01-02',items:[{video_id:'aBcD_efg-12',title:'Snapshot A'}]},next_offset:10};
  const homeB={snapshot:{id:'home-B',source:'YouTube Home',captured_at:'2025-02-02',items:[{video_id:'B_video-1234',title:'Snapshot B'}]}};
  const h=await app({snapshots:{home:homeA},deferPage:true,deferSnapshot:true});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  const loading=h.find('More captured videos').emit('click');
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');
  h.resolveSnapshot(Response.json(homeB));
  await h.flush();
  h.resolvePage(Response.json({snapshot:homeA.snapshot,items:[{video_id:'C_video-1234',title:'Late snapshot A page'}]}));
  await loading;
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent==='Snapshot B'));
  assert.ok(!flatten(h.get('#content')).some(e=>e.textContent==='Late snapshot A page'));
});
test('late snapshot failure after leaving Home cannot replace the current view',async()=>{
  const h=await app({deferFirstSnapshot:true});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  await h.tabs.find(t=>t.dataset.view==='server').emit('click');
  const current=h.get('#content').children.map(e=>e.textContent).join(' ');
  h.rejectSnapshot(new Error('old snapshot failure'));await h.flush();
  assert.equal(h.get('#content').children.map(e=>e.textContent).join(' '),current);
  assert.ok(!h.get('#content').textContent?.includes('old snapshot failure'));
  assert.ok(!h.get('#notice').textContent.includes('old snapshot failure'));
});
test('late More failure cannot replace a newer capture or its notice',async()=>{
  const homeA={snapshot:{id:'home-A',source:'YouTube Home',items:[{video_id:'aBcD_efg-12',title:'Snapshot A'}]},next_offset:10};
  const homeB={snapshot:{id:'home-B',source:'YouTube Home',items:[{video_id:'B_video-1234',title:'Snapshot B'}]}};
  const h=await app({snapshots:{home:homeA},deferPage:true,deferSnapshot:true});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  const loading=h.find('More captured videos').emit('click');
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');
  h.resolveSnapshot(Response.json(homeB));await h.flush();
  h.rejectPage(new Error('old More failure'));await loading;
  assert.ok(flatten(h.get('#content')).some(e=>e.textContent==='Snapshot B'));
  assert.ok(!h.get('#content').textContent?.includes('old More failure'));
  assert.ok(!h.get('#notice').textContent.includes('old More failure'));
});
test('flat latest feed captures render for Home and Subscriptions with empty and 404 states',async()=>{
  const h=await app({snapshots:{home:{id:41,kind:'home',captured_at:'2025-03-04T05:06:07Z',source_title:'Real Home',stale:true,items:[{video_id:'aBcD_efg-12',title:'Flat Home'}]},subscriptions:{id:42,kind:'subscriptions',captured_at:1741064767,source_title:'Real Subs',stale:false,items:[{video_id:'B_video-1234',title:'Flat Subs'}]}}});
  await view(h,'home');await h.flush();
  assert.ok(rendered(h).some(e=>e.textContent==='Flat Home'));
  assert.ok(rendered(h).some(e=>e.textContent==='Source: Real Home'));
  assert.ok(rendered(h).some(e=>e.textContent==='Stale capture'));
  assert.ok(rendered(h).some(e=>e.textContent.includes('2025-03-04')));
  await view(h,'subscriptions');await h.flush();
  assert.ok(rendered(h).some(e=>e.textContent==='Flat Subs'));
  assert.ok(rendered(h).some(e=>e.textContent==='Captured: 1741064767'));
  assert.ok(rendered(h).some(e=>e.textContent==='Latest capture'));
  const empty=await app({snapshots:{home:{id:43,kind:'home',items:[]}}});
  await view(empty,'home');await empty.flush();
  assert.ok(rendered(empty).some(e=>e.textContent.startsWith('No items in this capture.')));
  const missing=await app({snapshots:{home:new Response('',{status:404})}});
  await view(missing,'home');await missing.flush();
  assert.ok(rendered(missing).some(e=>e.textContent.startsWith('No Home capture is available.')));
});
test('snapshot no-capture is distinct from unreachable source',async()=>{
  const empty=await app({snapshots:{home:{snapshot:null}}});
  await empty.tabs.find(t=>t.dataset.view==='home').emit('click');await empty.flush();
  assert.match(empty.get('#content').children.at(-1).textContent,/No Home capture/);
  assert.match(empty.get('#content').children.at(-1).textContent,/Open Muninn on your Mac to refresh Home/);
  const down=await app({online:false});
  await down.tabs.find(t=>t.dataset.view==='subscriptions').emit('click');await down.flush();
  assert.match(down.get('#content').children.at(-1).textContent,/unreachable/);
});
test('PWA search opens shared watch and refreshes authoritative Library without a device copy',async()=>{
  const h=await app();
  h.get('#search-query').value='Search result';
  await h.get('#search-form').emit('submit');await h.flush();
  const resultButton=[...h.get('#search-results').children][0];
  assert.ok(resultButton);
  await resultButton.emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/search'&&r.options.credentials==='same-origin'));
  assert.equal(JSON.parse(h.requests.find(r=>r.url==='/api/search').options.body).category,'videos');
  assert.ok(h.requests.some(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method==='POST'));
  assert.equal(h.hlsInstances.length,1);
  assert.equal(h.hlsInstances[0].url,'/api/watch/aBcD_efg-12/playlist.m3u8');
  assert.equal(h.get('#player').src,undefined);
  h.get('#player').currentTime=4;await h.get('#player').emit('timeupdate');
  assert.ok(h.requests.some(r=>r.url==='/api/ingest/playback'&&r.options.method==='POST'));
  assert.ok(!h.requests.some(r=>r.url.startsWith('/browser/')));
  assert.equal(h.get('#server-count').textContent,1);
  assert.equal(h.saved.length,0);
  assert.ok(!h.requests.some(r=>r.url==='/media/aBcD_efg-12'&&r.options.method==='GET'));
});
test('watch polling assigns the HLS source only once ready',async()=>{
  const h=await app({watchResponses:[
    {playback:{state:'pending',url:'/api/watch/aBcD_efg-12/playlist.m3u8'}},
    {playback:{state:'pending'}},{playback:{state:'pending'}},
    {playback:{state:'ready',url:'/api/watch/aBcD_efg-12/playlist.m3u8'}}
  ]});
  await h.find('Watch').emit('click');
  await h.flush();
  assert.equal(h.get('#player').src,undefined,'pending playback must not be assigned');
  await h.flush();
  assert.equal(h.get('#player').src,undefined);
  await h.flush();
  assert.equal(h.hlsInstances[0].url,'/api/watch/aBcD_efg-12/playlist.m3u8');
  assert.equal(h.requests.filter(r=>r.url==='/api/watch/aBcD_efg-12').length,4);
});
test('cancelled watch request errors are silent while current watch failures are visible',async()=>{
  let rejectFirst;
  const h=await app({watchRequest:(url,options)=>options.method==='POST'?new Promise((resolve,reject)=>{rejectFirst=reject;}):Response.json({playback:{ready:true,url:'/media/aBcD_efg-12'}})});
  const watching=h.find('Watch').emit('click');await h.flush();
  await h.get('#close-player').emit('click');
  const aborted=Object.assign(new Error('aborted'),{name:'AbortError'});rejectFirst(aborted);
  await watching;await h.flush();
  assert.equal(h.get('#notice').textContent,'');
  const current=await app({watchRequest:()=>Promise.reject(new Error('current watch failed'))});
  await current.find('Watch').emit('click');await current.flush();
  assert.match(current.get('#notice').textContent,/current watch failed/);
});
test('a rejected poll after closing Watch cannot show an error',async()=>{
  const poll=deferred();
  const h=await app({watchRequest:(url,{method})=>method==='POST'?Response.json({playback:{state:'pending'}}):poll.promise});
  const watching=h.find('Watch').emit('click');await h.flush();
  const pollRequest=h.requests.find(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method==='GET');
  assert.ok(pollRequest);
  await h.get('#close-player').emit('click');
  assert.equal(pollRequest.options.signal.aborted,true);
  poll.reject(new Error('late poll failure'));
  await watching;await h.flush();
  assert.equal(h.get('#notice').textContent,'');
  assert.equal(h.get('#player-panel').hidden,true);
});
test('a late poll cannot overwrite the newer Watch offset or duration',async()=>{
  const poll=deferred();
  const h=await app({watchRequest:(url,{method})=>{
    if(method==='GET')return poll.promise;
    if(url.endsWith('/aBcD_efg-12'))return Response.json({playback:{state:'pending'}});
    return Response.json({playback:{ready:true,url:'/media/second',offset_seconds:200,duration_seconds:900}});
  }});
  const watching=h.find('Watch').emit('click');await h.flush();
  const pollRequest=h.requests.find(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method==='GET');
  assert.ok(pollRequest);
  await h.get('#search-form').emit('submit');await h.flush();
  await h.get('#search-results').children[1].emit('click');
  assert.equal(pollRequest.options.signal.aborted,true);
  poll.resolve(Response.json({playback:{ready:true,url:'/media/first',offset_seconds:600,duration_seconds:3600}}));
  await watching;await h.flush();
  const player=h.get('#player');assert.equal(player.src,'/media/second');
  player.currentTime=8;await player.emit('timeupdate');await h.flush();
  const report=h.requests.find(r=>r.url==='/api/ingest/playback');
  assert.deepEqual(JSON.parse(report.options.body),{video_id:'B_video-1234',position_seconds:208,duration_seconds:900});
});
test('a superseded player.play rejection cannot show Video ready or start a refresh',async()=>{
  const playing=deferred();
  const h=await app({watchResponses:[{playback:{ready:true,url:'/media/first'}},{playback:{ready:true,url:'/media/second'}}]});
  const player=h.get('#player');
  player.play=()=>player.src==='/media/first'?playing.promise:Promise.resolve();
  const watching=h.find('Watch').emit('click');await h.flush();
  assert.equal(player.src,'/media/first');
  await h.get('#search-form').emit('submit');await h.flush();
  await h.get('#search-results').children[1].emit('click');
  assert.equal(player.src,'/media/second');
  const requestCount=h.requests.length;
  playing.reject(new Error('first play interrupted'));
  await watching;await h.flush();
  assert.equal(h.get('#notice').textContent,'');
  assert.equal(h.requests.length,requestCount);
});
test('a Watch refresh failure after closing the player cannot show Server unavailable',async()=>{
  const library=deferred();let refreshStarted=false,watchRead=false;
  const h=await app({libraryRequest:()=>{
    if(refreshStarted){watchRead=true;return library.promise;}
  }});
  refreshStarted=true;
  const watching=h.find('Watch').emit('click');await h.flush();
  assert.equal(watchRead,true);
  await h.get('#close-player').emit('click');
  library.reject(new Error('late library failure'));
  await watching;await h.flush();
  assert.equal(h.get('#notice').textContent,'');
  assert.equal(h.get('#player-panel').hidden,true);
});
test('a failed poll for the current Watch still shows its server error',async()=>{
  const h=await app({watchRequest:(url,{method})=>method==='POST'?Response.json({playback:{state:'pending'}}):
    Response.json({error:'current poll failed'},{status:503})});
  await h.find('Watch').emit('click');await h.flush();
  assert.equal(h.get('#notice').textContent,'current poll failed');
  assert.equal(h.get('#player').src,undefined);
});
test('a superseded Watch refresh cannot overwrite the newer Library',async()=>{
  const library=deferred();let reads=0;
  const h=await app({libraryRequest:()=>{
    ++reads;
    if(reads===2)return library.promise;
    if(reads===3)return Response.json([]);
  }});
  const watching=h.find('Watch').emit('click');await h.flush();
  assert.equal(reads,2);
  await h.get('#search-form').emit('submit');await h.flush();
  await h.get('#search-results').children[1].emit('click');
  assert.equal(reads,3);
  assert.equal(h.get('#server-count').textContent,0);
  library.resolve(Response.json([h.entry]));
  await watching;await h.flush();
  assert.equal(h.get('#server-count').textContent,0);
  assert.equal(h.get('#notice').textContent,'');
});
test('closing Watch leaves the displayed capture intact if its background reload fails',async()=>{
  const home={snapshot:{id:'home-1',items:[{video_id:'aBcD_efg-12',title:'Current capture'}]}};
  const h=await app({snapshots:{home},deferSnapshot:true});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  const content=()=>flatten(h.get('#content')).map(e=>e.textContent);
  const current=content();assert.ok(current.includes('Current capture'));
  await h.find('Watch').emit('click');await h.flush();
  assert.equal(h.requests.filter(r=>r.url==='/api/feeds/latest?kind=home').length,2);
  await h.get('#close-player').emit('click');
  h.rejectSnapshot(new Error('late Watch capture failure'));await h.flush();
  assert.deepEqual(content(),current);
  assert.equal(h.get('#notice').textContent,'');
});
test('terminal watch failure is visible and never assigns its URL',async()=>{
  const h=await app({watchResponses:[{playback:{state:'failed',url:'/media/aBcD_efg-12'}}]});
  await h.find('Watch').emit('click');await h.flush();
  assert.match(h.get('#notice').textContent,/Playback failed/);
  assert.equal(h.get('#player').src,undefined);
});
test('switching videos aborts the previous watch poll',async()=>{
  const h=await app({watchResponses:[{playback:{state:'pending'}},
    {playback:{ready:true,url:'/api/watch/B_video-1234/playlist.m3u8'}}]});
  await h.find('Watch').emit('click');await h.flush();
  h.get('#search-query').value='x';await h.get('#search-form').emit('submit');await h.flush();
  await h.get('#search-results').children[1].emit('click');await h.flush();
  const oldGets=h.requests.filter(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method!=='POST').length;
  await h.flush();
  assert.equal(h.requests.filter(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method!=='POST').length,oldGets);
});
test('direct media watch URL is assigned without HLS support',async()=>{
  const h=await app({hlsSupport:false,watchResponses:[{playback:{ready:true,url:'/media/aBcD_efg-12'}}]});
  await h.find('Watch').emit('click');await h.flush();
  assert.equal(h.get('#player').src,'/media/aBcD_efg-12');
});
test('HLS fallback leaves src unset; native HLS uses src without Hls',async()=>{
  const fallback=await app();
  await fallback.find('Watch').emit('click');await fallback.flush();
  assert.equal(fallback.get('#player').src,undefined);
  assert.equal(fallback.hlsInstances[0].url,'/api/watch/aBcD_efg-12/playlist.m3u8');
  const native=await app({nativeHls:true});
  await native.find('Watch').emit('click');await native.flush();
  assert.equal(native.get('#player').src,'/api/watch/aBcD_efg-12/playlist.m3u8');
  assert.equal(native.hlsInstances.length,0);
});
test('switching watched videos reports progress only for the current video',async()=>{
  const h=await app();
  await h.find('Watch').emit('click');await h.flush();
  h.get('#player').currentTime=4;
  h.get('#player').currentTime=7;
  // Start another watch directly through the search result.
  h.get('#search-query').value='x';await h.get('#search-form').emit('submit');await h.flush();
  const result=[...h.get('#search-results').children][1];
  await result.emit('click');await h.flush();
  h.requests.length=0;h.get('#player').currentTime=8;await h.get('#player').emit('timeupdate');await h.flush();
  const reports=h.requests.filter(r=>r.url==='/api/ingest/playback');
  assert.equal(reports.length,1);
  assert.equal(JSON.parse(reports[0].options.body).video_id,'B_video-1234');
});
test('watch progress reports source coordinates for resumed HLS and preserves legacy behavior',async()=>{
  const resumed=await app({watchResponses:[{playback:{ready:true,kind:'hls',url:'/watch.m3u8',offset_seconds:600,duration_seconds:3600}}]});
  await resumed.find('Watch').emit('click');await resumed.flush();
  resumed.get('#player').currentTime=12;await resumed.get('#player').emit('timeupdate');await resumed.flush();
  let report=resumed.requests.find(r=>r.url==='/api/ingest/playback');
  assert.deepEqual(JSON.parse(report.options.body),{video_id:'aBcD_efg-12',position_seconds:612,duration_seconds:3600});

  const legacy=await app();await legacy.find('Watch').emit('click');await legacy.flush();
  legacy.get('#player').currentTime=4;await legacy.get('#player').emit('timeupdate');await legacy.flush();
  report=legacy.requests.find(r=>r.url==='/api/ingest/playback');
  assert.deepEqual(JSON.parse(report.options.body),{video_id:'aBcD_efg-12',position_seconds:4,duration_seconds:12});
});
test('watch polling retains valid source metadata when later statuses omit or invalidate it',async()=>{
  const h=await app({watchResponses:[
    {playback:{state:'pending',offset_seconds:600,duration_seconds:3600}},
    {playback:{state:'pending',offset_seconds:NaN,duration_seconds:-1}},
    {playback:{ready:true,url:'/watch.m3u8',offset_seconds:'600',duration_seconds:'3600'}}
  ]});
  await h.find('Watch').emit('click');await h.flush();
  h.get('#player').currentTime=12;await h.get('#player').emit('timeupdate');await h.flush();
  const report=h.requests.find(r=>r.url==='/api/ingest/playback');
  assert.deepEqual(JSON.parse(report.options.body),{video_id:'aBcD_efg-12',position_seconds:612,duration_seconds:3600});
});
test('switching watched videos resets resumed playback offset',async()=>{
  const h=await app({watchResponses:[
    {playback:{ready:true,url:'/one.m3u8',offset_seconds:600,duration_seconds:3600}},
    {playback:{ready:true,url:'/two.m3u8'}}
  ]});
  await h.find('Watch').emit('click');await h.flush();
  h.get('#search-query').value='x';await h.get('#search-form').emit('submit');await h.flush();
  await h.get('#search-results').children[1].emit('click');await h.flush();
  h.requests.length=0;h.get('#player').currentTime=8;await h.get('#player').emit('timeupdate');await h.flush();
  const report=h.requests.find(r=>r.url==='/api/ingest/playback');
  assert.equal(JSON.parse(report.options.body).position_seconds,8);
});
test('Library Watch uses shared watch playback, HLS fallback, and reports progress',async()=>{
  const h=await app();
  assert.ok(h.find('Play from server'));
  await h.find('Play from server').emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method==='POST'));
  assert.ok(!h.requests.some(r=>r.url==='/media/aBcD_efg-12'));
  h.get('#player').currentTime=4;await h.get('#player').emit('timeupdate');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/ingest/playback'&&r.options.method==='POST'));
});
test('PWA saves a complete server file, then plays only its persisted device blob offline',async()=>{
  const h=await app();
  assert.ok(h.find('Save to device'));
  await h.find('Save to device').emit('click');await h.flush();
  assert.deepEqual(h.saved,['test-entry']);
  assert.equal(h.stored.get('test-entry').blob.size,64);
  assert.ok(h.find('Play local copy'));
  await h.find('Play local copy').emit('click');
  assert.equal(h.get('#player').src,'blob:device-copy');
  assert.equal(h.get('#player').played,true);
  h.navigator.onLine=false;h.events.offline();
  await h.tabs.find(t=>t.dataset.view==='device').emit('click');
  const before=h.requests.length;
  await h.find('Play local copy').emit('click');
  assert.equal(h.requests.length,before,'offline playback must not fetch any media or session');
  assert.equal(h.get('#player').src,'blob:device-copy');
  h.get('#player').currentTime=4;await h.get('#player').emit('timeupdate');
  assert.deepEqual(h.deviceCalls.filter(([method])=>method==='position'),[['position','test-entry',4]]);
});
test('PWA never offers partial server videos as playable or downloadable device copies',async()=>{
  const h=await app({complete:false});
  assert.equal(h.find('Save to device'),undefined);
  assert.equal(h.find('Play local copy'),undefined);
  assert.ok(h.find('Cancel server download'));
});
test('truncated device transfers do not create a playable record',async()=>{
  const h=await app({truncate:true});
  await h.find('Save to device').emit('click');await h.flush();
  assert.equal(h.stored.size,0);assert.deepEqual(h.saved,[]);
  assert.match(h.get('#notice').textContent,/Incomplete transfer/);
  assert.equal(h.find('Play local copy'),undefined);
});
test('URL queueing uses protected server API and logout clears downloaded device copies',async()=>{
  const h=await app();
  h.get('#url').value='https://youtu.be/aBcD_efg-12?si=tracking';
  await h.get('#queue-form').emit('submit');await h.flush();
  const req=h.requests.find(r=>r.url==='/api/cache');assert.ok(req);
  assert.equal(req.options.method,'POST');assert.equal(req.options.headers['X-Muninn-Client'],'pwa');
  assert.equal(JSON.parse(req.options.body).video_id,'aBcD_efg-12');
  assert.equal(JSON.parse(req.options.body).protect,true);
  await h.find('Copy video URL').emit('click');
  assert.deepEqual(h.copied,['https://www.youtube.com/watch?v=aBcD_efg-12']);
  await h.find('Save to device').emit('click');await h.flush();
  assert.equal(h.stored.size,1);
  await h.get('#logout').emit('click');await h.flush();
  assert.equal(h.stored.size,0);assert.equal(h.get('#login-panel').hidden,true);
  assert.ok(h.requests.some(r=>r.url==='/api/session'&&r.options.method==='DELETE'));
});

test('PWA never probes browser APIs and presents the honest empty Library state',async()=>{
  const h=await app({browseProbe:true});
  assert.ok(!h.requests.some(req=>req.url.startsWith('/browser/')));
  assert.equal(h.get('#view-title').textContent,'Library');
  await h.get('#search-form').emit('submit');await h.flush();
  assert.ok(h.requests.some(req=>req.url==='/api/search'));
  assert.ok(!h.requests.some(req=>req.url.startsWith('/browser/')));
  assert.equal(h.get('#search-panel').hidden,false);
});

test('legacy browser-recovery options never cause browser API requests',async()=>{
  const h=await app({browseProbe:false,marked:true});
  assert.ok(!h.requests.some(req=>req.url.startsWith('/browser/')));
});

test('legacy gateway markers do not trigger browser API requests',async()=>{
  const h=await app({marked:false,browseProbe:true});
  assert.ok(!h.requests.some(req=>req.url.startsWith('/browser/')));
  assert.equal(h.get('#view-title').textContent,'Library');
});
test('healthy gateway-stamped shell neither probes nor reloads mounted Browse assets',async()=>{
  const h=await app({marked:true,browseProbe:true});
  assert.equal(h.get('#view-title').textContent,'Browse');
  assert.equal(h.head.children.length,0);
  assert.ok(!h.requests.some(req=>req.url.startsWith('/browser/')));
  assert.equal(h.get('#pwa-toolbar-websites').clickCount,1,'healthy online startup opens websites once');
  await h.get('#refresh').emit('click');await h.flush();
  assert.equal(h.get('#pwa-toolbar-websites').clickCount,1,'Refresh does not reopen website mode');
});
test('normal tracked URL opens websites, explicit captured URL and offline startup do not',async()=>{
  for(const [search,online,expected] of [['?utm_source=chatgpt.com',true,1],['?browse=websites',true,1],['?browse=captured',true,0],['',false,0]]) {
    const h=await app({marked:true,browseProbe:true,search,online});
    assert.equal(h.get('#pwa-toolbar-websites').clickCount||0,expected);
    if(!online)assert.equal(h.get('#browser-host').hidden,true);
  }
});

const availableSource=()=>Response.json({source:'desktop',status:'available'});
function desktopCapture(kind,fields={},headers={}) {
  return Response.json({id:12,kind,captured_at:1234,stale:false,items:[],...fields},{headers});
}
const view=(h,kind)=>h.tabs.find(tab=>tab.dataset.view===kind).emit('click');
const pickSource=(h,choice)=>h.get('#source-picker').children.find(b=>b.dataset.sourceChoice===choice).emit('click');
const rendered=h=>flatten(h.get('#content'));
const desktopURLs=h=>h.requests.map(r=>r.url).filter(url=>url.startsWith('/desktop/'));

test('Desktop snapshots use distinct flat captures, numeric timestamps, and shared server Watch',async()=>{
  const id='aBcD_efg-12',otherId='B_video-123',title='<b>Desktop home</b>';
  const h=await app({sourceResponse:availableSource,desktopResponse:route=>{
    const kind=route.searchParams.get('kind');
    return kind==='home'?desktopCapture(kind,{stale:true,items:[{id:7,video_id:id,title,
      thumbnail:'/desktop/thumb/'+id,source_url:'https://youtu.be/'+otherId,status:'complete',url:'/media/untrusted'}]}):
      desktopCapture(kind,{id:13,captured_at:0,items:[{video_id:otherId,title:'Desktop subs',thumbnail:'https://example.test/cover'}]});
  }});
  await view(h,'home');await h.flush();
  assert.equal(h.get('#source-picker').hidden,false);
  await pickSource(h,'desktop');await h.flush();
  assert.deepEqual(desktopURLs(h),['/desktop/api/feeds/latest?kind=home']);
  assert.ok(rendered(h).some(e=>e.textContent===title));
  assert.ok(rendered(h).some(e=>e.textContent==='Captured: 1234'));
  assert.ok(rendered(h).some(e=>e.textContent==='Stale capture'));
  assert.equal(rendered(h).find(e=>e.tag==='img').src,'/desktop/thumb/'+id);
  assert.equal(h.find('Save to device'),undefined);
  await h.find('Copy video URL').emit('click');assert.deepEqual(h.copied,['https://www.youtube.com/watch?v='+id]);
  await h.find('Watch').emit('click');await h.flush();
  assert.deepEqual(h.requests.filter(r=>r.url.startsWith('/api/watch/')).map(r=>[r.url,r.options.method,r.options.body]),
    [['/api/watch/'+id,'POST',undefined]]);
  await view(h,'subscriptions');await h.flush();
  assert.equal(desktopURLs(h).at(-1),'/desktop/api/feeds/latest?kind=subscriptions');
  assert.ok(rendered(h).some(e=>e.textContent==='Desktop subs'));
  assert.ok(rendered(h).some(e=>e.textContent==='Captured: 0'));
  assert.ok(!rendered(h).some(e=>e.tag==='img'));
  assert.ok(rendered(h).some(e=>e.className==='pwa-empty-art'));
  await h.find('Download on server').emit('click');await h.flush();
  const queue=h.requests.find(r=>r.url==='/api/cache');
  assert.deepEqual(JSON.parse(queue.options.body),{video_id:otherId,quality:'720',protect:true});
  await view(h,'device');
  assert.equal(h.get('#source-picker').hidden,true);
  await view(h,'server');
  assert.equal(h.get('#source-picker').hidden,false);
  assert.equal(h.get('#source-picker').children[1].getAttribute('aria-pressed'),'true');
  await pickSource(h,'server');await h.flush();
  assert.equal(rendered(h).find(e=>e.tag==='img').src,'/thumb/'+id);
});
test('Desktop Watch reports server progress without touching device storage',async()=>{
  const id='aBcD_efg-12';
  const h=await app({sourceResponse:availableSource,
    desktopResponse:()=>desktopCapture('home',{items:[{video_id:id,title:'Desktop video'}]})});
  // Switching from a local copy with the same ID must still end local playback.
  h.stored.set(id,{meta:{...h.entry,id,position_seconds:0},blob:new Blob()});
  await h.get('#refresh').emit('click');await h.flush();
  await view(h,'device');await h.find('Play local copy').emit('click');
  assert.equal(h.get('#player').src,'blob:device-copy');
  await view(h,'home');await h.flush();
  await pickSource(h,'desktop');await h.flush();
  const before=h.deviceCalls.length;
  await h.find('Watch').emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/watch/'+id&&r.options.method==='POST'));
  const player=h.get('#player');player.currentTime=4.5;player.paused=false;
  await player.emit('timeupdate');await h.flush();
  const reports=h.requests.filter(r=>r.url==='/api/ingest/playback');
  assert.deepEqual(reports.map(r=>[r.options.method,JSON.parse(r.options.body)]),
    [['POST',{video_id:id,position_seconds:4,duration_seconds:12,paused:false}]]);
  assert.deepEqual(h.deviceCalls.slice(before),[],'Desktop Watch must not call DB.position or any device store method');
  assert.equal(h.stored.get(id).meta.position_seconds,0);
});
test('Desktop freshness labels prefer the capture over a conflicting envelope',async()=>{
  for(const wrapped of [false,true]){
    const h=await app({sourceResponse:availableSource,desktopResponse:route=>{
      const kind=route.searchParams.get('kind'),stale=kind==='home';
      const fields={id:12,kind,captured_at:1234,stale,items:[]};
      return wrapped?Response.json({snapshot:fields,stale:!stale}):desktopCapture(kind,{stale});
    }});
    await view(h,'home');await h.flush();
    await pickSource(h,'desktop');await h.flush();
    const labels=()=>rendered(h).map(e=>e.textContent).filter(text=>text==='Stale capture'||text==='Latest capture');
    assert.deepEqual(labels(),['Stale capture']);
    await view(h,'subscriptions');await h.flush();
    assert.deepEqual(labels(),['Latest capture']);
  }
});
test('Desktop latest distinguishes missing, empty, and retryable captures',async()=>{
  for(const [kind,response,expected] of [
    ['home',new Response('',{status:404}),'No Home capture is available. Open Muninn on your Mac to refresh Home.'],
    ['subscriptions',desktopCapture('subscriptions'),'No items in this capture. Open Muninn on your Mac to refresh Subscriptions.'],
    ['home',new Response('private upstream text',{status:503}),'Desktop capture is temporarily unavailable. Please retry.']
  ]){
    const h=await app({sourceResponse:availableSource,desktopResponse:()=>response});
    await view(h,kind);await h.flush();
    await pickSource(h,'desktop');await h.flush();
    assert.deepEqual(desktopURLs(h),['/desktop/api/feeds/latest?kind='+kind]);
    assert.ok(rendered(h).some(e=>e.textContent===expected));
    assert.ok(!rendered(h).some(e=>e.textContent.includes('private upstream text')));
    assert.equal(h.get('#notice').textContent,'');
    assert.equal(h.find('More captured videos'),undefined);
    assert.equal(h.get('#source-picker').hidden,false);
  }
});
test('Desktop paging pins numeric capture ID and uses each header cursor, not the body offset',async()=>{
  const h=await app({sourceResponse:availableSource,desktopResponse:(route,options)=>{
    assert.equal(options.cache,'no-store');
    const offset=route.searchParams.get('offset');
    return desktopCapture('home',{next_offset:999,items:[{video_id:'aBcD_efg-12',title:offset?'Page '+offset:'First page'}]},
      !offset?{'X-Next-Offset':'21'}:offset==='21'?{'X-Next-Offset':'41'}:{});
  }});
  h.get('#source-select').value='legacy filter';
  await view(h,'home');await h.flush();
  await pickSource(h,'desktop');await h.flush();
  const more=h.find('More captured videos');assert.ok(more);
  await Promise.all([more.emit('click'),more.emit('click')]);
  await h.find('More captured videos').emit('click');await h.flush();
  assert.deepEqual(desktopURLs(h),['/desktop/api/feeds/latest?kind=home','/desktop/api/feeds/12?offset=21','/desktop/api/feeds/12?offset=41']);
  assert.deepEqual(rendered(h).filter(e=>e.className==='library-card-title').map(e=>e.textContent),['First page','Page 21','Page 41']);
  assert.equal(h.find('More captured videos'),undefined);
});
test('Desktop 503 silently falls back to the server if the re-probe no longer finds Desktop',async()=>{
  for(const paging of [false,true]){
    let available=true;
    const h=await app({sourceResponse:()=>available?availableSource():new Response('',{status:404}),
      snapshots:{home:{snapshot:{id:'server-home',items:[{video_id:'aBcD_efg-12',title:'Server capture'}]}}},
      desktopResponse:route=>{
        if(paging&&!route.searchParams.has('offset'))return desktopCapture('home',{}, {'X-Next-Offset':'21'});
        available=false;
        return new Response('private upstream text',{status:503});
      }});
    await view(h,'home');await h.flush();
    await pickSource(h,'desktop');await h.flush();
    if(paging)await h.find('More captured videos').emit('click');
    await h.flush();
    assert.equal(h.get('#source-picker').hidden,true);
    assert.equal(h.get('#source-picker').children[0].getAttribute('aria-pressed'),'true');
    assert.deepEqual(h.requests.slice(-2).map(r=>r.url),['/api/sources','/api/feeds/latest?kind=home']);
    assert.ok(rendered(h).some(e=>e.textContent==='Server capture'));
    assert.ok(!rendered(h).some(e=>e.textContent.includes('Please retry')));
    assert.equal(h.get('#notice').textContent,'');
  }
});
test('an unavailable Desktop probe clears its capture and the server fallback survives closing Watch',async()=>{
  const probe=deferred();let probes=0;
  const h=await app({sourceResponse:()=>++probes===1?availableSource():probe.promise,
    deferSnapshot:true,
    desktopResponse:()=>desktopCapture('home',{items:[{video_id:'aBcD_efg-12',title:'Desktop capture'}]})});
  await view(h,'home');await h.flush();
  await pickSource(h,'desktop');await h.flush();
  const titles=()=>rendered(h).filter(e=>e.className==='library-card-title').map(e=>e.textContent);
  assert.deepEqual(titles(),['Desktop capture']);

  const watching=h.find('Watch').emit('click');await h.flush();
  assert.equal(probes,2);
  assert.equal(h.get('#player-panel').hidden,false);
  assert.deepEqual(titles(),['Desktop capture']);
  probe.resolve(Response.json({source:'desktop',status:'unavailable'}));
  await watching;await h.flush();
  assert.equal(h.get('#source-picker').hidden,true);
  assert.equal(h.get('#source-picker').children[0].getAttribute('aria-pressed'),'true');
  assert.equal(h.requests.filter(r=>r.url==='/api/feeds/latest?kind=home').length,2);
  assert.deepEqual(titles(),[],'Desktop cards must be cleared while the server response is pending');
  assert.ok(!rendered(h).some(e=>e.textContent==='Source: Desktop'));

  await h.get('#close-player').emit('click');
  assert.deepEqual(titles(),[]);
  h.resolveSnapshot(Response.json({snapshot:{id:'server-home',source:'Muninn',
    items:[{video_id:'B_video-123',title:'Server capture'}]}}));
  await h.flush();
  assert.deepEqual(titles(),['Server capture']);
  assert.equal(h.get('#player-panel').hidden,true);
  assert.equal(h.get('#source-picker').hidden,true);
});
test('Desktop latest and page successes and failures are discarded after switching to server',async()=>{
  for(const paging of [false,true])for(const fail of [false,true]){
    let resolveRead,rejectRead;
    const h=await app({sourceResponse:availableSource,
      snapshots:{home:{snapshot:{id:'server-home',items:[{video_id:'aBcD_efg-12',title:'Server capture'}]}}},
      desktopResponse:route=>paging&&!route.searchParams.has('offset')?desktopCapture('home',{}, {'X-Next-Offset':'21'}):
        new Promise((resolve,reject)=>{resolveRead=resolve;rejectRead=reject;})});
    await view(h,'home');await h.flush();
    await pickSource(h,'desktop');await h.flush();
    const pendingPage=paging?h.find('More captured videos').emit('click'):null;
    await h.flush();
    assert.equal(typeof resolveRead,'function');
    await pickSource(h,'server');await h.flush();
    const content=rendered(h).map(e=>e.textContent),requests=h.requests.length;
    assert.ok(content.includes('Server capture'));
    if(fail)rejectRead(new Error('late desktop failure'));
    else resolveRead(desktopCapture('home',{items:[{video_id:'aBcD_efg-12',title:'Late desktop capture'}]}));
    await pendingPage;await h.flush();
    assert.deepEqual(rendered(h).map(e=>e.textContent),content);
    assert.equal(h.get('#notice').textContent,'');
    assert.equal(h.requests.length,requests);
  }
});
test('A 503 re-probe from an old Desktop selection cannot hide the picker',async()=>{
  let probes=0,resolveProbe;
  const h=await app({sourceResponse:()=>++probes===1?availableSource():new Promise(resolve=>{resolveProbe=resolve;}),
    desktopResponse:()=>new Response('',{status:503})});
  await view(h,'home');await h.flush();
  await pickSource(h,'desktop');await h.flush();
  assert.equal(typeof resolveProbe,'function');
  await pickSource(h,'server');await h.flush();
  const requests=h.requests.length;
  resolveProbe(new Response('',{status:404}));await h.flush();
  assert.equal(h.get('#source-picker').hidden,false);
  assert.equal(h.requests.length,requests);
  assert.ok(rendered(h).some(e=>e.textContent.startsWith('No Home capture is available.')));
});
test('Desktop page is discarded after navigation or a newer capture of the same kind',async()=>{
  for(const nextView of ['subscriptions','home']){
    let resolvePage,homeReads=0;
    const h=await app({sourceResponse:availableSource,desktopResponse:route=>{
      if(route.searchParams.has('offset'))return new Promise(resolve=>{resolvePage=resolve;});
      const kind=route.searchParams.get('kind');
      if(kind==='home'&&++homeReads===1)return desktopCapture(kind,{}, {'X-Next-Offset':'21'});
      return desktopCapture(kind,{id:13,items:[{video_id:'aBcD_efg-12',title:'New capture'}]});
    }});
    await view(h,'home');await h.flush();
    await pickSource(h,'desktop');await h.flush();
    const pendingPage=h.find('More captured videos').emit('click');await h.flush();
    await view(h,nextView);await h.flush();
    assert.ok(rendered(h).some(e=>e.textContent==='New capture'));
    resolvePage(desktopCapture('home',{items:[{video_id:'aBcD_efg-12',title:'Old page'}]}));
    await pendingPage;
    assert.ok(!rendered(h).some(e=>e.textContent==='Old page'));
    assert.equal(h.get('#notice').textContent,'');
  }
});
test('This server keeps the same latest and paging URLs whether the picker is available or hidden',async()=>{
  for(const available of [false,true]){
    const snapshots={home:{snapshot:{id:'home/1',items:[{video_id:'aBcD_efg-12',title:'Server home'}]},next_offset:10},
      subscriptions:{snapshot:{id:'subs',items:[]}}};
    const h=await app({snapshots,sourceResponse:()=>available?availableSource():new Response('',{status:404})});
    h.get('#source-select').value='source &+ filter';
    const start=h.requests.length;
    await view(h,'home');await h.flush();
    assert.equal(h.get('#source-picker').hidden,!available);
    assert.equal(rendered(h).find(e=>e.tag==='img').src,'/thumb/aBcD_efg-12');
    await h.find('More captured videos').emit('click');await h.flush();
    await view(h,'subscriptions');await h.flush();
    assert.deepEqual(h.requests.slice(start).map(r=>r.url),[
      '/api/feeds/latest?kind=home&source=source+%26%2B+filter',
      '/api/feeds/latest?kind=home&snapshot_id=home%2F1&offset=10&source=source+%26%2B+filter',
      '/api/feeds/latest?kind=subscriptions&source=source+%26%2B+filter'
    ]);
  }
});
test('This server flat feed pages from validated X-Next-Offset and keeps envelope paging',async()=>{
  const h=await app({snapshots:{home:query=>{
    const offset=query.get('offset');
    if(offset==='21')return Response.json({id:12,kind:'home',items:[{video_id:'B_video-1234',title:'Server page'}]});
    if(offset==='10')return Response.json({snapshot:{id:12,kind:'home',items:[{video_id:'B_video-1234',title:'Envelope page'}]}});
    if(offset==='30'||offset==='1000001'||offset==='01')return new Response(JSON.stringify({id:12,kind:'home',items:[]}),{headers:{'X-Next-Offset':offset}});
    return new Response(JSON.stringify({id:12,kind:'home',items:[{video_id:'aBcD_efg-12',title:'Server first'}]}),{headers:{'X-Next-Offset':'21'}});
  }}});
  await view(h,'home');await h.flush();
  await h.find('More captured videos').emit('click');await h.flush();
  assert.ok(rendered(h).some(e=>e.textContent==='Server page'));
  assert.ok(h.requests.some(r=>r.url.includes('offset=21')));

  const invalid=await app({snapshots:{home:new Response(JSON.stringify({id:12,kind:'home',items:[]}),{headers:{'X-Next-Offset':'1000001'}})}});
  await view(invalid,'home');await invalid.flush();
  assert.equal(invalid.find('More captured videos'),undefined);

  const envelope=await app({snapshots:{home:{snapshot:{id:12,kind:'home',items:[{video_id:'aBcD_efg-12',title:'Envelope'}]},next_offset:10}}});
  await view(envelope,'home');await envelope.flush();
  await envelope.find('More captured videos').emit('click');await envelope.flush();
  assert.ok(envelope.requests.some(r=>r.url.includes('offset=10')));
});
test('Desktop source picker requires an exact available response and resets unavailable choices',async()=>{
  for(const response of [new Response('',{status:404}),new Response('',{status:401}),Response.json({source:'desktop',status:'other'})]) {
    const h=await app({sourceResponse:response});
    await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
    assert.equal(h.get('#source-picker').hidden,true);
  }
  const h=await app({sourceResponse:Response.json({source:'desktop',status:'available'})});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  const picker=h.get('#source-picker'),desktop=picker.children.find(b=>b.dataset.sourceChoice==='desktop');
  assert.equal(picker.hidden,false);
  await desktop.emit('click');
  assert.equal(desktop.getAttribute('aria-pressed'),'true');
});
test('offline reprobe invalidates a deferred available source probe',async()=>{
  let resolveProbe;
  const h=await app({sourceResponse:()=>new Promise(resolve=>{resolveProbe=resolve;})});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  h.navigator.onLine=false;h.events.offline();
  await h.flush();
  resolveProbe(Response.json({source:'desktop',status:'available'}));
  await h.flush();
  assert.equal(h.get('#source-picker').hidden,true);
  assert.equal(h.get('#source-picker').children.find(b=>b.dataset.sourceChoice==='server').getAttribute('aria-pressed'),'true');
});
test('Desktop selection scopes Feeds, Library and Search Muninn metadata while server actions remain unprefixed',async()=>{
  const id='aBcD_efg-12',tiktok='tt_7668090902816017671';
  const capture={id:7,kind:'home',captured_at:1741064767};
  const h=await app({sourceResponse:availableSource,desktopResponse:route=>{
    if(route.pathname==='/desktop/api/feeds/latest')return desktopCapture('home',{items:[]});
    if(route.pathname==='/desktop/api/library')return Response.json([{video_id:id,title:'Desktop library item',thumbnail:'/desktop/thumb/'+id}]);
    if(route.pathname==='/desktop/api/feeds')return Response.json([capture]);
    if(route.pathname==='/desktop/api/feeds/7')return Response.json({...capture,items:[{video_id:id,title:'Feed item'}]});
    if(route.pathname==='/desktop/api/search')return Response.json({items:[
      {id:tiktok,kind:'video',title:'Desktop hit'}, {id:'../bad',kind:'video',title:'Invalid video'},
      {id,kind:'channel',title:'Not a video'}]});
    throw new Error('Unexpected desktop route '+route.pathname);
  }});
  assert.equal(h.get('#source-picker').hidden,false);
  assert.ok(h.find('Save to device'),'the default Library still uses real server entries');
  await view(h,'feeds');await h.flush();
  await pickSource(h,'desktop');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/desktop/api/library'));
  assert.ok(h.requests.some(r=>r.url==='/desktop/api/feeds?limit=100'));
  await h.get('#feed-list').children[0].emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/desktop/api/feeds/7'));
  assert.ok(rendered(h).some(e=>e.textContent==='Feed item'));
  await view(h,'server');
  assert.ok(rendered(h).some(e=>e.textContent==='Desktop library item'));
  assert.equal(rendered(h).find(e=>e.tag==='img').src,'/desktop/thumb/'+id);
  assert.equal(h.get('#search-label').textContent,'Search Muninn · Desktop');
  const start=h.requests.length;
  h.get('#search-query').value='term';await h.get('#search-form').emit('submit');await h.flush();
  const [search]=h.requests.slice(start);
  assert.equal(search.url,'/desktop/api/search');
  assert.equal(search.options.method,'POST');
  assert.equal(search.options.headers['X-Muninn-Client'],'pwa');
  assert.deepEqual(JSON.parse(search.options.body),{query:'term',category:'videos'});
  assert.equal(search.options.redirect,'error');
  assert.equal(search.options.credentials,'same-origin');
  assert.equal(search.options.cache,'no-store');
  const results=h.get('#search-results');
  assert.deepEqual(results.children.map(e=>e.textContent),['Desktop hit']);
  await results.children[0].emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/watch/'+tiktok&&r.options.method==='POST'));
  assert.ok(!h.requests.some(r=>r.url.startsWith('/desktop/api/session')||r.url.startsWith('/desktop/api/cache')||r.url.startsWith('/desktop/api/watch')));
  await pickSource(h,'server');
  assert.equal(results.children.length,0);
  assert.equal(h.get('#search-label').textContent,'Search Muninn');
  await h.get('#search-form').emit('submit');await h.flush();
  assert.equal(h.requests.at(-1).url,'/api/search');
  assert.ok(h.find('Save to device'));
});

test('Desktop feed detail and Library do not join cached or matching IDs to server or device files',async()=>{
  const id='aBcD_efg-12',entryId='test-entry',capture={id:7,kind:'home',captured_at:1234};
  const item={id:entryId,video_id:id,status:'complete',size_bytes:64,media_url:'/media/unrelated-file',
    cached:{id:entryId},source_url:'https://youtu.be/B_video-123',error:'Not a projected field'};
  const h=await app({sourceResponse:availableSource,clientProxy:true,marked:true,
    feedsRequest:url=>Response.json(url==='/api/feeds/7'?{...capture,items:[item]}:[capture]),
    desktopResponse:route=>{
      switch(route.pathname){
        case '/desktop/api/feeds':return Response.json([capture,{...capture,id:'../7'},{...capture,id:8,kind:'search',query:'Example'}]);
        case '/desktop/api/feeds/7':return Response.json({...capture,source_url:'https://youtu.be/B_video-123',
          items:[{...item,title:'<em>Desktop feed metadata</em>',thumbnail:'/desktop/thumb/'+id}]});
        case '/desktop/api/library':return Response.json([
          {...item,title:'Desktop complete',thumbnail:'https://example.test/unexpected'},
          {...item,status:'failed',title:'Desktop failed',thumbnail:'/desktop/thumb/B_video-123'},
          {...item,status:'queued',title:'Desktop queued',thumbnail:'/thumb/'+id},
          {...item,video_id:'../bad',title:'Invalid ID',thumbnail:'/desktop/thumb/../bad'}]);
        default:throw new Error('Unexpected Desktop route '+route.pathname);
      }
    }});
  h.stored.set(entryId,{meta:h.entry,blob:new Blob()});
  await h.get('#refresh').emit('click');await h.flush();
  await view(h,'feeds');
  await h.get('#feed-list').children[0].emit('click');await h.flush();
  assert.ok(rendered(h).some(e=>e.textContent===h.entry.title),'This server still joins its own cached rows');
  await pickSource(h,'desktop');await h.flush();
  const list=h.get('#feed-list');
  assert.equal(list.children.length,2,'invalid Desktop feed IDs are not selectable');
  const filters=h.get('#feed-filters');
  await filters.children.find(e=>e.textContent==='YouTube · Search').emit('click');
  assert.equal(list.children.length,1);
  assert.match(list.children[0].textContent,/^Search: Example/);
  await filters.children.find(e=>e.textContent==='All').emit('click');
  await list.children[0].emit('click');await h.flush();
  assert.equal(list.children[0].getAttribute('aria-pressed'),'true');
  assert.ok(rendered(h).some(e=>e.textContent==='<em>Desktop feed metadata</em>'));
  assert.ok(!rendered(h).some(e=>e.textContent===h.entry.title));
  assert.equal(rendered(h).find(e=>e.tag==='img').src,'/desktop/thumb/'+id);
  assert.equal(h.find('Copy source URL'),undefined);
  assert.deepEqual(rendered(h).filter(e=>e.tag==='button').map(e=>e.textContent),['Watch','Copy video URL']);
  await h.find('Copy video URL').emit('click');
  assert.deepEqual(h.copied,['https://www.youtube.com/watch?v='+id]);
  await view(h,'server');
  assert.ok(rendered(h).some(e=>e.textContent==='Desktop complete'));
  assert.ok(rendered(h).some(e=>e.textContent==='Desktop failed'));
  assert.ok(rendered(h).some(e=>e.textContent==='Desktop queued'));
  assert.ok(!rendered(h).some(e=>e.tag==='img'||e.textContent==='Not a projected field'));
  const buttons=rendered(h).filter(e=>e.tag==='button').map(e=>e.textContent);
  assert.deepEqual(buttons,Array(3).fill(['Watch','Copy video URL']).flat());
  assert.ok(!h.requests.some(r=>r.url.startsWith('/media/')||r.url.startsWith('/desktop/media/')||r.url.startsWith('/api/entries/')));
  const afterDesktop=h.requests.length;
  await view(h,'device');
  assert.equal(h.get('#source-picker').hidden,true);
  assert.ok(h.find('Play local copy'));
  assert.ok(h.find('Remove copy'));
  assert.ok(rendered(h).some(e=>e.textContent===h.entry.title));
  await view(h,'browse');await h.flush();
  assert.equal(h.get('#source-picker').hidden,true);
  assert.equal(h.get('#browser-host').hidden,false);
  assert.ok(!h.requests.slice(afterDesktop).some(r=>r.url.startsWith('/desktop/')));
});

const malformedFeedKinds=[42,{toString:null},['home'],null,'__proto__','tiktok-unknown'];

test('Desktop feed list uses fixed fallback titles for malformed kinds and still renders valid rows',async()=>{
  const h=await app({sourceResponse:availableSource,desktopResponse:route=>Response.json(route.pathname==='/desktop/api/feeds'?
    [...malformedFeedKinds,'home'].map((kind,index)=>({id:index+1,kind,captured_at:null,source_title:'Not the fallback'})):[])});
  await view(h,'feeds');await pickSource(h,'desktop');await h.flush();
  assert.deepEqual(h.get('#feed-list').children.map(row=>row.textContent),[
    ...malformedFeedKinds.map(()=> 'Captured feed · time not recorded'),'Home · time not recorded'
  ]);
});

test('Desktop feed detail uses a fixed fallback for malformed kinds without losing the items',async()=>{
  const h=await app({sourceResponse:availableSource,desktopResponse:route=>{
    if(route.pathname==='/desktop/api/library')return Response.json([]);
    if(route.pathname==='/desktop/api/feeds')return Response.json(malformedFeedKinds.map((_,index)=>({id:index+1,kind:'home'})));
    const id=Number(route.pathname.split('/').at(-1));
    return desktopCapture(malformedFeedKinds[id-1],{id,source_title:'Not the fallback',
      items:[{video_id:'aBcD_efg-12',title:'Captured video '+id}]});
  }});
  await view(h,'feeds');await pickSource(h,'desktop');await h.flush();
  const list=h.get('#feed-list');
  for(let i=0;i<malformedFeedKinds.length;i++){
    await list.children[i].emit('click');await h.flush();
    assert.equal(list.children[i].getAttribute('aria-pressed'),'true');
    assert.deepEqual(rendered(h).filter(e=>e.tag==='h3'&&e.className!=='pwa-card-title').map(e=>e.textContent),['Captured feed']);
    assert.ok(rendered(h).some(e=>e.textContent==='Captured video '+(i+1)));
    assert.ok(!rendered(h).some(e=>e.className==='error'));
    assert.equal(h.get('#notice').textContent,'');
  }
});

test('Desktop availability loss restores server feeds and cancels pending metadata and search',async()=>{
  const detail=deferred(),search=deferred(),library=deferred();let available=true,desktopReads=0;
  const h=await app({sourceResponse:()=>available?availableSource():Response.json({source:'desktop',status:'unavailable'}),
    feedsRequest:()=>Response.json([{id:1,kind:'subscriptions',captured_at:1234}]),
    desktopResponse:route=>{
      switch(route.pathname){
        case '/desktop/api/feeds':return Response.json([{id:7,kind:'home',captured_at:1234}]);
        case '/desktop/api/library':++desktopReads;return library.promise;
        case '/desktop/api/feeds/7':return detail.promise;
        case '/desktop/api/search':return search.promise;
        default:throw new Error('Unexpected Desktop route '+route.pathname);
      }
    }});
  await view(h,'feeds');await pickSource(h,'desktop');await h.flush();
  assert.match(h.get('#feed-list').children[0].textContent,/^Home/);
  const loading=h.get('#feed-list').children[0].emit('click');await h.flush();
  h.get('#search-query').value='Desktop term';await h.get('#search-form').emit('submit');await h.flush();
  available=false;await h.get('#refresh').emit('click');await h.flush();
  assert.equal(h.get('#source-picker').hidden,true);
  assert.equal(h.get('#source-picker').children[0].getAttribute('aria-pressed'),'true');
  assert.match(h.get('#feed-list').children[0].textContent,/^Subscriptions/);
  assert.equal(h.get('#search-results').children.length,0);
  detail.resolve(desktopCapture('home',{id:7,items:[{title:'Stale feed detail'}]}));
  search.reject(new Error('Stale search error'));
  library.resolve(Response.json([{video_id:'aBcD_efg-12',title:'Stale library entry'}]));
  await loading;await h.flush();
  assert.equal(desktopReads,1);
  assert.ok(!rendered(h).some(e=>e.textContent==='Stale feed detail'));
  assert.equal(h.get('#search-results').children.length,0);
  assert.equal(h.get('#notice').textContent,'');
  await view(h,'server');
  assert.ok(h.find('Save to device'));
  assert.ok(!rendered(h).some(e=>e.textContent==='Stale library entry'));
});

test('Desktop metadata errors are retryable without exposing response text or changing source',async()=>{
  let retry=false;
  const h=await app({sourceResponse:availableSource,desktopResponse:route=>{
    if(route.pathname==='/desktop/api/feeds')return Response.json([]);
    if(route.pathname==='/desktop/api/library')return retry?Response.json([]):new Response('private response body',{status:503});
    if(route.pathname==='/desktop/api/search')return new Response('private response body',{status:503});
    throw new Error('Unexpected Desktop route '+route.pathname);
  }});
  await pickSource(h,'desktop');await h.flush();
  const message='Desktop metadata is temporarily unavailable. Please retry.';
  assert.ok(rendered(h).some(e=>e.textContent===message));
  assert.ok(!rendered(h).some(e=>e.textContent.includes('private response body')));
  h.get('#search-query').value='term';await h.get('#search-form').emit('submit');await h.flush();
  assert.equal(h.get('#search-results').children[0].textContent,message);
  assert.equal(h.get('#source-picker').children[1].getAttribute('aria-pressed'),'true');
  retry=true;await h.get('#refresh').emit('click');await h.flush();
  assert.ok(rendered(h).some(e=>e.textContent==='No videos in the Desktop library.'));
});

test('late search successes and failures cannot repopulate results after switching sources',async()=>{
  for(const startOnDesktop of [false,true]){
    const pending=deferred();
    const h=await app({sourceResponse:availableSource,
      searchRequest:()=>startOnDesktop?Response.json({items:[{id:'aBcD_efg-12',title:'Current server result'}]}):pending.promise,
      desktopResponse:route=>route.pathname==='/desktop/api/search'?
        (startOnDesktop?pending.promise:Response.json({items:[{id:'aBcD_efg-12',title:'Current Desktop result'}]})):Response.json([])});
    if(startOnDesktop)await pickSource(h,'desktop');
    h.get('#search-query').value='old';await h.get('#search-form').emit('submit');await h.flush();
    await pickSource(h,startOnDesktop?'server':'desktop');
    h.get('#search-query').value='new';await h.get('#search-form').emit('submit');await h.flush();
    if(startOnDesktop)pending.reject(new Error('Old Desktop error'));
    else pending.resolve(Response.json({items:[{id:'aBcD_efg-12',title:'Old server result'}]}));
    await h.flush();
    assert.deepEqual(h.get('#search-results').children.map(e=>e.textContent),
      [startOnDesktop?'Current server result':'Current Desktop result']);
    assert.equal(h.get('#notice').textContent,'');
  }
});
test('switching to This server aborts pending Desktop search Watch startup and discards a late ready response',async()=>{
  const id='aBcD_efg-12',pending=deferred();
  const h=await app({sourceResponse:availableSource,watchRequest:()=>pending.promise,
    desktopResponse:route=>Response.json(route.pathname==='/desktop/api/search'?{items:[{id,title:'Desktop result'}]}:[])});
  await pickSource(h,'desktop');
  h.get('#search-query').value='example';await h.get('#search-form').emit('submit');await h.flush();
  const watching=h.get('#search-results').children[0].emit('click');await h.flush();
  const request=h.requests.find(r=>r.url==='/api/watch/'+id&&r.options.method==='POST');
  assert.ok(request);
  assert.equal(request.options.signal.aborted,false);
  await pickSource(h,'server');
  assert.equal(request.options.signal.aborted,true);
  pending.resolve(Response.json({playback:{ready:true,url:'/media/'+id}}));
  await watching;await h.flush();
  assert.equal(h.get('#player-panel').hidden,true);
  assert.equal(h.get('#player').src,undefined);
  assert.equal(h.get('#playing-title').textContent,'');
  assert.equal(h.get('#notice').textContent,'');
});

test('leaving the Desktop Library aborts Watch polling before a late ready response can open the player',async()=>{
  const id='aBcD_efg-12',pending=deferred();
  const h=await app({sourceResponse:availableSource,
    desktopResponse:route=>Response.json(route.pathname==='/desktop/api/library'?[{video_id:id,title:'Desktop video'}]:[]),
    watchRequest:(_,options)=>options.method==='POST'?Response.json({playback:{state:'pending'}}):pending.promise});
  await pickSource(h,'desktop');await h.flush();
  const watching=h.find('Watch').emit('click');await h.flush();
  const poll=h.requests.find(r=>r.url==='/api/watch/'+id&&r.options.method==='GET');
  assert.ok(poll);
  await view(h,'device');
  assert.equal(poll.options.signal.aborted,true);
  pending.resolve(Response.json({playback:{ready:true,url:'/media/'+id}}));
  await watching;await h.flush();
  assert.equal(h.get('#player-panel').hidden,true);
  assert.equal(h.get('#player').src,undefined);
});

test('established Desktop Watch keeps playing across source and view changes',async()=>{
  const id='aBcD_efg-12',url='/media/'+id;
  const h=await app({sourceResponse:availableSource,watchResponses:[{playback:{ready:true,url}}],
    desktopResponse:route=>Response.json(route.pathname==='/desktop/api/library'?[{video_id:id,title:'Desktop video'}]:[])});
  await pickSource(h,'desktop');await h.flush();
  await h.find('Watch').emit('click');await h.flush();
  const request=h.requests.find(r=>r.url==='/api/watch/'+id&&r.options.method==='POST');
  assert.ok(request);
  for(const change of [()=>pickSource(h,'server'),()=>view(h,'device')]){
    await change();
    assert.equal(request.options.signal.aborted,false);
    assert.equal(h.get('#player-panel').hidden,false);
    assert.equal(h.get('#player').src,url);
    assert.equal(h.get('#playing-title').textContent,'Desktop video');
  }
});

test('Desktop source choice resets to This server when the source becomes unavailable',async()=>{
  let available=true;
  const h=await app({sourceResponse:()=>available?Response.json({source:'desktop',status:'available'}):Response.json({source:'desktop',status:'unavailable'})});
  await h.tabs.find(t=>t.dataset.view==='home').emit('click');await h.flush();
  const desktop=h.get('#source-picker').children.find(b=>b.dataset.sourceChoice==='desktop');
  await desktop.emit('click');
  available=false;await h.get('#refresh').emit('click');await h.flush();
  assert.equal(h.get('#source-picker').hidden,true);
  assert.equal(h.get('#source-picker').children.find(b=>b.dataset.sourceChoice==='server').getAttribute('aria-pressed'),'true');
});
