// Both the desktop WebKit adapter and the tailnet bridge supply structured videos.
(() => {
  'use strict';
  const lib = window.MuninnLib;
  function node(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text) el.textContent = text;
    return el;
  }
  function action(label, run, cls) {
    const btn = node('button',cls,label);
    btn.type = 'button';
    btn.addEventListener('click',run);
    return btn;
  }
  function makePage(tab, {capture, signIn, updateAccount, session}) {
    const M = window.Muninn;
    const root = node('div','browse-native');
    const header = node('header','browse-native-header');
    const form = node('form','yt-query');
    form.setAttribute('role','search');
    const query = node('input');
    query.type = 'search';
    query.placeholder = 'Search YouTube';
    query.setAttribute('aria-label',query.placeholder);
    query.maxLength = 200;
    query.value = tab.query || '';
    const search = node('button','primary','Search');
    search.type = 'submit';
    form.append(query,search);
    form.addEventListener('submit', async event => {
      event.preventDefault();
      const q = query.value.trim();
      if (!q) return;
      query.blur();
      if (await M.openMediaLink?.(q)) return;
      if (/^(?:https?:\/\/)?(?:(?:www|m)\.)?(?:youtube\.com|youtu\.be)\//i.test(q)) {
        M.go(q.replace(/^http:/i,'https:'));
      } else M.go('https://www.youtube.com/results?search_query=' + encodeURIComponent(q));
    });
    header.append(node('h1','h1','YouTube'),form);
    const filters = node('nav','browse-native-filters');
    filters.setAttribute('aria-label','YouTube feeds');
    for (const [kind,label,path] of [['home','Home',''],['subscriptions','Subscriptions','feed/subscriptions']]) {
      const btn = action(label,()=>M.go('https://www.youtube.com/'+path));
      btn.setAttribute('aria-pressed',String(tab.kind === kind));
      filters.append(btn);
    }
    if(signIn && ['home','subscriptions'].includes(tab.kind))filters.append(action('Sign in to YouTube',()=>{
      try { Promise.resolve(signIn()).catch(e=>M.flash('error',M.errText(e))); } catch (e) { M.flash('error',e.message); }
    },'yt-account'));
    const title = node('h2','h2',tab.kind === 'search' ? 'Results for “'+tab.query+'”' :
      tab.kind === 'home' ? 'Home' : tab.title);
    const status = node('p','muted');
    status.setAttribute('role','status');
    const heading = node('div','browse-native-section-head');
    const options=node('div','yt-options');
    function selector(name, choices) {
      const select=node('select');
      select.setAttribute('aria-label',name);
      select.title=name;
      for(const [key,text] of choices)select.add(new Option(text,key));
      select.onchange=present;
      options.append(select);
      return select;
    }
    const range=selector('Upload age',[
      ['','Any age'],['1','Past 24 hours'],['7','Past week'],['30','Past month'],
      ['365','Past year'],['older','1 year or older']
    ]);
    const order=selector('Sort videos',[
      ['default','YouTube order'],['new','Newest first'],['old','Oldest first']
    ]);
    heading.append(title,status,options);
    const grid = node('div','browse-native-grid');
    const more = action('Show more',()=>load(true),'yt-more');
    more.hidden = true;
    const empty=node('p','muted yt-empty','No matching uploads in these results. Try a wider age range or load more.');
    empty.hidden=true;
    root.append(header,filters,heading,grid,empty,more);
    updateAccount(root);

    const seen = new Set();
    const cards=[];
    let source='';
    function present(){
      if(!cards.length)return;
      const selected=lib.ageSelection(cards,range.value,order.value);
      grid.replaceChildren(...selected.map(entry=>entry.item));
      empty.hidden=selected.length!==0;
      const count=range.value ? selected.length+' of '+cards.length : cards.length;
      status.textContent=source+count+(count===1?' video':' videos');
    }
    function append(items) {
      for (const row of items) {
        const vid = row.video_id;
        if (!/^[\w-]{11}$/.test(vid) || seen.has(vid)) continue;
        seen.add(vid);
        const card = M.videoCard({...row,thumb_url:'/thumb/'+vid}, v=>M.openVideo(v.video_id));
        const age=lib.uploadAge(row.published_text);
        const meta=card.querySelector('.vmeta');
        if(age && meta){
          const stamp=node('span','yt-age',age.label);
          stamp.title='Uploaded '+row.published_text;
          meta.replaceChildren(stamp);
          if(row.view_text)meta.append(' · '+row.view_text);
          card.setAttribute('aria-label',card.getAttribute('aria-label')+', '+age.label);
        }
        const img = card.querySelector('img');
        if (img) {
          img.loading = 'lazy';
          if (M.boot?.local_cards) {
            // A local cache miss queues the image in Muninn's thumbnail worker.
            const delays = [1000, 3000, 8000];
            img.addEventListener('error', () => {
              if (!delays.length || M.settings.offline_mode) return;
              setTimeout(() => { if (img.isConnected) img.src = M.url('/thumb/'+vid); }, delays.shift());
            });
          }
        }
        const channel = card.querySelector('.vchan');
        const item = node('article','yt-result');
        item.append(card);
        const ref = lib.channelUrl(row.channel_id) ? row.channel_id : row.creator_handle;
        const name = row.channel || row.creator_handle || 'View channel';
        if (channel && name && lib.channelUrl(ref)) {
          const by = action(name,ev=>{
            ev.preventDefault(); ev.stopPropagation(); M.openChannel(ref);
          },'vchan yt-byline');
          by.title = 'Open '+name+' videos';
          // Keep the channel button outside the video's anchor.
          channel.remove();
          item.append(by);
        }
        window.MuninnMobile?.addActions(item,row);
        cards.push({item,age});
      }
    }
    async function recent() {
      // Signed-out YouTube Home can be empty. Use real saved captures and
      // label the source explicitly, separate from a live recommendation feed.
      const history = await M.api('GET','/api/feeds?limit=30');
      const hit = history.find(f=>f.count && ['search','related','channel'].includes(f.kind));
      if (!hit) return;
      const snapshot = await M.api('GET','/api/feeds/'+hit.id);
      append(snapshot.items || []);
      if (seen.size) {
        title.textContent = hit.kind === 'search' && hit.query ? 'Recent search · '+hit.query : 'Recently captured';
        source='Captured '+lib.relTime(hit.captured_at)+' · ';
        present();
      }
    }
    async function load(extend) {
      if (more.disabled) return;
      more.disabled = true;
      status.textContent = extend ? 'Loading more…' : 'Loading videos…';
      try {
        const data = await capture({id:tab.id,navigation:tab.navigation,more:extend});
        if (data.channel) title.textContent = data.channel;
        append(data.items);
        more.hidden = !data.more;
        if (seen.size) {
          source = data.server ? 'Muninn server · ' :
            data.cached ? 'Saved capture · ' : '';
          present();
        } else {
          status.textContent = data.failed ? 'Unable to load YouTube. Use Reload to retry.' :
            tab.kind === 'subscriptions' ? (session().state === 'present' ?
              'No subscription videos found.' : 'Sign in to YouTube to load your subscriptions.') :
            tab.kind === 'home' ? 'No recommendations yet. Search YouTube above.' : 'No videos found.';
          if (tab.kind === 'home' && session().state !== 'present') await recent();
        }
      } catch {
        status.textContent = 'Could not load videos. Use Reload to retry.';
      } finally { more.disabled = false; }
    }
    load(false);
    return {root,navigation:tab.navigation};
  }
  window.Muninn.makeBrowseCards = makePage;
})();
