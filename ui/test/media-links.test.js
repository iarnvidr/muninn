const test=require('node:test');
const assert=require('node:assert/strict');
const L=require('../lib.js');
const origin='https://muninn.example',id='a'.repeat(32),video='abcdefghijk';

test('Muninn and original links open a single media item',()=>{
  for(const src of [origin+'/ui/?video='+video,'https://youtu.be/'+video,
    'https://www.youtube.com/shorts/'+video,'https://youtube.com/watch?v='+video+'&list=extra'])
    assert.deepEqual(L.mediaLink(src,[origin]),{video});
  for(const prefix of ['?post=','?library=social&post='])
    assert.deepEqual(L.mediaLink(origin+'/ui/'+prefix+id,[origin]),{post:id});
  for(const url of ['https://www.tiktok.com/@author/video/123456789012345','https://vm.tiktok.com/Abcd123/'])
    assert.equal(L.mediaLink(url).platform,'tiktok');
  assert.equal(L.mediaLink('https://instagram.com/reel/SomePost/').platform,'instagram');
  for(const src of ['https://other.example/ui/?post='+id,'https://www.youtube.com.evil.example/watch?v='+video,
    'https://instagram.com/accounts/login/','https://vm.tiktok.com.evil.example/Abcd123/',
    'https://www.youtube.com/@creator','https://bad@youtube.com/shorts/'+video])
    assert.equal(L.mediaLink(src,[origin]),null);
});

test('unified results preserve identities, labels, full-text matches and retention',()=>{
  const post=Object.freeze({id,created:123,platform:'tiktok',author:'Creator',files:['0.mp4'],
    state:'ready',labels:['liked','links'],ocr:'screen',transcript:'speech',tags:'food',category:'Cooking'});
  const item=L.socialEntry(post);
  assert.equal(item.created_at,123000);
  assert.equal(item.post,post);
  assert.ok(!L.entryMatches(item,'kept',''));
  assert.ok(L.entryMatches(L.socialEntry({...post,kept:true}),'kept','creator'));
  assert.ok(L.entryMatches({state:'protected'},'kept',''));
  assert.equal(L.libraryVideos([item,{video_id:id},L.socialEntry({...post,platform:'instagram'})]).length,3);
  for(const key of ['liked','links','protected','complete','all'])
    assert.ok(L.entryMatches(item,key,'creator speech screen food cooking'));
  for(const key of ['link','active','partial','speculative','failed'])
    assert.ok(!L.entryMatches(item,key,''));
  assert.ok(!L.entryMatches({video_id:video},'liked',''));
  assert.ok(!L.entryMatches(item,'all','missing'));
});
