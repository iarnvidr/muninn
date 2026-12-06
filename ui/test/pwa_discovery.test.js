'use strict';
const test=require('node:test'),assert=require('node:assert/strict');
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const model=require('../pwa/model.js');
const source=fs.readFileSync(path.join(__dirname,'../../server-preview/discovery.js'),'utf8');
const ID='aBcD_efg-12',TT='tt_7668090902816017671',CHANNEL='UCabcdefghijklmnopqrstuv';

class Element {
  constructor(tag='div') {
    this.tag=tag;this.children=[];this.events={};this.dataset={};
    this.hidden=false;this.value='';this.textContent='';this.className='';
    this.attributes={};this.parent=null;
  }
  append(...nodes){for(const n of nodes){if(n===null||n===undefined)continue;this.children.push(n);n.parent=this;}}
  prepend(...nodes){for(const n of nodes.reverse()){this.children.unshift(n);n.parent=this;}}
  replaceChildren(...nodes){this.children=[];this.append(...nodes);}
  addEventListener(event,fn){(this.events[event]??=[]).push(fn);}
  setAttribute(name,value){this.attributes[name]=String(value);}
  removeAttribute(name){delete this.attributes[name];}
  querySelector(selector){
    const stack=[...this.children];
    while(stack.length){
      const e=stack.shift();
      if(selector==='video'&&e.tag==='video')return e;
      if(selector.startsWith('.')&&e.className.split(/\s+/).includes(selector.slice(1)))return e;
      stack.unshift(...e.children);
    }
    return null;
  }
  querySelectorAll(){return [];}
  click(){for(const fn of this.events.click||[])fn({preventDefault(){}});}
  pause(){this.paused=true;}
  load(){}
  play(){return Promise.resolve();}
}
const all=node=>[node,...node.children.flatMap(all)];
const textIn=node=>all(node).map(e=>e.textContent).filter(Boolean);
const flush=async()=>{for(let i=0;i<12;i++)await new Promise(resolve=>setImmediate(resolve));};

test('real provider captures are rendered as native Muninn cards, while site controls stay opt-in',async()=>{
  const refs={};for(const id of ['browser-host','pwa-discover-menu','app','pwa-nav-backdrop',
    'pwa-menu-toggle','pwa-advanced-toggle','pwa-discover-search','pwa-discover-query'])refs['#'+id]=new Element();
  refs['.toolbar']=new Element();
  refs['#browser-host'].hidden=false;
  refs['#pwa-discover-menu'].hidden=true;
  const sources=['youtube-home','youtube-subscriptions','tiktok-foryou','tiktok-following']
    .map(key=>Object.assign(new Element('button'),{dataset:{browseSource:key}}));
  refs['#pwa-discover-menu'].querySelectorAll=selector=>selector==='[data-browse-source]'?sources:[];
  const browseButton=new Element('button');
  const events={},requests=[],dispatched=[],navigator={onLine:true,clipboard:{writeText:async()=>{}}};
  const now=Date.now(),entries=[];let poll,holdBrowserState;
  const TT2='tt_7668090902816017672', TT3='tt_7668090902816017673';
  const snapshots=[
    {id:1,kind:'home',captured_at:now,source_url:'https://www.youtube.com/'},
    {id:2,kind:'tiktok-for-you',captured_at:now,source_url:'https://www.tiktok.com/foryou'},
    {id:3,kind:'channel',captured_at:now,source_url:'https://www.youtube.com/channel/'+CHANNEL+'/videos'},
    {id:4,kind:'channel',captured_at:now+10,source_url:'https://www.youtube.com/channel/UCzyxwvutsrqponmlkjihgfe/videos'},
    {id:5,kind:'tiktok-profile',captured_at:now,source_url:'https://www.tiktok.com/@maker'},
    {id:6,kind:'tiktok-profile',captured_at:now+10,source_url:'https://www.tiktok.com/@other'},
    {id:7,kind:'tiktok-related',captured_at:now,source_url:'https://www.tiktok.com/@maker/video/'+TT.slice(3)},
    {id:8,kind:'tiktok-related',captured_at:now+10,source_url:'https://www.tiktok.com/@other/video/'+TT3.slice(3)},
  ];
  const feeds={
    1:{id:1,kind:'home',captured_at:now,items:[{video_id:ID,title:'Actual captured YouTube title',channel:'Engineering channel',channel_id:CHANNEL,duration_seconds:105,view_text:'19K views'}]},
    2:{id:2,kind:'tiktok-for-you',captured_at:now,items:[{video_id:TT,title:'Actual captured TikTok title',channel:'TikTok channel',channel_id:'opaque-id',creator_handle:'maker',duration_seconds:27}]},
    3:{id:3,kind:'channel',captured_at:now,items:[{video_id:'bbbbbbbbbbb',title:'Selected creator upload'}]},
    4:{id:4,kind:'channel',captured_at:now+10,items:[{video_id:'ccccccccccc',title:'Unrelated creator upload'}]},
    5:{...snapshots[4],items:[{video_id:TT2,title:'Exact TikTok creator upload'}]},
    6:{...snapshots[5],items:[{video_id:TT3,title:'Wrong TikTok creator upload'}]},
    7:{...snapshots[6],items:[{video_id:TT2,title:'Exact TikTok related clip'},{video_id:TT,title:'TikTok parent must not appear'},{video_id:ID,title:'Wrong provider clip'}]},
    8:{...snapshots[7],items:[{video_id:TT3,title:'Wrong TikTok parent recommendation'}]}
  };
  const document={
    hidden:false,
    querySelector:sel=>sel==='meta[name="muninn-source-browser"]'?{content:'enabled'}:
      sel==='[data-view="browse"]'?browseButton:refs[sel]||null,
    createElement:tag=>new Element(tag),
    addEventListener:(name,fn)=>{(events[name]??=[]).push(fn);},
    dispatchEvent:event=>{dispatched.push(event.type);for(const fn of events[event.type]||[])fn(event);}
  };
  const fetch=async(url,options={})=>{
    requests.push({url,options});
    let data;
    if(url.startsWith('/api/feeds?kind='))data=snapshots;
    else if(url==='/api/feeds/1')data=feeds[1];
    else if(url==='/api/feeds/2')data=feeds[2];
    else if(url==='/api/feeds/3')data=feeds[3];
    else if(/^\/api\/feeds\/[4-8]$/.test(url))data=feeds[Number(url.split('/').pop())];
    else if(url==='/api/video/'+ID)data={video_id:ID,meta:{captured_at:now},related:[
      {video_id:ID,title:'Selected video must not recommend itself'},
      {video_id:'ddddddddddd',title:'Exact parent recommendation'},
      {video_id:TT,title:'Wrong provider recommendation'}]};
    else if(url==='/api/entries')data=entries;
    else if(url==='/browser/state'){
      const gate=holdBrowserState;holdBrowserState=null;
      if(gate)await gate;
      data={running:true,tabs:[{id:'a',url:'https://www.youtube.com/'}]};
    }
    else if(url==='/browser/action')data={running:true,tabs:[]};
    else if(url==='/api/cache')data={ok:true,entry:{id:'queued'}};
    else throw new Error('Unexpected remote call '+url);
    return {ok:true,status:200,json:async()=>data};
  };
  const context={document,navigator,window:{MuninnWebModel:model},fetch,
    setInterval:fn=>{poll=fn;return 0;},CustomEvent:class CustomEvent{constructor(type,options){this.type=type;this.detail=options?.detail;}},
    Date,Promise,console};
  vm.runInNewContext(source,context);
  await flush();
  assert.equal(refs['#pwa-discover-menu'].hidden,false);
  assert.ok(textIn(refs['#browser-host']).includes('Actual captured YouTube title'));
  assert.ok(all(refs['#browser-host']).some(e=>e.tag==='img'&&e.src==='/thumb/'+ID));
  assert.equal(requests.filter(x=>x.url.startsWith('/browser/frame')).length,0,'native view never requests remote screenshots');
  assert.equal(requests.filter(x=>x.url==='/browser/action').length,0,'already captured content does not start unnecessary Chromium navigation');
  assert.ok(!textIn(refs['#browser-host']).some(x=>x.includes('Start the private browser')));
  const siteToggle=all(refs['#browser-host']).find(e=>e.id==='pwa-site-browser-toggle');
  const surface=all(refs['#browser-host']).find(e=>e.className==='muninn-discover');
  assert.ok(siteToggle,'direct website browsing is visible without opening the drawer');
  const toolbarSites=all(refs['.toolbar']).find(e=>e.id==='pwa-toolbar-websites');
  assert.ok(toolbarSites,'website entry is present outside the Browse workspace and drawer');
  assert.equal(toolbarSites.attributes['aria-pressed'],'false');
  assert.equal(toolbarSites.textContent,'Browse websites');
  toolbarSites.click();await flush();
  assert.equal(surface.hidden,true);
  assert.equal(toolbarSites.attributes['aria-pressed'],'true');
  assert.equal(toolbarSites.textContent,'Captured videos');
  toolbarSites.click();await flush();
  assert.equal(surface.hidden,false);
  assert.equal(toolbarSites.attributes['aria-pressed'],'false');
  assert.equal(siteToggle.textContent,'Browse YouTube / TikTok websites');
  siteToggle.click();await flush();
  assert.equal(surface.hidden,true,'website browsing replaces rather than follows the potentially long feed');
  assert.equal(siteToggle.attributes['aria-expanded'],'true');
  assert.equal(refs['#pwa-advanced-toggle'].attributes['aria-expanded'],'true');
  assert.equal(siteToggle.textContent,'Return to captured videos');
  siteToggle.click();await flush();
  assert.equal(surface.hidden,false);
  assert.equal(siteToggle.attributes['aria-expanded'],'false');
  assert.equal(refs['#pwa-advanced-toggle'].attributes['aria-expanded'],'false');
  const initialCard=all(refs['#browser-host']).find(e=>e.className==='muninn-discover-card');
  const initialOpen=all(initialCard).find(e=>e.className==='muninn-discover-art-button');
  poll();await flush();
  assert.equal(all(refs['#browser-host']).find(e=>e.className==='muninn-discover-card'),initialCard,'unchanged feed polls preserve card DOM');
  assert.equal(all(initialCard).find(e=>e.className==='muninn-discover-art-button'),initialOpen,'tap/focus target is preserved');

  initialOpen.click();await flush();
  const related=all(refs['#browser-host']).find(e=>e.tag==='button'&&e.textContent==='Related videos');
  assert.ok(related,'video details expose native recommendations');
  related.click();await flush();
  assert.ok(textIn(refs['#browser-host']).includes('Exact parent recommendation'));
  assert.ok(!textIn(refs['#browser-host']).includes('Selected video must not recommend itself'));
  assert.ok(!textIn(refs['#browser-host']).includes('Wrong provider recommendation'));
  assert.ok(requests.some(x=>x.url==='/api/video/'+ID));
  assert.ok(!requests.some(x=>x.url.startsWith('/api/feeds?kind=related')),'never fall back to an unrelated global feed');
  assert.ok(requests.some(x=>x.url==='/browser/action'&&JSON.parse(x.options.body).url===model.youtubeURL(ID)));
  sources[0].click();await flush();
  const homeCard=all(refs['#browser-host']).find(e=>e.className==='muninn-discover-card');
  const creator=all(homeCard).find(e=>e.tag==='button'&&e.textContent==='Channel · Engineering channel');
  assert.ok(creator,'a captured YouTube channel ID provides native creator navigation');
  creator.click();await flush();
  assert.ok(textIn(refs['#browser-host']).includes('Selected creator upload'));
  assert.ok(!textIn(refs['#browser-host']).includes('Unrelated creator upload'));
  assert.ok(requests.some(x=>x.url==='/browser/action'&&JSON.parse(x.options.body).url==='https://www.youtube.com/channel/'+CHANNEL+'/videos'));
  assert.ok(!requests.some(x=>x.url==='/api/feeds/4'),'newer unrelated snapshots are never used');

  refs['#pwa-menu-toggle'].click();
  assert.equal(refs['#app'].dataset.menu,'open');
  sources[2].click();
  await flush();
  assert.equal(refs['#app'].dataset.menu,'closed');
  assert.ok(textIn(refs['#browser-host']).includes('Actual captured TikTok title'));
  assert.ok(requests.some(x=>x.url==='/browser/action'&&
    JSON.parse(x.options.body).url==='https://www.tiktok.com/foryou'),
    'source navigation asks Chromium for a new capture rather than displaying its pixels');
  assert.ok(requests.every(x=>!x.url.startsWith('/browser/frame')));
  assert.ok(requests.every(x=>!x.url.startsWith('/desktop/')),'Browse and provider discovery never use the Desktop metadata gateway');
  const tikCreator=all(refs['#browser-host']).find(e=>e.tag==='button'&&e.textContent==='Creator · @maker');
  assert.ok(tikCreator,'creator link uses captured handle rather than opaque ID');
  tikCreator.click();await flush();
  assert.ok(textIn(refs['#browser-host']).includes('Exact TikTok creator upload'));
  assert.ok(!textIn(refs['#browser-host']).includes('Wrong TikTok creator upload'));
  assert.ok(requests.some(x=>x.url==='/browser/action'&&JSON.parse(x.options.body).url==='https://www.tiktok.com/@maker'));
  sources[2].click();await flush();
  all(refs['#browser-host']).find(e=>e.className==='muninn-discover-art-button').click();await flush();
  all(refs['#browser-host']).find(e=>e.tag==='button'&&e.textContent==='Related videos').click();await flush();
  assert.ok(textIn(refs['#browser-host']).includes('Exact TikTok related clip'));
  assert.ok(!textIn(refs['#browser-host']).includes('Wrong TikTok parent recommendation'));
  assert.ok(!textIn(refs['#browser-host']).includes('TikTok parent must not appear'));
  assert.ok(!textIn(refs['#browser-host']).includes('Wrong provider clip'));
  assert.ok(requests.some(x=>x.url==='/browser/action'&&JSON.parse(x.options.body).url==='https://www.tiktok.com/@maker/video/'+TT.slice(3)));
  assert.ok(!requests.some(x=>x.url==='/api/feeds/6'||x.url==='/api/feeds/8'));
  // An already open YouTube tab with no captured feed must not leave the
  // native view empty forever. Reload it once to acquire fresh responses.
  snapshots.splice(snapshots.findIndex(s=>s.kind==='home'),1);
  // Hold a native feed state read while the owner switches to the actual
  // website canvas. The stale read must not issue a reload/navigation there.
  let releaseState;
  holdBrowserState=new Promise(resolve=>{releaseState=resolve;});
  const beforeRace=requests.filter(x=>x.url==='/browser/action').length;
  sources[0].click();await flush();
  assert.equal(holdBrowserState,null,'native state read reached the held request');
  siteToggle.click();await flush();
  releaseState();await flush();
  assert.equal(surface.hidden,true);
  assert.equal(requests.filter(x=>x.url==='/browser/action').length,beforeRace,'native feed must not navigate the website canvas after mode switch');
  siteToggle.click();await flush();
  sources[0].click();await flush();
  assert.ok(requests.some(x=>x.url==='/browser/action'&&
    JSON.parse(x.options.body).action==='reload'&&JSON.parse(x.options.body).tab==='a'));
  sources[2].click();await flush();
  const card=all(refs['#browser-host']).find(e=>e.className==='muninn-discover-card');
  assert.ok(card,'captured feed item should be an interactive Muninn card');
  const open=all(card).find(e=>e.className==='muninn-discover-art-button');
  open.click();await flush();
  assert.ok(textIn(refs['#browser-host']).includes('Actual captured TikTok title'));
  const save=all(refs['#browser-host']).find(e=>e.tag==='button'&&e.textContent==='Save video to Muninn');
  save.click();await flush();
  assert.ok(requests.some(x=>x.url==='/api/cache'&&
    JSON.parse(x.options.body).video_id===TT&&JSON.parse(x.options.body).protect===true));
  assert.ok(dispatched.includes('muninn:video-queued'));
  // Capture metadata can predate the cache request. Follow the live entry by
  // provider ID, even while the detail is open, and do not restart its player.
  entries.push({id:'queued',video_id:TT,status:'downloading'});
  poll();await flush();
  assert.equal(save.textContent,'Download in progress');
  assert.equal(save.disabled,true);
  entries[0].status='complete';
  poll();await flush();
  assert.equal(save.textContent,'Play in Muninn');
  assert.equal(save.disabled,false);
  save.click();await flush();
  const video=all(refs['#browser-host']).find(e=>e.tag==='video');
  assert.equal(video.src,'/media/queued');
  poll();await flush();
  assert.equal(all(refs['#browser-host']).find(e=>e.tag==='video'),video);
  assert.equal(video.src,'/media/queued');
  document.dispatchEvent({type:'muninn:view-change',detail:{visible:false}});
  assert.equal(video.paused,true,'leaving Browse stops the old detail player');
  document.dispatchEvent({type:'muninn:view-change',detail:{visible:true}});
  await flush();
  assert.equal(all(refs['#browser-host']).find(e=>e.className==='muninn-discover-grid').hidden,false);
  assert.equal(all(refs['#browser-host']).find(e=>e.className==='muninn-discover-watch').hidden,true);
  assert.ok(textIn(refs['#browser-host']).includes('Play'),'return to collection reflects live cached status');

  refs['#pwa-advanced-toggle'].click();
  assert.ok(dispatched.includes('muninn:advanced-browser'),'explicitly opt in to screenshot/sign-in tool');
  assert.ok(requests.every(x=>!x.url.startsWith('/browser/frame')));
});


test('standalone PWA does not probe remote browser and keeps honest empty state',()=>{
  const app=fs.readFileSync(path.join(__dirname,'../pwa/app.js'),'utf8');
  const html=fs.readFileSync(path.join(__dirname,'../pwa/index.html'),'utf8');
  assert.doesNotMatch(app,/fetch\(['"]\/browser\//);
  assert.match(html,/Search/);
});

test('PWA mobile keeps provider navigation in a drawer, not a remote screenshot toolbar',()=>{
  const html=fs.readFileSync(path.join(__dirname,'../pwa/index.html'),'utf8');
  const css=fs.readFileSync(path.join(__dirname,'../pwa/style.css'),'utf8');
  const gateway=fs.readFileSync(path.join(__dirname,'../../server-preview/gateway.py'),'utf8');
  assert.match(html,/id="pwa-menu-toggle"/);
  assert.match(html,/id="pwa-nav-backdrop"/);
  assert.match(html,/data-browse-source="youtube-home"/);
  assert.match(html,/data-browse-source="tiktok-foryou"/);
  assert.match(css,/\.muninn-discover-grid/);
  assert.match(css,/#app\[data-client="pwa"\]\[data-menu="open"\] \.sidebar/);
  assert.match(css,/#app\[data-client="pwa"\] \.tabrow \{ display:none;/);
  assert.match(gateway,/app\/discovery.js/);
  assert.match(gateway,/muninn-pwa-shell-browser-v5/);
  assert.doesNotMatch(source,/innerHTML|eval\(|document\.cookie|localStorage/);
});

test('client proxy mode uses real provider links and never contacts a remote browser',async()=>{
  const refs={};
  for(const id of ['browser-host','pwa-discover-menu','app','pwa-nav-backdrop','pwa-menu-toggle','pwa-advanced-toggle','pwa-discover-search','pwa-discover-query'])
    refs['#'+id]=new Element();
  refs['.toolbar']=new Element();
  const sources=['youtube-home','tiktok-foryou'].map(key=>Object.assign(new Element('button'),{dataset:{browseSource:key}}));
  refs['#pwa-discover-menu'].querySelectorAll=sel=>sel==='[data-browse-source]'?sources:[];
  const events={},requests=[],dispatched=[];
  const document={
    hidden:false,
    querySelector:sel=>sel==='meta[name="muninn-source-browser"]'||sel==='meta[name="muninn-client-proxy"]'?{content:'enabled'}:refs[sel]||null,
    createElement:tag=>new Element(tag),
    addEventListener:(name,fn)=>{(events[name]??=[]).push(fn);},
    dispatchEvent:event=>{dispatched.push(event);for(const fn of events[event.type]||[])fn(event);}
  };
  const fetch=async(url)=>{
    requests.push(url);
    if(url.startsWith('/browser/'))throw Error('remote browser request forbidden');
    let data;
    if(url.startsWith('/api/feeds?kind='))data=[{id:1,kind:'home',captured_at:Date.now(),source_url:'https://www.youtube.com/'}];
    else if(url==='/api/feeds/1')data={items:[{video_id:ID,title:'Proxy captured item'}]};
    else if(url==='/api/entries')data=[{id:'complete',video_id:ID,status:'complete'}];
    else throw Error('unexpected '+url);
    return {ok:true,status:200,json:async()=>data};
  };
  vm.runInNewContext(source,{document,navigator:{onLine:true},window:{MuninnWebModel:model},fetch,
    setInterval:()=>0,CustomEvent:class{constructor(type,options){this.type=type;this.detail=options?.detail;}},
    Date,Promise,console});
  await flush();
  const toolbar=all(refs['.toolbar']).find(e=>e.id==='pwa-toolbar-websites');
  assert.equal(toolbar.tag,'a');
  assert.equal(toolbar.href,'https://www.youtube.com/');
  assert.equal(toolbar.rel,'noopener noreferrer');
  assert.equal(refs['#pwa-advanced-toggle'].hidden,true);
  assert.ok(textIn(refs['#browser-host']).includes('Proxy captured item'));
  all(refs['#browser-host']).find(e=>e.className==='muninn-discover-art-button').click();
  await flush();
  all(refs['#browser-host']).find(e=>e.className==='muninn-watch-primary').click();
  await flush();
  assert.ok(dispatched.some(e=>e.type==='muninn:play-local'&&e.detail.entryId==='complete'));
  assert.ok(!all(refs['#browser-host']).some(e=>e.tag==='video'));
  sources[1].click();await flush();
  assert.equal(toolbar.href,'https://www.tiktok.com/foryou');
  assert.ok(requests.every(url=>!url.startsWith('/browser/')));
});
