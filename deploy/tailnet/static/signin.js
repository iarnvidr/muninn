import RFB from '/youtube/novnc/core/rfb.js';

const status = document.querySelector('#status');
const screen = document.querySelector('#display');
const finish = document.querySelector('#finish');
const back = document.querySelector('#back');
const retry = document.querySelector('#retry');
let connected = false;
let finished = false;

const platform = location.pathname.split('/')[1];
const social = platform === 'instagram' ? 'Instagram' : platform === 'tiktok' ? 'TikTok' : '';
if (social) document.title = document.querySelector('h1').textContent = social+' sign-in';
const client = new RFB(screen,'wss://' + location.host + '/'+platform+'/window');
client.scaleViewport = true;
client.resizeSession = false;
client.addEventListener('connect', () => {
  connected = true;
  status.textContent = 'Sign in with Google. When YouTube opens, choose Done to refresh your feeds.';
  if (social) status.textContent = 'Sign in to '+social+', then choose Done.';
  finish.disabled = false;
  client.focus();
});
client.addEventListener('disconnect', async () => {
  screen.replaceChildren();
  finish.disabled = true;
  if (!connected) {
    status.textContent = 'Could not open Chrome. Close any other sign-in window and try again.';
    retry.hidden = false;
    return;
  }
  if (social) {
    status.textContent = 'Checking '+social+' on the server. Return to Library for sync status.';
    if (finished && window.opener) setTimeout(()=>window.close(),1000);
    return;
  }
  status.textContent = 'Checking the saved YouTube session…';
  for (let attempt=0; attempt<60; attempt++) {
    await new Promise(resolve=>setTimeout(resolve,1000));
    try {
      const response = await fetch('/shell',{method:'POST',cache:'no-store',
        headers:{Authorization:'Bearer tailnet','Content-Type':'application/json'},
        body:JSON.stringify({name:'youtube_session_status'})});
      const result = await response.json();
      if (result.active) continue;
      if (result.state === 'present') {
        status.textContent = 'Signed in. Home and Subscriptions will use the saved session.';
        if (finished) setTimeout(()=>{
          if (window.opener) window.close();
          else location.replace('/ui/');
        },900);
      } else {
        status.textContent = result.state === 'absent' ? 'YouTube is still signed out.' :
          'Could not verify the session. Reopen YouTube and check your account.';
        retry.hidden = false;
      }
      return;
    } catch { /* a restart may briefly interrupt the status check */ }
  }
  status.textContent = 'Session check timed out. Return to Muninn and reload Browse.';
  retry.hidden = false;
});

finish.onclick = () => {
  finished = true;
  finish.disabled = true;
  client.disconnect();
};
retry.onclick = () => location.reload();
back.onclick = () => {
  client.disconnect();
  if (window.opener) window.close();
  else location.replace('/ui/');
};
window.addEventListener('pagehide',()=>client.disconnect(),{once:true});
