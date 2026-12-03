'use strict';
const test=require('node:test'), assert=require('node:assert/strict'), vm=require('node:vm');
const fs=require('node:fs'),path=require('node:path');
const M=require('../pwa/model.js');
const source=fs.readFileSync(path.join(__dirname,'../pwa/app.js'),'utf8');
// Unit harness for the real application logic. This is not browser/PWA acceptance.
class Element {
  constructor(tag='div'){this.tag=tag;this.children=[];this.listeners={};this.attrs={};this.dataset={};this.hidden=false;this.value='';this.textContent='';this.classList={toggle(){}};this.currentTime=0;this.duration=12;}
  append(...nodes){this.children.push(...nodes);}
  replaceChildren(...nodes){this.children=nodes;}
  setAttribute(k,v){this.attrs[k]=String(v);}
  getAttribute(k){return this.attrs[k]??null;}
  removeAttribute(k){delete this.attrs[k];if(k==='src')this.src=undefined;}
  addEventListener(name,fn){(this.listeners[name]??=[]).push(fn);}
  pause(){} load(){} focus(){} select(){}
  async play(){this.played=true;}
  async emit(name){for(const fn of this.listeners[name]||[])await fn({preventDefault(){}});}
}
const flatten=node=>[node,...node.children.flatMap(flatten)];
async function app({complete=true,truncate=false,browseProbe=false,failAssetOnce=null,marked=false,missingInitial=[],search='',online=true}={}){
  const nodes=new Map();
  const get=id=>{if(!nodes.has(id))nodes.set(id,new Element());return nodes.get(id);};
  const siteButton=get('#pwa-toolbar-websites');
  siteButton.setAttribute('aria-pressed','false');
  siteButton.click=()=>{siteButton.clickCount=(siteButton.clickCount||0)+1;siteButton.setAttribute('aria-pressed','true');};
  const tabs=['browse','server','device','feeds'].map(view=>{const b=new Element('button');b.dataset.view=view;b.hidden=view==='browse';return b;});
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
  const stored=new Map(),requests=[],events={},copied=[],saved=[];
  let authed=true;
  const DB={
    list:async()=>[...stored.values()].map(x=>x.meta),get:async id=>stored.get(id)?.blob,
    save:async(e,blob)=>{saved.push(e.id);stored.set(e.id,{meta:{...e},blob});},
    clear:async()=>stored.clear(),remove:async id=>stored.delete(id),position:async()=>{}
  };
  const navigator={onLine:online,storage:{estimate:async()=>({quota:1000000000,usage:0}),persist:async()=>true},clipboard:{writeText:async url=>copied.push(url)}};
  const context={document:{hidden:false,head,readyState:'interactive',
      querySelector:selector=>{
        if(selector==='meta[name="muninn-source-browser"]')return marked?{content:'enabled'}:null;
        if(selector==='link[href="/app/browser.css"]')return marked&&!missingInitial.includes('css')?{sheet:{}}:null;
        if(selector==='.muninn-discover')return marked&&!missingInitial.includes('discovery')?new Element():null;
        if(selector==='.remote-browser')return marked&&!missingInitial.includes('browser')?new Element():null;
        return selector.startsWith('#')?get(selector):{value:'720'};
      },
      querySelectorAll:()=>tabs,createElement:tag=>new Element(tag),dispatchEvent:()=>{},
      addEventListener:(name,fn)=>{events[name]=fn;}},
    navigator,location:{search},URLSearchParams,MuninnWebModel:M,MuninnWebStore:DB,Blob,AbortController,DOMException,
    CustomEvent:class{constructor(type,options){this.type=type;this.detail=options?.detail;}},
    URL:class extends URL{static createObjectURL(blob){assert.ok(blob instanceof Blob);return 'blob:device-copy';}static revokeObjectURL(){}},
    isSecureContext:true,confirm:()=>true,setInterval:()=>0,
    addEventListener:(type,fn)=>{events[type]=fn;},
    fetch:async(url,options={})=>{
      requests.push({url,options});
      if(!navigator.onLine)throw new Error('offline');
      if(url==='/browser/state')return browseProbe?
        Response.json({running:false,tabs:[],width:1280,height:800}):new Response('',{status:404});
      if(url==='/api/session'){
        if(options.method==='DELETE')authed=false;
        if(options.method==='POST')authed=true;
        return new Response(JSON.stringify(authed||options.method==='DELETE'?{ok:true}:{error:'unauthorized'}),{status:authed||options.method==='DELETE'?200:401});
      }
      if(url==='/api/entries'||url==='/api/library')return Response.json([entry]);
      if(url==='/api/search')return Response.json({items:[{video_id:'aBcD_efg-12',title:'Search result'}]});
      if(url==='/api/watch/aBcD_efg-12')return Response.json({playback:{ready:true,kind:'hls',url:'/api/watch/aBcD_efg-12/playlist.m3u8'}});
      if(url==='/media/aBcD_efg-12')return new Response(bytes,{headers:{'content-type':'video/mp4'}});
      if(url.startsWith('/api/feeds'))return Response.json([]);
      if(url==='/api/cache')return Response.json({entry:{...entry,status:'queued'}});
      if(url==='/media/test-entry')return new Response(truncate?bytes.subarray(0,20):bytes,{headers:{'content-length':'64','content-type':'video/mp4'}});
      throw new Error('Unexpected request '+url);
    }
  };
  context.window=context;
  vm.runInNewContext(source,context);
  if(marked)events.DOMContentLoaded();
  const flush=async()=>{for(let i=0;i<5;i++)await new Promise(resolve=>setImmediate(resolve));};
  await flush();
  const find=text=>flatten(get('#content')).find(e=>e.tag==='button'&&e.textContent===text);
  return {get,tabs,requests,stored,events,navigator,copied,saved,entry,flush,find,head};
}
test('PWA search opens shared watch and refreshes authoritative Library without a device copy',async()=>{
  const h=await app();
  h.get('#search-query').value='Search result';
  await h.get('#search-form').emit('submit');await h.flush();
  const resultButton=[...h.get('#search-results').children][0];
  assert.ok(resultButton);
  await resultButton.emit('click');await h.flush();
  assert.ok(h.requests.some(r=>r.url==='/api/search'&&r.options.credentials==='same-origin'));
  assert.ok(h.requests.some(r=>r.url==='/api/watch/aBcD_efg-12'&&r.options.method==='POST'));
  assert.equal(h.get('#player').src,'/api/watch/aBcD_efg-12/playlist.m3u8');
  h.get('#player').currentTime=4;await h.get('#player').emit('timeupdate');
  assert.ok(h.requests.some(r=>r.url==='/api/ingest/playback'&&r.options.method==='POST'));
  assert.ok(!h.requests.some(r=>r.url.startsWith('/browser/')));
  assert.equal(h.get('#server-count').textContent,1);
  assert.equal(h.saved.length,0);
  assert.ok(!h.requests.some(r=>r.url==='/media/aBcD_efg-12'&&r.options.method==='GET'));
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
  assert.equal(h.stored.size,0);assert.equal(h.get('#login-panel').hidden,false);
  assert.ok(h.requests.some(r=>r.url==='/api/session'&&r.options.method==='DELETE'));
});

test('stale PWA shell recovers the real owner-only provider browser without the injected marker',async()=>{
  const h=await app({browseProbe:true});
  assert.ok(h.requests.some(req=>req.url==='/browser/state' &&
    req.options.credentials==='same-origin' && req.options.redirect==='error'));
  assert.equal(h.tabs.find(tab=>tab.dataset.view==='browse').hidden,false);
  assert.equal(h.get('#browser-host').hidden,false);
  assert.equal(h.get('#view-title').textContent,'Browse');
  assert.ok(h.head.children.some(node=>node.tag==='link' && node.href==='/app/browser.css'));
  assert.ok(h.head.children.some(node=>node.tag==='meta' && node.name==='muninn-source-browser' && node.content==='enabled'));
  assert.ok(h.head.children.some(node=>node.tag==='script' && node.src==='/app/discovery.js'));
  assert.ok(h.head.children.some(node=>node.tag==='script' && node.src==='/app/browser.js'));
});

test('standalone PWA remains library-only if the protected provider API is missing',async()=>{
  const h=await app({browseProbe:false});
  assert.ok(h.requests.some(req=>req.url==='/browser/state'));
  assert.equal(h.tabs.find(tab=>tab.dataset.view==='browse').hidden,true);
  assert.notEqual(h.get('#view-title').textContent,'Browse');
  assert.equal(h.head.children.some(node=>node.src==='/app/browser.js'),false);
});

for(const asset of ['/app/browser.css','/app/discovery.js','/app/browser.js'])test('stale shell retries a failed '+asset+' without duplicate assets',async()=>{
  const h=await app({browseProbe:true,failAssetOnce:asset});
  assert.equal(h.tabs.find(tab=>tab.dataset.view==='browse').hidden,true);
  assert.match(h.get('#notice').textContent,/Browse assets could not load/);
  await h.get('#refresh').emit('click');await h.flush();
  assert.equal(h.tabs.find(tab=>tab.dataset.view==='browse').hidden,false);
  assert.equal(h.get('#browser-host').hidden,false);
  assert.equal(h.get('#view-title').textContent,'Browse');
  for(const url of ['/app/browser.css','/app/discovery.js','/app/browser.js'])
    assert.equal(h.head.children.filter(node=>node.src===url||node.href===url).length,1);
  assert.equal(h.head.children.filter(node=>node.name==='muninn-source-browser').length,1);
});

test('a marked gateway shell retries only the initially missing Browse script',async()=>{
  const h=await app({marked:true,browseProbe:true,missingInitial:['discovery']});
  assert.ok(h.requests.some(req=>req.url==='/browser/state'));
  assert.equal(h.get('#view-title').textContent,'Browse');
  assert.deepEqual(h.head.children.map(node=>node.src||node.href),['/app/discovery.js']);
  await h.get('#refresh').emit('click');await h.flush();
  assert.equal(h.head.children.length,1,'successful recovery does not add duplicate handlers');
});
test('healthy gateway-stamped shell neither probes nor reloads mounted Browse assets',async()=>{
  const h=await app({marked:true,browseProbe:true});
  assert.equal(h.get('#view-title').textContent,'Browse');
  assert.equal(h.head.children.length,0);
  assert.ok(!h.requests.some(req=>req.url==='/browser/state'));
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
test('delayed Browse recovery respects a deliberate library selection',async()=>{
  const h=await app({browseProbe:true,failAssetOnce:'/app/browser.css'});
  await h.tabs.find(t=>t.dataset.view==='server').emit('click');
  await h.get('#refresh').emit('click');await h.flush();
  assert.equal(h.tabs.find(t=>t.dataset.view==='browse').hidden,false);
  assert.notEqual(h.get('#view-title').textContent,'Browse');
  assert.equal(h.get('#pwa-toolbar-websites').clickCount||0,0);
});
test('marked gateway shell can retry failed recovery again on Refresh',async()=>{
  const h=await app({marked:true,browseProbe:true,missingInitial:['browser'],failAssetOnce:'/app/browser.js'});
  assert.match(h.get('#notice').textContent,/Browse assets could not load/);
  await h.get('#refresh').emit('click');await h.flush();
  assert.deepEqual(h.head.children.map(node=>node.src||node.href),['/app/browser.js']);
});
