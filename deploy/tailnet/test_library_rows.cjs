// MUNINN_TEST_URL=https://YOUR-HOST:PORT node test_library_rows.cjs
const {chromium,webkit}=require('playwright');
const assert=require('node:assert/strict');

async function check(engine){
  const browser=await engine.launch();
  try{
    const page=await browser.newPage({serviceWorkers:'block',viewport:{width:1440,height:900}});
    page.setDefaultTimeout(45000);
    const errors=[];
    page.on('pageerror',err=>errors.push(err.message));
    await page.route(/\/api\/social\/(instagram|tiktok)$/,route=>{
      const platform=route.request().url().split('/').pop();
      const id=(platform==='instagram'?'a':'b').repeat(32);
      const post={platform,id,created:Date.now()/1000,caption:'A long caption '.repeat(50),
        author:'Example',tags:'',labels:['links'],state:'ready',files:['0.mp4'],poster:'1.jpg',
        url:'https://www.'+platform+'.com/'};
      return route.fulfill({json:{posts:[post],revision:'fixture'}});
    });
    await page.route('**/api/social/file/**',route=>{
      const portrait=route.request().url().includes('/aaaa');
      return route.fulfill({contentType:'image/svg+xml',body:
        '<svg xmlns="http://www.w3.org/2000/svg" width="'+(portrait?540:1920)+'" height="'+(portrait?960:1080)+'"><rect width="100%" height="100%" fill="navy"/></svg>'});
    });
    await page.goto(process.env.MUNINN_TEST_URL+'/ui/',{waitUntil:'domcontentloaded'});
    await page.waitForFunction(()=>window.Muninn?.tabs?.active);
    await page.locator('#sidebar [data-page=library]').click();
    await page.locator('.library-modes [data-mode=manage]').click();
    const rows=page.locator('.social-card-row');
    await rows.nth(1).waitFor();
    for(const row of await rows.all()){
      await row.scrollIntoViewIfNeeded();
      await row.locator('img').evaluate(img=>img.decode());
    }
    for(const width of [1100,804,740,520,340,280]){
      if(width===340)await page.setViewportSize({width:390,height:844});
      await page.evaluate(w=>{
        document.documentElement.dataset.theme=w===1100?'dark':'classified';
        document.querySelector('.library-videos .tablewrap').style.width=w+'px';
      },width);
      const sizes=await rows.evaluateAll(items=>items.map(row=>{
        const box=row.closest('.tablewrap'),image=row.querySelector('img').getBoundingClientRect();
        const rect=box.getBoundingClientRect();
        const controls=[...row.querySelectorAll('button')];
        return {height:row.offsetHeight,overflow:box.scrollWidth-box.clientWidth,
          thumbnail:[image.width,image.height].map(Math.round),
          accessible:controls.every(button=>{
            const r=button.getBoundingClientRect();
            return r.width>0 && r.left>=rect.left && r.right<=rect.right &&
              r.right<=button.closest('td').getBoundingClientRect().right+1;
          }) && row.querySelectorAll('.social-copy').length===2};
      }));
      console.log(engine.name(),width,JSON.stringify(sizes[0]));
      for(const size of sizes){
        assert.ok(size.height<=(width>=780?96:width>=520?160:230));
        assert.ok(size.thumbnail.every(px=>px>0 && px<=84));
        assert.ok(size.overflow<=1 && size.accessible);
      }
    }
    assert.deepEqual(errors,[]);
  }finally{await browser.close();}
}
(async()=>{for(const engine of [chromium,webkit])await check(engine);})().catch(err=>{console.error(err);process.exitCode=1;});
