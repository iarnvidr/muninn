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
    document:{getElementById:element,createElement:element},URL,setTimeout
  });
  return {M,calls,focus:()=>focus(),open(kind){
    M.desktopCards.display({kind,id:1,state:'live',face:'yt',url:'https://www.youtube.com/'+kind},true);
    return adapter;
  }};
}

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
