/* Shared pure model: also exercised by Node without a DOM. */
(function(root) {
  'use strict';
  const MAX_DEVICE_BYTES = 512 * 1024 * 1024;
  const youtubeId = id => typeof id === 'string' && /^[A-Za-z0-9_-]{11}$/.test(id);
  const tiktokId = id => typeof id === 'string' && /^tt_\d{15,22}$/.test(id);
  const validId = id => youtubeId(id) || tiktokId(id);
  function videoId(input) {
    const raw = String(input || '').trim();
    if (validId(raw)) return raw;
    let url; try { url = new URL(raw); } catch { return null; }
    if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password || url.port) return null;
    const host = url.hostname.toLowerCase();
    if (['tiktok.com','www.tiktok.com','m.tiktok.com'].includes(host)) {
      const parts = url.pathname.split('/').filter(Boolean);
      const number = parts.length === 3 && parts[0].startsWith('@') && parts[1] === 'video' ? parts[2] :
        parts.length === 2 && parts[0] === 'embed' ? parts[1] : null;
      return /^\d{15,22}$/.test(number || '') ? 'tt_' + number : null;
    }
    let id;
    if (host === 'youtu.be') id = url.pathname.split('/')[1];
    else if (['youtube.com','www.youtube.com','m.youtube.com','music.youtube.com'].includes(host)) {
      const parts = url.pathname.split('/').filter(Boolean);
      id = parts[0] === 'watch' ? url.searchParams.get('v') :
        ['shorts','live','embed'].includes(parts[0]) ? parts[1] : null;
    }
    return youtubeId(id) ? id : null;
  }
  const youtubeURL = id => youtubeId(id) ? 'https://www.youtube.com/watch?v=' + id : null;
  const videoURL = id => tiktokId(id) ? 'https://www.tiktok.com/@_/video/' + id.slice(3) : youtubeURL(id);
  function sourceURL(input) {
    let url; try { url = new URL(input); } catch { return null; }
    if (!['https:','http:'].includes(url.protocol) || url.username || url.password || url.port) return null;
    if (['tiktok.com','www.tiktok.com','m.tiktok.com'].includes(url.hostname)) {
      const id = videoId(url.href);
      if (id) {
        const handle = url.pathname.match(/^\/@([\w.-]{1,30})\/video\/\d{15,22}\/?$/)?.[1];
        return handle ? 'https://www.tiktok.com/@' + handle + '/video/' + id.slice(3) : videoURL(id);
      }
      if (/^\/(?:$|foryou\/?$|following\/?$|search\/?$|@[\w.-]{1,30}\/?$)/.test(url.pathname)) {
        // Search terms distinguish captured searches; never retain tracking or login tokens.
        const term = /^\/search\/?$/.test(url.pathname) ? url.searchParams.get('q') : null;
        return 'https://www.tiktok.com' + url.pathname +
          (term ? '?q=' + encodeURIComponent(term.slice(0,120)) : '');
      }
      return null;
    }
    if (!['youtube.com','www.youtube.com','m.youtube.com','music.youtube.com','youtu.be'].includes(url.hostname)) return null;
    const id = videoId(url.href);
    if (id) return youtubeURL(id);
    if (!/^\/(?:$|feed\/|channel\/|@|results)/.test(url.pathname)) return null;
    const query = url.pathname === '/results' ? url.searchParams.get('search_query') : null;
    return 'https://www.youtube.com' + url.pathname + (query ? '?search_query=' + encodeURIComponent(query) : '');
  }
  const feedKindTitles = {
    home:'Home',subscriptions:'Subscriptions',search:'Search — query not recorded',
    channel:'Channel — name not recorded',related:'Related — original video not recorded',
    'tiktok-for-you':'TikTok · For You','tiktok-following':'TikTok · Following',
    'tiktok-profile':'TikTok · Creator','tiktok-search':'TikTok · Search','tiktok-related':'TikTok · Related'
  };
  const normalizeFeedKind = kind => typeof kind === 'string' && Object.prototype.hasOwnProperty.call(feedKindTitles,kind) ? kind : null;
  function feedTitle(feed) {
    const kind = normalizeFeedKind(feed.kind);
    if (kind === null) return 'Captured feed';
    const src = sourceURL(feed.source_url);
    const parent = src && videoId(src);
    const title = String(feed.source_title || feed.parent_title || '').trim();
    const query = String(feed.query || '').trim();
    if (kind === 'related') return title || query ? 'Related to: ' + (title || query) :
      parent ? 'Related to video ' + parent + ' (title not recorded)' : feedKindTitles[kind];
    if (kind === 'search' && query) return 'Search: ' + query;
    if (kind === 'channel') {
      const handle = src && new URL(src).pathname.match(/^\/(@[^/]+)/)?.[1];
      return title || query || handle || feedKindTitles[kind];
    }
    if (kind === 'tiktok-profile') {
      const handle = src && new URL(src).pathname.match(/^\/(@[\w.-]+)/)?.[1];
      if (handle) return 'TikTok · '+handle;
    }
    if (kind === 'tiktok-search') {
      const term = src && new URL(src).searchParams.get('q');
      if (term) return 'TikTok · Search: '+term;
    }
    return feedKindTitles[kind];
  }
  function bytes(size) {
    if (!Number.isFinite(Number(size)) || Number(size) < 0) return 'Unknown size';
    const n = Number(size);
    return n >= 1024 ** 3 ? (n / 1024 ** 3).toFixed(1) + ' GB' : (n / 1024 ** 2).toFixed(1) + ' MB';
  }
  const complete = entry => entry?.status === 'complete';
  function validateCopy(expected, actual, type) {
    if (!Number.isSafeInteger(expected) || expected <= 0 || expected > MAX_DEVICE_BYTES)
      throw new Error('Choose a completed file smaller than 512 MB for this initial PWA.');
    if (expected !== actual) throw new Error('Incomplete transfer. Nothing was saved; try again.');
    if (!/^(video|audio)\//i.test(type)) throw new Error('The server did not return a media file.');
  }
  // Desktop reads intentionally expose only the projected read-only snapshot surface.
  const desktopQuery = (values, allowed = ['limit', 'offset']) => {
    const query = new URLSearchParams();
    for (const key of allowed) {
      const value = values && values[key];
      if (value !== undefined && (key === 'kind' ? /^[A-Za-z0-9_-]+$/.test(String(value)) : /^(0|[1-9]\d*)$/.test(String(value)))) query.set(key, String(value));
    }
    return query.toString();
  };
  const desktopURL = (path, values, allowed) => {
    const query = desktopQuery(values, allowed);
    return path + (query ? '?' + query : '');
  };
  const desktopFeedsURL = values => desktopURL('/desktop/api/feeds', values);
  const desktopLatestFeedURL = values => desktopURL('/desktop/api/feeds/latest', values, ['limit', 'offset', 'kind']);
  const desktopFeedURL = (id, values) => Number.isSafeInteger(Number(id)) && Number(id) > 0 && String(Number(id)) === String(id)
    ? desktopURL('/desktop/api/feeds/' + id, values) : null;
  const desktopLibraryURL = values => desktopURL('/desktop/api/library', values);
  const desktopSearchURL = values => desktopURL('/desktop/api/search', values, ['limit', 'offset', 'kind']);
  const desktopCaptureTimestamp = value => typeof value === 'number' && Number.isFinite(value) ? value : null;
  const desktopOffset = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
  function desktopNextOffset(headers) {
    const value = headers.get('X-Next-Offset');
    return value !== null && /^[1-9][0-9]{0,6}$/.test(value) && Number(value) <= 1_000_000
      ? desktopOffset(Number(value)) : null;
  }
  function desktopSnapshot(entry) {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return null;
    return {id: entry.id, video_id: validId(entry.video_id) ? entry.video_id : null,
      title: typeof entry.title === 'string' ? entry.title : '',
      captured_at: desktopCaptureTimestamp(entry.captured_at), offset: desktopOffset(entry.offset)};
  }
  function desktopArtwork(entry) {
    if (!entry || !youtubeId(entry.video_id) || typeof entry.artwork !== 'string') return null;
    return entry.artwork === '/desktop/thumb/' + entry.video_id ? entry.artwork : null;
  }
  const api = {MAX_DEVICE_BYTES,validId,videoId,youtubeURL,videoURL,sourceURL,feedTitle,bytes,complete,validateCopy,
    desktopFeedsURL,desktopLatestFeedURL,desktopFeedURL,desktopLibraryURL,desktopSearchURL,
    desktopSnapshot,desktopCaptureTimestamp,desktopOffset,desktopNextOffset,desktopArtwork};
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  if (root) root.MuninnWebModel = api;
})(typeof window === 'undefined' ? null : window);
