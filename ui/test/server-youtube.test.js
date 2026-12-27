'use strict';
const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const vm=require('node:vm');

function client(connected){
  const calls=[];
  let adapter;
  const root={querySelector:()=>({})};
  const element=()=>({children:[],style:{},addEventListener(){},setAttribute(){},prepend(){},replaceChildren(){}});
  const M={
    boot:{local_cards:true,server_youtube:connected},
    settings:{youtube_cards:true},
    makeBrowseCards(tab,a){adapter=a;return {root};},
    async api(method,route,body){
      calls.push([method,route,body?.depth]);
      if(route.endsWith('/session'))return {state:'present',signin:'https://test.ts.net/youtube/signin'};
      return {items:[{video_id:'jNQXAC9IVRw'}],depth:body?.depth,youtube:{state:'present'}};
    },
    async invoke(command,opts){calls.push([command,opts?.url]);return {state:'absent'};}
  };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname,'../desktop-cards.js'),'utf8'),{
    window:{Muninn:M,addEventListener(){}},
    document:{getElementById:element,createElement:element},URL,setTimeout
  });
  return {M,calls,open(kind){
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

test('account management follows the selected build',async()=>{
  const remote=client(true);
  await remote.M.serverYouTube.signIn();
  assert.deepEqual(remote.calls,[['GET','/api/social/youtube/session',undefined],
    ['open_external','https://test.ts.net/youtube/signin']]);
  const local=client(false);
  await local.M.serverYouTube.signIn();
  assert.deepEqual(local.calls,[['signin_popup',undefined]]);
});
