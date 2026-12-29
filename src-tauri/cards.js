// Fixed native query. Return only display fields from the current YouTube document.
(more => {
  if (location.protocol !== 'https:' || !/^(?:www\.|m\.)?youtube\.com$/.test(location.hostname)) return null;
  const items = [], seen = new Set();
  for (const link of document.querySelectorAll('a[href^="/watch?"],a[href^="/shorts/"]')) {
    const url = new URL(link.href);
    const id = url.searchParams.get('v') || url.pathname.split('/')[2];
    if (!/^[\w-]{11}$/.test(id) || seen.has(id)) continue;
    const card = link.closest('ytd-video-renderer,ytd-rich-item-renderer,ytd-grid-video-renderer,yt-lockup-view-model,ytm-video-with-context-renderer') || link;
    const title = card.querySelector('#video-title,.yt-lockup-metadata-view-model__title,h3')?.textContent?.trim() ||
      link.getAttribute('title') || link.getAttribute('aria-label') || link.textContent?.trim();
    if (!title) continue;
    const by = card.querySelector('#channel-name a,a[href^="/@"],a[href^="/channel/"]');
    const channel_id = by?.getAttribute('href')?.match(/^\/channel\/(UC[\w-]{22})/)?.[1];
    const published_text = Array.from(card.querySelectorAll('#metadata-line span,.yt-content-metadata-view-model__metadata-text'))
      .map(n=>n.textContent.trim()).find(s=>s.length<=100 && /\b(?:ago|siden)$/i.test(s));
    items.push({video_id:id,title:title.slice(0,300),channel:by?.textContent?.trim().slice(0,160) || '',channel_id,published_text});
    seen.add(id);
    if (items.length >= 400) break;
  }
  if (more) window.scrollTo(0, document.documentElement.scrollHeight);
  return {path:location.pathname,query:new URLSearchParams(location.search).get('search_query')?.slice(0,200),items};
})
