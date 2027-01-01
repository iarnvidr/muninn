// Exercises the real tab strip, player and archive, without changing user settings or saving test posts.
const {chromium,webkit}=require('playwright');
const assert=require('node:assert/strict');
async function check(engine,mobile) {
  const browser=await engine.launch();
  try{
    const page=await browser.newPage({serviceWorkers:'block',isMobile:mobile,hasTouch:mobile,
      viewport:mobile?{width:390,height:844}:{width:1280,height:840}});
    page.setDefaultTimeout(25000);
    const errors=[];
    page.on('pageerror',e=>{errors.push(e.message.slice(0,100));console.log(errors.at(-1));});
    let settings;
    await page.route('**/api/settings',async route=>{
      if(!settings && route.request().method()==='GET')settings=await (await route.fetch()).json();
      if(route.request().method()==='PUT')settings={...settings,...route.request().postDataJSON()};
      return route.fulfill({json:settings});
    });
    await page.goto(process.env.MUNINN_TEST_URL+'/ui/',{waitUntil:'domcontentloaded'});
    await page.waitForFunction(()=>window.Muninn?.tabs?.active && window.Muninn.settings.tab_layout);
    if(!mobile){
      await page.locator('#sidebar [data-page=settings]').click();
      for(const value of ['top-side','side-side','joined-side','top-top','joined-top','side-top']){
        await page.locator('#menu-layout [data-layout="'+value+'"]').click();
        await page.locator('#app[data-menu-layout="'+value+'"]').waitFor();
        await page.locator('#menu-layout:not([aria-busy]) [data-layout="'+value+'"][aria-pressed=true]').waitFor();
        assert.equal(await page.locator('#menu-layout [aria-pressed=true]').count(),1);
        const sizes=await page.evaluate(()=>['#sidebar','.tabrow','#content'].map(selector=>{
          const r=document.querySelector(selector).getBoundingClientRect();
          return [r.left,r.top,r.width,r.height];
        }));
        const [nav,tabs,content]=sizes;
        assert.ok(content[2]>500 && content[3]>400 && nav[2]>0 && tabs[2]>0,value);
        assert.equal(nav[2]>nav[3],['top-side','top-top','joined-top'].includes(value),value);
        assert.equal(tabs[2]>tabs[3],['side-top','top-top','joined-top'].includes(value),value);
        if(value==='joined-top')assert.equal(nav[1],tabs[1]);
        if(value==='joined-side')assert.equal(nav[0],tabs[0]);
      }
      await page.locator('.workspace-picker').getByRole('button',{name:'Undo'}).click();
      await page.locator('#app[data-menu-layout="joined-top"]').waitFor();
      await page.locator('#menu-layout [data-layout=side-top]').press('Enter');
      await page.locator('#app[data-menu-layout="side-top"]').waitFor();
      console.log('Six menu layouts, undo and keyboard selection passed');
    }
    await page.locator(mobile?'.touch-nav [aria-label="Library"]':'#sidebar [data-page=library]').click();
    await page.locator('.library-modes [data-mode=browse]').click();
    const filter=key=>page.locator('.library-platforms [data-platform='+key+']');
    assert.equal(await filter('all').getAttribute('aria-pressed'),'true');
    await page.waitForFunction(()=>[...document.querySelectorAll('.library-platforms .count')].every(n=>Number(n.textContent.replace(/\D/g,''))>0));
    const counts=await page.locator('.library-platforms .count').evaluateAll(nodes=>nodes.map(n=>Number(n.textContent.replace(/\D/g,''))));
    assert.equal(counts[0],counts[1]+counts[2]+counts[3]);
    await filter('instagram').click();
    await filter('tiktok').click();
    assert.equal(await page.locator('.library-platforms [aria-pressed=true]').count(),2);
    assert.equal(await page.locator('.library-video-card').count(),0);
    for(const platform of ['youtube','instagram','tiktok']){
      await filter('all').click();
      await filter(platform).click();
      await page.locator(platform==='youtube'?'.library-video-card':'.social-card').first().waitFor();
      assert.equal(await page.locator(platform==='youtube'?'.social-card':'.library-video-card').count(),0);
    }
    await page.locator('.library-rules summary').click();
    assert.match(await page.locator('.library-rules').innerText(),/Transcription/);
    await page.locator('.social-card').filter({hasText:'Video'}).first().locator('.social-tile').click();
    await page.waitForFunction(()=>document.querySelector('.post-player video')?.videoWidth>0);
    const id=await page.evaluate(()=>window.Muninn.activeTab().post.id);
    const tabCount=await page.evaluate(()=>window.Muninn.tabs.list.length);
    await page.keyboard.press('PageDown');
    if(mobile)await page.locator('.post-player').evaluate(node=>node.scrollIntoView({block:'end'}));
    else await page.mouse.wheel(0,900);
    await page.evaluate(()=>window.Muninn.refreshTabs());
    assert.equal(await page.locator('.reel-track').count(),0);
    assert.equal(await page.evaluate(()=>window.Muninn.activeTab().post.id),id);
    assert.equal(await page.locator('.post-player video').count(),1);
    assert.equal(await page.locator('.post-player .social-copy').count(),2);
    const link=process.env.MUNINN_TEST_URL+'/ui/?post='+id;
    await page.evaluate(url=>window.Muninn.go(url),link);
    assert.equal(await page.evaluate(()=>window.Muninn.tabs.list.length),tabCount);
    await page.goto(link);
    await page.waitForFunction(()=>document.querySelector('.post-player video')?.videoWidth>0);
    assert.equal(await page.evaluate(()=>window.Muninn.activeTab().post.id),id);
    assert.deepEqual(errors,[]);
    console.log(engine.name(),'library filters, single player, reload and tab isolation passed');
  }finally{await browser.close();}
}
(async()=>{await check(chromium,false);await check(webkit,true);})().catch(error=>{console.error(error);process.exitCode=1;});
