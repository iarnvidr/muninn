'use strict';
const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const vm=require('node:vm');

function client(connected){
  const calls=[];
  let adapter, focus;
  const root={querySelector:()=>({})};
  const element=()=>({children:[],style:{},addEventListener(){},setAttribute(){},prepend(){},replaceChildren(){}});
  const switcher=element();
  const M={
    boot:{local_cards:true,server_youtube:connected},
    settings:{youtube_cards:true},
    makeBrowseCards(tab,a){adapter=a;return {root};},
    async api(method,route,body){
      calls.push([method,route,body?.depth]);
      if(route.startsWith('/api/feeds?'))return [];
      if(route.endsWith('/session'))return {state:'present',signin:'https://test.ts.net/youtube/signin'};
      return {items:[{video_id:'jNQXAC9IVRw'}],depth:body?.depth,youtube:{state:'present'}};
    },
    async invoke(command,opts){
      calls.push([command,opts?.url]);
      if(command==='tab_cards')return {path:'/'+opts.id,query:null,items:[{video_id:'jNQXAC9IVRw'}]};
      return {state:'absent'};
    }
  };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname,'../desktop-cards.js'),'utf8'),{
    window:{Muninn:M,addEventListener(type,fn){if(type==='focus')focus=fn;}},
    document:{getElementById:id=>id==='renderer'?switcher:element(),createElement:element},URL,setTimeout
  });
  return {M,calls,switcher,focus:()=>focus(),open(kind,extra={}){
    M.desktopCards.display({kind,id:1,state:'live',face:'yt',url:'https://www.youtube.com/'+kind,...extra},true);
    return adapter;
  }};
}

test('channels always show Muninn cards while other tabs retain their native preference',async()=>{
  for(const connected of [true,false]){
    const {M,switcher,open}=client(connected);
    M.settings.youtube_cards=false;
    const display=kind=>M.desktopCards.display({kind,id:2,state:'live',face:'yt',url:'https://www.youtube.com/'+kind},true);
    assert.equal(display('home'),false);
    assert.equal(switcher.hidden,false);
    assert.equal(display('channel'),true);
    assert.equal(switcher.hidden,true);
    const data=await open('channel').capture({id:'channel'});
    assert.equal(data.items.length,1);
    assert.equal(display('search'),false);
    assert.equal(switcher.hidden,false);
    assert.equal(M.settings.youtube_cards,false);
    assert.equal(display('channel'),true);
    assert.equal(M.desktopCards.display(null,false),false);
    M.boot.local_cards=false;
    assert.equal(display('channel'),false,'PWA keeps its existing card renderer');
  }
});

test('public channel tabs page through the local catalogue without a browser or server session',async()=>{
  const {M,open,calls}=client(true);
  M.settings.youtube_cards=false;
  const tab={url:'https://www.youtube.com/@creator/videos',uploads_ref:'@creator',id:1};
  const path='/api/channels/%40creator/videos?source=uploads&offset=';
  M.api=async(method,route)=>{
    calls.push([method,route]);
    return {items:[{channel:'Creator',video_id:'jNQXAC9IVRw'}],next_offset:calls.length===1?25:null};
  };
  const page=open('channel',tab);
  const first=await page.capture({id:1});
  assert.equal(first.channel,'Creator');
  assert.equal(first.more,true);
  assert.equal((await page.capture({id:1,more:true})).more,false);
  M.desktopCards.invalidate(tab);
  await open('channel',tab).capture({id:1});
  assert.deepEqual(calls,[['GET',path+'0'],['GET',path+'25'],['GET',path+'0&refresh=1']]);
});

test('a late channel capture fills the grid when the hidden view has no rendered cards',async()=>{
  const {M,open}=client(true);
  M.settings.youtube_cards=false;
  M.invoke=async()=>null;
  let lookups=0;
  M.api=async(method,path)=>{
    if(path==='/api/feeds/42')return {items:[{video_id:'jNQXAC9IVRw'}]};
    return ++lookups===1 ? [] : [{kind:'channel',count:1,id:42,source_url:'https://www.youtube.com/channel?cbrd=1'}];
  };
  const data=await open('channel').capture({id:1});
  assert.equal(data.items.length,1);
  assert.equal(data.failed,false);
});

test('connected desktop asks for server cards and never posts a local feed',async()=>{
  const {calls,open}=client(true);
  for(const kind of ['home','subscriptions']){
    const page=open(kind);
    const data=await page.capture({id:1});
    assert.equal(data.server,true);
    assert.equal(page.session().state,'present');
    await page.capture({id:1,more:true});
    assert.deepEqual(calls.splice(0),[['POST','/api/social/youtube/'+kind,0],['POST','/api/social/youtube/'+kind,1]]);
  }
});

test('search and channel pages never consult an account after a server feed',async()=>{
  const {calls,open,focus}=client(true);
  for(const kind of ['search','channel']){
    await open('home').capture({id:1});
    calls.length=0;
    const page=open(kind);
    await focus();
    const data=await page.capture({id:kind});
    assert.equal(data.items.length,1);
    assert.equal(page.session().state,'absent');
    assert.equal(page.signIn,null);
    assert.deepEqual(calls,[
      ['GET','/api/feeds?kind='+kind+'&limit=40',undefined],
      ['tab_cards',undefined]
    ]);
  }
});

test('desktop feed refresh uses only the signed-in feed endpoints and stores cards locally',async()=>{
  const {M,calls}=client(true);
  for(const kind of ['home','subscriptions']){
    await M.serverYouTube.refreshFeed(kind);
    assert.deepEqual(calls.splice(0),[['POST','/api/social/youtube/'+kind,0],['POST','/api/ingest/feed',undefined]]);
  }
  await assert.rejects(M.serverYouTube.refreshFeed('channel'));
  assert.equal(calls.length,0);
});

test('account management follows the selected build',async()=>{
  const remote=client(true);
  await remote.M.serverYouTube.signIn();
  assert.deepEqual(remote.calls,[['GET','/api/social/youtube/session',undefined],
    ['open_external','https://test.ts.net/youtube/signin']]);
  const local=client(false);
  await local.M.serverYouTube.signIn();
  assert.deepEqual(local.calls,[['signin_popup',undefined]]);
});
