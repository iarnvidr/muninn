// Deployment integration test of the private gateway from the trusted proxy peer.
// Run only on the owner-operated Docker host. Never prints cookies, content or URL tokens.
import http from 'node:http';
import assert from 'node:assert/strict';
const {EDGE_HOST,EDGE_OWNER,EDGE_IP}=process.env;
const headers={Host:EDGE_HOST,'X-Forwarded-Proto':'https','Remote-User':EDGE_OWNER};
const origin='https://'+EDGE_HOST;
function request(path,extra={},body) {
  return new Promise((resolve,reject)=>{
    const req=http.request({host:EDGE_IP,port:8090,path,method:body?'POST':'GET',
      headers:{...headers,...extra},timeout:20000},res=>{
      const data=[];
      res.on('data',chunk=>data.push(chunk));
      res.on('end',()=>resolve({status:res.statusCode,headers:res.headers,bytes:Buffer.concat(data)}));
    });
    req.on('timeout',()=>req.destroy(new Error('timeout')));
    req.on('error',reject);req.end(body?JSON.stringify(body):undefined);
  });
}
const write={Origin:origin,Authorization:'Bearer tailnet','Content-Type':'application/json'};
const tab={name:'tabs_state',args:{}};
const checks=[
  ['other user', '/ui/',{'Remote-User':'not-the-owner'},undefined,403],
  ['foreign host', '/ui/',{Host:'other.invalid'},undefined,403],
  ['cross-site', '/shell',{...write,Origin:'https://other.invalid'},tab,403],
  ['no origin', '/shell',{Authorization:write.Authorization},tab,403],
  ['root','/',{},undefined,302],['shell','/ui/',{},undefined,200],
  ['comments','/ui/social.js',{},undefined,200],
  ['manifest','/ui/manifest.webmanifest',{},undefined,200],
  ['session','/shell',write,tab,200],
  ['instagram','/api/social/instagram',{},undefined,200],
  ['tiktok','/api/social/tiktok',{},undefined,200]
];
async function run(){
  while(checks.length){
    const [label,path,h,body,expected]=checks.shift();
    const res=await request(path,h,body);
    assert.equal(res.status,expected,label+' HTTP '+res.status);
    assert.ok(!res.headers['set-cookie']);
    if(label==='root')assert.equal(res.headers.location,'/ui/');
    if(label==='comments')assert.ok(res.bytes.includes('social-comments-button'));
    if(label==='session'){
      const state=JSON.parse(res.bytes);
      console.log('tabs',state.tabs.length,'youtube',state.youtube?.state);
    }
    if(['instagram','tiktok'].includes(label)){
      const library=JSON.parse(res.bytes);
      const post=library.posts.find(p=>p.files.some(f=>f.endsWith('.mp4')));
      const file=post.files.find(f=>f.endsWith('.mp4'));
      const part=await request('/api/social/file/'+post.id+'/'+file,{Range:'bytes=0-63'});
      assert.equal(part.status,206);
      assert.equal(part.bytes.length,64);
      console.log(label,library.posts.length,library.connected,'range',part.status);
    }else console.log(label,res.status);
  }
}
const concurrency=4;
await Promise.all(Array.from({length:concurrency},run));
