// Run against a populated, authenticated test library on the tailnet.
// MUNINN_TEST_URL=https://YOUR-HOST:PORT node test_library.cjs
const {chromium,webkit}=require('playwright');
const assert=require('node:assert/strict');
async function check(engine,base,mobile){
  const browser=await engine.launch();
  try{
    const page=await browser.newPage({serviceWorkers:'block',viewport:mobile?{width:375,height:720}:{width:1400,height:910},isMobile:mobile,hasTouch:mobile});
    page.setDefaultTimeout(25000);
    const errors=[];
    page.on('pageerror',err=>errors.push(err.name));
    await page.addInitScript(()=>Object.defineProperty(navigator,'clipboard',{value:{writeText:async url=>window.copied=url}}));
    await page.goto(base+'/ui/?library=social&tab=library',{waitUntil:'domcontentloaded'});
    await page.locator('.library-modes [data-mode=browse]').click();
    await page.locator('#sidebar [data-page=library][aria-current=page]').waitFor({state:'attached'});
    assert.equal(await page.locator('.mn-provider-tabs').count(),0);
    await page.locator('.library-platforms [data-platform=instagram]').click();
    await page.locator('.social-card').first().waitFor();
    assert.ok(await page.evaluate(()=>{
      const library=document.querySelector('.library-videos');
      return library.scrollWidth<=library.clientWidth && !document.querySelector('.social-status').innerText;
    }));
    let url;
    for(const platform of ['instagram','tiktok']){
      await page.locator('.library-platforms [data-platform=all]').click();
      await page.locator('.library-platforms [data-platform='+platform+']').click();
      const card=page.locator('.social-card').filter({has:page.locator('.social-cover small',{hasText:'Video'})}).first();
      await card.locator('[aria-label^="Copy original"]').click();
      const original=await page.evaluate(()=>window.copied);
      assert.ok(new URL(original).hostname.endsWith(platform+'.com'));
      await card.locator('[aria-label="Copy Muninn link"]').click();
      url=await page.evaluate(()=>window.copied);
      assert.ok(url.startsWith(base+'/ui/?post=') && /^[0-9a-f]{32}$/.test(new URL(url).searchParams.get('post')));
      await card.locator('.social-tile').click();
      await page.locator('.post-player video').waitFor();
      assert.ok(page.url()===url);
      await page.locator(mobile?'.touch-nav [aria-label="Library"]':'#sidebar [data-page=library]').click();
      await page.waitForFunction(()=>!location.search.includes('post='));
      console.log(platform,'links and player passed');
    }
    assert.deepEqual(errors,[]);
    await page.goto(url,{waitUntil:'domcontentloaded'});
    await page.locator('.post-player video').waitFor();
    assert.ok(await page.evaluate(()=>document.querySelector('.post-player video').src.includes('/file/'+new URLSearchParams(location.search).get('post')+'/')));
    console.log(engine.name(),'deep link passed');
  }finally{await browser.close()}
}
(async()=>{for(const e of [chromium,webkit])await check(e,process.env.MUNINN_TEST_URL,e===webkit)})().catch(err=>{console.error(err.name,err.message.split('\n').slice(0,3).join(' ').slice(0,175));process.exitCode=1});
