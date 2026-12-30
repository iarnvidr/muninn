// MUNINN_TEST_URL=https://YOUR-HOST:PORT MUNINN_TEST_CLIP=/path/to/portrait.mp4 node test_comments.cjs
// Synthetic posts and writes only. Never change the live archive or provider accounts.
const {chromium,webkit}=require('playwright');
const assert=require('node:assert/strict');

async function check(engine){
  const browser=await engine.launch();
  try{
    const page=await browser.newPage({serviceWorkers:'block',viewport:{width:1440,height:920}});
    page.setDefaultTimeout(45000);
    const errors=[],writes=[];
    page.on('pageerror',err=>errors.push(err.message));
    const posts=['instagram','tiktok'].flatMap((platform,n)=>Array.from({length:6},(_,i)=>({
      platform,id:(n?'b':'a').repeat(31)+i,caption:platform+' '+i,author:'Example',
      files:['0.jpg'],live:true,saved:true,kept:false,url:'https://www.'+platform+'.com/',
      tags:'',labels:['liked'],state:'ready'
    })));
    const find=id=>posts.find(p=>p.id===id);
    await page.route('**/api/social/*/feed',route=>{
      const source=new URL(route.request().url()).pathname.split('/')[3];
      if(source==='youtube')return route.fulfill({json:{posts:Array.from({length:5},(_,i)=>({
        id:'TestShort0'+i,live:true,files:['0.mp4'],caption:'Short '+i
      }))}});
      return route.fulfill({json:{posts:posts.filter(p=>p.platform===source)}});
    });
    await page.route('**/api/watch/TestShort*',route=>route.fulfill({json:{meta_state:'ready',
      playback:{kind:'file',ready:true,url_path:'/media/portrait.mp4'}}}));
    await page.route('**/media/portrait.mp4*',route=>route.fulfill({path:process.env.MUNINN_TEST_CLIP,contentType:'video/mp4'}));
    await page.route('**/api/video/TestShort*',route=>route.fulfill({json:{comments:{total:1,
      comments:[{id:'one',author:'Reader',text:'Shorts discussion'}]}}}));
    await page.route('**/api/social/stream/**',route=>route.fulfill({contentType:'image/svg+xml',
      body:'<svg xmlns="http://www.w3.org/2000/svg" width="270" height="480"/>'}));
    await page.route('**/api/social/post/*',route=>route.fulfill({json:{
      ...find(route.request().url().split('/').pop()),live:false,files:['0.mp4']}}));
    await page.route('**/api/social/file/**',route=>route.fulfill({path:process.env.MUNINN_TEST_CLIP,contentType:'video/mp4'}));
    await page.route('**/api/social/*/keep',route=>{
      const data=route.request().postDataJSON();
      find(data.id).kept=data.kept;
      writes.push(data);
      return route.fulfill({json:{ok:true}});
    });
    await page.route('**/api/social/*/comments',async route=>{
      const {id,parent,cursor}=route.request().postDataJSON();
      const post=find(id);
      const comments=Array.from({length:parent?1:26},(_,i)=>({
        id:String((cursor?100:0)+i+1),author:'Reader',text:(parent?'Reply ':cursor?'More ':'Thread ')+post.caption,
        replies:!parent && !cursor && !i?1:0
      }));
      await route.fulfill({json:{comments,total:52,cursor:parent||cursor?null:'1'}});
    });
    await page.goto(process.env.MUNINN_TEST_URL+'/ui/',{waitUntil:'domcontentloaded'});
    await page.waitForFunction(()=>window.Muninn?.tabs?.active);
    const sidebar=page.locator('aside.social-comments:visible');
    const feed=page.locator('.mn-provider-feed:visible');
    const thread=text=>sidebar.locator('.comment-text').filter({hasText:text}).first().waitFor();
    const beside=async selector=>{
      const video=await page.locator(selector).boundingBox(),panel=await sidebar.boundingBox();
      assert.ok(video && panel && video.width>300 && panel.width>=280 && video.x+video.width<=panel.x+1);
    };
    const compact=async()=>{
      await page.setViewportSize({width:390,height:820});
      await sidebar.waitFor({state:'hidden'});
      await page.locator('.social-comments-button:visible').click();
      const modal=page.locator('dialog.social-comments[open]');
      await modal.locator('.comment-text').first().waitFor();
      await modal.getByText('Close',{exact:true}).click();
      await page.setViewportSize({width:1440,height:920});
      await sidebar.waitFor();
    };
    await page.locator('#sidebar [data-page=social]').click();
    await thread('Thread instagram 0');
    await beside('.mn-provider-feed:visible .reel-media');
    await sidebar.getByText('View 1 reply').click();
    await thread('Reply instagram 0');
    await sidebar.getByText('Load more comments').click();
    await thread('More instagram 0');
    assert.equal(await feed.locator('.reel-track').evaluate(n=>n.scrollTop),0);
    await feed.locator('.reel-track').evaluate(n=>n.scrollTop=n.clientHeight);
    await thread('Thread instagram 1');
    assert.equal(await sidebar.getByText('Thread instagram 0').count(),0);
    await compact();
    await page.locator('.mn-provider-tabs [data-mode=youtube]').click();
    await thread('Shorts discussion');
    await beside('.mn-provider-feed:visible .reel-media');
    await page.locator('.mn-provider-tabs [data-mode=tiktok]').click();
    await thread('Thread tiktok 0');
    await feed.getByText('Open in tab').click();
    const player=page.locator('.post-player');
    await player.locator('.portrait video').waitFor();
    await thread('Thread tiktok 0');
    await beside('.post-player .player');
    assert.equal(await player.locator('.reel-track').count(),0);
    await player.locator('.pc-speed').selectOption('1.5');
    assert.equal(await player.locator('video').evaluate(n=>n.playbackRate),1.5);
    await player.getByText('Keep',{exact:true}).click();
    await player.getByText('Kept in library',{exact:true}).waitFor();
    assert.deepEqual(writes,[{id:posts[6].id,kept:true}]);
    await compact();
    assert.equal(await player.locator('video').evaluate(n=>n.playbackRate),1.5);
    await player.locator('.post-keep').click();
    await player.getByText('Keep',{exact:true}).waitFor();
    assert.equal(writes[1].kept,false);
    assert.deepEqual(errors,[]);
    console.log(engine.name(),'feed, replies, pagination, resize, player and Keep passed');
  }finally{await browser.close();}
}
(async()=>{for(const engine of [chromium,webkit])await check(engine);})().catch(err=>{console.error(err);process.exitCode=1;});
