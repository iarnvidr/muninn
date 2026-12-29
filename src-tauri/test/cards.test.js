'use strict';
const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const vm=require('node:vm');
const source=fs.readFileSync(path.join(__dirname,'..','cards.js'),'utf8');

function page(url, more, ids) {
  let scrolled=false;
  const links=ids.map(id=>({
    href:'https://www.youtube.com/watch?v='+id,
    closest:()=>null,
    querySelector:()=>null,
    querySelectorAll:()=>[],
    getAttribute:name=>name==='title'?'Title':null
  }));
  const result=vm.runInNewContext(source+'('+more+')',{
    URL,URLSearchParams,location:new URL(url),
    document:{querySelectorAll:()=>links,documentElement:{scrollHeight:1000}},
    window:{scrollTo:()=>{scrolled=true;}}
  });
  return {scrolled,result:JSON.parse(JSON.stringify(result))};
}
test('cards return only display fields and deduplicate video links',()=>{
  const {result,scrolled}=page('https://www.youtube.com/results?search_query=red+fox&other=omit',
    false,['abc12345678','abc12345678','bad']);
  assert.deepEqual(result,{path:'/results',query:'red fox',
    items:[{video_id:'abc12345678',title:'Title',channel:''}]});
  assert.equal(scrolled,false);
});
test('only an explicit continuation can scroll a YouTube document',()=>{
  for(const url of ['https://accounts.google.com/','https://youtube.com.example.org/','http://youtube.com/']){
    assert.deepEqual(page(url,true,[]),{scrolled:false,result:null});
  }
  assert.equal(page('https://www.youtube.com/feed/subscriptions',true,[]).scrolled,true);
});
