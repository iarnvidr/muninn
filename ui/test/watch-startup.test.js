const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function functions(file, names, context) {
  const script = fs.readFileSync(path.join(__dirname, '..', file), 'utf8');
  const code = names.map(name => {
    const start = script.search(new RegExp('^  (async )?function ' + name + '\\(', 'm'));
    assert.notEqual(start, -1, name);
    return script.slice(start, script.indexOf('\n  }', start) + 4);
  }).join('\n');
  vm.runInNewContext(code, context);
  return context;
}

test('a stuck watch read is aborted, retries as GET and never reopens the video', async () => {
  const calls = [], timers = [];
  const c = {videoId:'aaaaaaaaaaa'};
  const ctx = functions('watch.js', ['readWatchStatus','cancelWatchPoll'], {
    AbortController, setTimeout(fn,ms){timers.push({fn,ms}); return timers.length;}, clearTimeout(){},
    M:{api(method,url,body,options) {
      calls.push([method,url]);
      if (calls.length === 2) return Promise.resolve({playback:{ready:true}});
      return new Promise((resolve,reject) => options.signal.addEventListener('abort',()=>reject(Error('aborted'))));
    }}
  });
  const slow = ctx.readWatchStatus(c, true);
  assert.equal(timers[0].ms, 1800);
  timers[0].fn();
  await assert.rejects(slow,/aborted/);
  assert.equal(c.readTimeouts,1);
  assert.equal((await ctx.readWatchStatus(c,true)).playback.ready,true);
  assert.equal(timers[1].ms,4500);
  assert.equal(c.readTimeouts,0);
  const closed = ctx.readWatchStatus(c,true);
  ctx.cancelWatchPoll(c);
  await assert.rejects(closed,/aborted/);
  assert.equal(c.readTimeouts,0);
  assert.ok(calls.every(([method,url])=>method==='GET' && url==='/api/watch/aaaaaaaaaaa?wait=1'));
});

test('a stale response cannot reactivate the previous tab or start a second polling loop', async () => {
  let finish, renders=0, timers=0;
  const old = new Promise(resolve=>{finish=resolve});
  const fresh = {rev:2,active:2,tabs:[{id:2,face:'watch'}]};
  const ctx = functions('app.js',['mergedTabs','pollTabs'],{
    postTabs:new Map(),
    tabPolling:false,tabRead:0,tabPollTimer:null,clearTimeout(){},setTimeout(){timers++;},
    M:{tabs:{rev:0}},L:{tabMediaFingerprint:()=>''},document:{hidden:false},
    lastHandoffRev:0,lastMediaFingerprint:'',lastTitleFingerprint:'',activeTab:()=>fresh.tabs[0],
    render(){renders++;},invoke:()=>old,
  });
  const pending = ctx.pollTabs();
  ctx.tabPolling=false;
  ctx.invoke=async()=>fresh;
  await ctx.pollTabs();
  finish({rev:1,active:1,tabs:[{id:1}]});
  await pending;
  assert.equal(ctx.M.tabs.active,2);
  assert.equal(renders,1);
  assert.equal(timers,1);
  const post={id:-1,post:{id:'a'.repeat(32)},face:'watch'};
  ctx.postTabs.set(post.id,post);
  ctx.M.tabs.active=post.id;
  ctx.invoke=async()=>({...fresh,rev:3});
  await ctx.pollTabs();
  assert.equal(ctx.M.tabs.active,post.id);
  assert.equal(ctx.M.tabs.list.at(-1),post);
  ctx.invoke=async()=>({...fresh,rev:4,handoff_rev:1});
  await ctx.pollTabs();
  assert.equal(ctx.M.tabs.active,2);
  assert.equal(ctx.M.tabs.list.at(-1),post);
});

test('only a stalled first frame can fall back to the same completed copy', () => {
  const actions=[];
  const file={entry_id:'a',kind:'file',state:'cached',ready:true,url_path:'/media/a'};
  const c={kind:'hls', attachment:{openedAt:0},playbackEntry:'a',status:{playback:file}};
  const ctx=functions('watch.js',['recoverHlsStartup'],{
    video:{currentTime:0,readyState:0},M:{},L:{mediaUrl:()=>true},ownsAttachment:()=>true,
    advanceSourceGeneration(){actions.push('advance');},detachSource(){actions.push('detach');},
    setSource(c,s){c.kind=s.playback.kind;actions.push(c.kind);},restartWatchPoll(){actions.push('poll');}
  });
  for (const change of [{started:true},{playIntent:false},{manualSeek:{}},{localEntry:'a'},
    {playbackEntry:'b'},{resumeTarget:9},{needsClick:true},{attachment:{openedAt:Date.now()}}])
    ctx.recoverHlsStartup({...c,...change});
  assert.deepEqual(actions,[]);
  ctx.recoverHlsStartup(c);
  ctx.recoverHlsStartup(c);
  assert.deepEqual(actions,['advance','detach','file','poll']);
});

test('waiting at a truncated HLS edge resumes the exact position on the completed entry', async () => {
  const actions=[];
  const video={currentTime:382.40577,duration:382.5,readyState:2};
  const c={kind:'hls',started:true,resumeDone:true,attachment:{},playbackEntry:'video.720',
    videoId:'video',lastProgressAt:1,buffering:true};
  let release, requests=0;
  const entry={id:c.playbackEntry,video_id:c.videoId,status:'complete',media_url:'/media/video.720',ext:'mp4'};
  const ctx=functions('watch.js',['recoverHlsStall','completedPlaybackForRetry','filePlayback','isCompletedEntry'],{
    video,setTimeout,clearTimeout,ownsAttachment:(state,a)=>state.attachment===a,
    M:{api:()=>{requests++;return new Promise(resolve=>{release=resolve;});}},L:{mediaUrl:()=>true},
    logPlaybackState(){},beginExactResume(state,pos){actions.push(pos);},
    reopenAt(state,pb,pos){actions.push([pb.entry_id,pb.kind,pos]);state.kind=pb.kind;}
  });
  for (const change of [{manualSeek:{}},{win:{}},{resumeDone:false},{localEntry:'local'},{endSignal:{}},{playIntent:false}])
    await ctx.recoverHlsStall({...c,...change});
  assert.equal(requests,0);
  for (const change of [{status:'partial'},{id:'other'},{video_id:'other'},{streamable:false}]) {
    const pending=ctx.recoverHlsStall({...c,attachment:{}});
    release({...entry,...change});
    await pending;
  }
  for (const interrupt of [()=>{video.paused=true;},()=>{c.lastProgressAt++;},()=>{c.attachment={};}]) {
    c.attachment={};
    const pending=ctx.recoverHlsStall(c);
    interrupt();
    release(entry);
    await pending;
    video.paused=false;
  }
  assert.deepEqual(actions,[]);
  c.attachment={};
  const pending=ctx.recoverHlsStall(c);
  await ctx.recoverHlsStall(c);
  assert.equal(requests,8);
  release(entry);
  await pending;
  assert.deepEqual(actions,[video.currentTime,['video.720','file',video.currentTime]]);
});
