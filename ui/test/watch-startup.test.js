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
  const ctx = functions('app.js',['pollTabs'],{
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
