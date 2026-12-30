// MUNINN_TEST_URL=https://YOUR-HOST:PORT node test_social_tabs.cjs
// Test tab isolation with deterministic feed pages. The library uses the real service.
const { chromium, webkit } = require('playwright');
const assert = require('node:assert/strict');

async function check(engine, mobile) {
  const browser = await engine.launch();
  try {
    const page = await browser.newPage({serviceWorkers:'block', isMobile:mobile, hasTouch:mobile,
      viewport:mobile ? {width:320,height:680} : {width:1440,height:940}});
    page.setDefaultTimeout(45000);
    const calls = [], errors = [];
    await page.route('**/api/social/*/comments',route=>route.fulfill({json:{comments:[]}}));
    page.on('pageerror', e=>errors.push(e.name));
    await page.route(/\/api\/social\/(instagram|tiktok|youtube)\/feed$/, route=>{
      const platform = new URL(route.request().url()).pathname.split('/')[3];
      calls.push(platform);
      const posts = Array.from({length:7},(_,i)=>({
        id: (platform==='instagram'?'a':'b').repeat(31)+i, author:platform, caption:platform+' '+i,
        live:true, files:['0.jpg'], url:'https://www.'+platform+'.com/'
      }));
      return route.fulfill({json:{posts}});
    });
    await page.route('**/api/social/stream/**',route=>route.fulfill({contentType:'image/svg+xml',
      body:'<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50"/>'}));
    await page.goto(process.env.MUNINN_TEST_URL+'/ui/',{waitUntil:'domcontentloaded'});
    await page.waitForFunction(()=>window.Muninn?.tabs?.active);
    await page.locator(mobile?'.touch-nav [aria-label="Social"]':'#sidebar [data-page=social]').click();
    const tab = key=>page.locator('.mn-provider-tabs [data-mode='+key+']');
    const caption = page.locator('.mn-provider-feed:visible .reel-caption');
    await caption.waitFor();
    assert.equal(await caption.textContent(),'instagram 0');
    assert.deepEqual(calls,['instagram']);
    assert.ok(await page.locator('.mn-provider-tabs').evaluate(n=>n.scrollWidth<=n.clientWidth));
    const tabs=page.locator('.mn-provider-tabs');
    await tabs.evaluate(n=>n.hidden=true);
    assert.ok(await page.locator('.mn-provider-feed:visible').evaluate(n=>n.clientHeight>200));
    await tabs.evaluate(n=>n.hidden=false);
    await page.locator('.mn-provider-feed:visible .reel-track').evaluate(n=>n.scrollTop=n.clientHeight);
    await page.locator('.mn-provider-feed:visible .reel-caption').filter({hasText:'instagram 1'}).waitFor();
    await tab('tiktok').click();
    await caption.waitFor();
    assert.equal(await caption.textContent(),'tiktok 0');
    assert.equal(await tab('library').count(),0);
    assert.equal(await tabs.getByRole('tab').count(),3);
    await tab('instagram').click();
    assert.equal(await caption.textContent(),'instagram 1');
    await tab('youtube').click();
    await caption.waitFor();
    assert.equal(await caption.textContent(),'youtube 0');
    assert.deepEqual(calls,['instagram','tiktok','youtube']);
    await page.locator(mobile?'.touch-nav [aria-label="Library"]':'#sidebar [data-page=library]').click();
    await page.locator('.library-modes [data-mode=browse]').click();
    await page.locator('.library-platforms [data-platform=instagram]').click();
    await page.locator('.social-card').first().waitFor();
    assert.equal(await page.locator('.mn-provider-feed:visible').count(),0);
    if(mobile) {
      await page.goBack();
      await caption.waitFor();
      assert.equal(await caption.textContent(),'youtube 0');
    }
    assert.deepEqual(errors,[]);
    console.log(engine.name(),mobile?'mobile':'desktop','independent feeds and combined library passed');
  } finally { await browser.close(); }
}

(async()=>{
  await check(chromium,false);
  await check(webkit,true);
})().catch(err=>{console.error(err.message.slice(0,320));process.exitCode=1;});
