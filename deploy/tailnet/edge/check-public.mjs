// Run from outside the tailnet. Do not follow redirects or send a login cookie.
import assert from 'node:assert/strict';
const origin = 'https://'+process.env.MUNINN_EDGE_HOST;
const portal = 'https://'+process.env.AUTHELIA_HOST;
const requests = [
  ['/'], ['/ui/'], ['/ui/sw.js'], ['/ui/manifest.webmanifest'],
  ['/api/social/instagram'], ['/api/social/tiktok'], ['/youtube/signin'],
  ['/instagram/signin'], ['/tiktok/signin'], ['/api/feeds/latest?kind=home'],
  ['/api/social/youtube/session'],
  ['/api/social/youtube/subscriptions',{method:'POST',headers:{Origin:origin,
    Authorization:'Bearer tailnet','Content-Type':'application/json'},body:'{"depth":0}'}],
  ['/media/test.mp4',{headers:{Range:'bytes=0-9'}}],
  ['/shell',{method:'POST',headers:{Origin:origin,Authorization:'Bearer tailnet',
    'Content-Type':'application/json'},body:JSON.stringify({name:'tabs_state'})}]
];
const concurrency=5;
async function worker() {
  while(requests.length) {
    const [path,opts]=requests.shift();
    const res=await fetch(origin+path,{...opts,headers:{'Remote-User':'untrusted',
      'X-Forwarded-Host':'other.invalid','Tailscale-User-Login':'untrusted',...opts?.headers},
      redirect:'manual',signal:AbortSignal.timeout(15000)});
    await res.body?.cancel();
    assert.ok([302,303].includes(res.status),path+' returned '+res.status);
    const redirect=new URL(res.headers.get('location'));
    assert.equal(redirect.origin,portal);
    const target=new URL(redirect.searchParams.get('rd'));
    assert.equal(target.origin,origin);
    assert.equal(target.pathname,new URL(origin+path).pathname);
    console.log(path,res.status,'protected');
  }
}
await Promise.all(Array.from({length:concurrency},worker));
