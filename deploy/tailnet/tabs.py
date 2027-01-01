"""Server-side counterpart of the desktop shell's tab and webview commands."""
import asyncio
import json
from contextlib import asynccontextmanager, suppress
from pathlib import Path
import re
import time
from urllib.parse import parse_qs, quote_plus, urlsplit

from patchright.async_api import async_playwright
from policy import navigation_url, public_url, request_allowed, video_id
from signin import PROFILE, chrome_path

HOME = "https://www.youtube.com/"
PERSONAL_FEEDS = {"home": HOME, "subscriptions": HOME + "feed/subscriptions"}
ENGLISH_FEEDS = {url + "?hl=en" for url in PERSONAL_FEEDS.values()}

# Some compact cards omit the creator handle. Only use a known channel ID
# as a hint to look up its public owner, never as proof of a matching video.
LOCALIZED_CHANNELS = {"UCse0ltYHBzY8EZrUOMj0lUA": "@TheInfographicsShow_da"}


async def tool_bytes(*args, data=None):
    child = await asyncio.create_subprocess_exec(*args, stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
    try:
        output, _ = await child.communicate(data)
        if child.returncode:
            raise ValueError("metadata unavailable")
        return output
    finally:
        if child.returncode is None:
            with suppress(ProcessLookupError):
                child.kill()
            await child.wait()


async def public_metadata(path, listing=False):
    # Independent of the account browser. Never send profile cookies to
    # watch pages or download media as part of matching a recommendation.
    flags = (["--flat-playlist", "--playlist-end", "40", "--extractor-args",
              "youtubetab:approximate_date"] if listing else ["--ignore-no-formats-error"])
    fields = "id,channel_id,uploader_id,channel,title,duration,view_count,timestamp"
    if not listing:
        fields += ",description"
    raw = await tool_bytes("yt-dlp", "--ignore-config", "--skip-download", "--no-warnings",
                           *flags, "--print", "%(.{" + fields + "})j", HOME + path)
    return [json.loads(line) for line in raw.splitlines() if line]


async def cover_sample(http, vid):
    if not isinstance(vid, str) or not re.fullmatch(r"[\w-]{11}", vid, re.ASCII):
        raise ValueError("invalid thumbnail")
    async with http.get("https://i.ytimg.com/vi/"+vid+"/mqdefault.jpg", allow_redirects=False) as r:
        if r.status != 200 or r.content_type != "image/jpeg" or not 0 < (r.content_length or 0) <= 524288:
            raise ValueError("thumbnail unavailable")
        image = await r.read()
    return await tool_bytes("ffmpeg", "-v", "error", "-threads", "1", "-i", "pipe:0",
                            "-vf", "scale=32:18", "-frames:v", "1", "-pix_fmt", "rgb24",
                            "-f", "rawvideo", "pipe:1", data=image)


def matching_art(a, b):
    # Translated overlays change some pixels. Require the underlying artwork
    # to agree and reject blank/placeholder images.
    return (len(a) == len(b) == 1728 and max(a)-min(a) > 60 and max(b)-min(b) > 60
            and sum(abs(x-y) for x, y in zip(a, b))/len(a) < 14)


async def original_upload(http, row, handle):
    vid = row["video_id"]
    source, = await public_metadata("watch?v="+vid+"&hl=en")
    owner = handle[:-3]
    if (source.get("id") != vid or source.get("channel_id") != row.get("channel_id")
            or source.get("uploader_id", "").lower() != handle.lower()
            or not re.search(r"youtube\.com/"+re.escape(owner)+r"(?![\w.-])",
                             source.get("description") or "", re.I)
            or not source.get("duration")):
        return None
    # Numbers usually survive translation. Otherwise try the recent uploads.
    number = re.search(r"\b\d{2,}\b", source.get("title") or "")
    path = "/search?query="+number[0]+"&hl=en" if number else "/videos?hl=en"
    listing = await public_metadata(owner+path, True)
    candidates = [v for v in listing if v.get("uploader_id", "").lower() == owner.lower()
                  and v.get("channel_id") and v["channel_id"] != source.get("channel_id")
                  and v.get("duration") == source["duration"] and v.get("title") and v.get("id") != vid]
    if len(candidates) != 1:
        return None
    item = candidates[0]
    a, b = await asyncio.gather(cover_sample(http, vid), cover_sample(http, item["id"]))
    if not matching_art(a, b):
        return None
    stamp = item.get("timestamp")
    views = item.get("view_count")
    return dict(video_id=item["id"], channel_id=item["channel_id"], channel=item.get("channel"),
                creator_handle=item["uploader_id"], title=item["title"], duration_seconds=item["duration"],
                published_text=time.strftime("%Y-%m-%d", time.gmtime(stamp)) if stamp else None,
                view_text=f"{views:,} views" if isinstance(views, int) else None)


def feed_request(url, resource_type, navigation):
    # The persistent profile only serves the two canonical feed documents,
    # their static assets and browse continuations. No player or watch history.
    if navigation:
        return url in PERSONAL_FEEDS.values() or url in ENGLISH_FEEDS
    p = urlsplit(url)
    return (resource_type in {"script", "stylesheet"} or
            (p.hostname == "www.youtube.com" and p.path == "/youtubei/v1/browse"))


def source(url):
    p = urlsplit(url)
    if p.path == "/results":
        query = parse_qs(p.query).get("search_query", [""])[0].strip()
        return "search", query, query + " – YouTube"
    if p.path == "/feed/subscriptions":
        return "subscriptions", "", "Subscriptions"
    if p.path.startswith(("/channel/", "/@", "/user/", "/c/")):
        handle = p.path.split("/")[1]
        return "channel", "", handle if handle.startswith("@") else "Channel"
    if p.path == "/":
        return "home", "", "YouTube"
    return "other", "", "YouTube"


def matches(meta, tab):
    if meta.get("kind") != tab["kind"]:
        return False
    if tab["kind"] == "search":
        return bool(tab["query"]) and (meta.get("query") or "").strip() == tab["query"]
    if tab["kind"] in ("home", "subscriptions"):
        return True
    return public_url(meta.get("source_url") or "").rstrip("/") == tab["url"].rstrip("/")


def videos(items, limit=80):
    result = {}
    for row in items:
        vid = row.get("video_id")
        if not isinstance(vid, str) or not re.fullmatch(r"[a-zA-Z0-9_-]{11}", vid):
            continue
        if vid not in result:
            if len(result) >= limit:
                continue
            data = {field: row.get(field) for field in (
                "title", "channel", "channel_id", "creator_handle", "published_text", "view_text",
                "duration_seconds", "position_seconds", "cached")}
            result[vid] = dict(data, video_id=vid, thumb_url="/thumb/" + vid)
        else:
            for field in ("published_text", "channel", "channel_id", "creator_handle"):
                if not result[vid][field] and row.get(field):
                    result[vid][field] = row[field]
    return list(result.values())


def destination(value):
    value = value.strip()
    if not value:
        return HOME
    if re.match(r"^(?:(?:www|m)\.)?youtube\.com/|^youtu\.be/", value):
        value = "https://" + value
    if not re.match(r"^[a-zA-Z][\w+.-]*:", value):
        value = HOME + "results?search_query=" + quote_plus(value)
    url = navigation_url(value)
    if urlsplit(url).hostname not in {"www.youtube.com", "youtube.com", "m.youtube.com",
                                      "music.youtube.com", "youtu.be"}:
        raise ValueError("Open a YouTube URL")
    return url


async def trust_proxy():
    # Trust only the CA generated by this instance, in this container's NSS DB.
    db = Path.home() / ".pki/nssdb"
    db.mkdir(mode=0o700, parents=True, exist_ok=True)

    async def cert(*args):
        process = await asyncio.create_subprocess_exec("certutil", "-d", "sql:" + str(db), *args)
        if await process.wait():
            raise RuntimeError("Could not configure server browser certificate trust")

    if not (db / "cert9.db").exists():
        await cert("-N", "--empty-password")
    await cert("-A", "-n", "Muninn", "-t", "C,,", "-i", str(Path.home() / "ca/ca.pem"))


class Tabs:
    def __init__(self):
        self.rev = self.active = self.last = 0
        self.tabs = {}
        self.snapshots = {}
        self.updating = {}
        self.feed_cache = {}  # Only two first pages. Never persist or share across logins.
        self.originals = {}
        self.http = None
        self.history = {}
        self.reported = {}
        self.next_badges = 0
        self.driver = self.context = None
        self.lock = asyncio.Lock()
        self.refresh_lock = asyncio.Lock()
        self.browse_lock = asyncio.Lock()
        self.signing_in = False
        self.session = "unknown"
        self.session_epoch = 0

    async def start(self, port, core):
        self.core = core
        await trust_proxy()
        self.driver = await async_playwright().start()
        self.port = port
        await self.open_worker()
        await self.new(HOME)

    async def open_worker(self):
        # Use the same Chrome binary and persistent data directory as the
        # interactive login window. Never copy credentials between browsers.
        self.context = await self.driver.chromium.launch_persistent_context(
            str(PROFILE), executable_path=chrome_path(), headless=True, chromium_sandbox=True,
            proxy={"server": f"http://127.0.0.1:{self.port}", "bypass": "<-loopback>"},
            service_workers="block", locale="en-US",
            accept_downloads=False, args=["--disable-quic", "--mute-audio",
                                          "--disable-background-networking", "--disable-extensions"])
        await self.context.route("**/*", self.feed_route)
        await self.context.route_web_socket("**/*", lambda ws: ws.close())
        for page in self.context.pages:
            await page.close()

    @asynccontextmanager
    async def login_profile(self):
        async with self.browse_lock, self.refresh_lock:
            if self.context:
                await self.context.close()
                self.context = None
            try:
                yield
            finally:
                self.session = "unknown"
                self.snapshots.clear()
                self.feed_cache.clear()
                try:
                    await self.open_worker()
                    with suppress(Exception):
                        await self.check_session()
                    if self.session == "present":
                        # Populate both desktop feed stores immediately, even
                        # when the sign-in was started from Settings.
                        with suppress(Exception):
                            await self.refresh_source("subscriptions")
                finally:
                    self.session_epoch += 1
                    self.rev += 1
                    for tab in self.tabs.values():
                        if tab["face"] == "yt":
                            tab["navigation"] = self.rev

    async def observe_session(self, page):
        # Only the provider's signed-in flag. Never query cookie contents,
        # account identifiers, or fields from the sign-in page.
        if urlsplit(page.url).hostname != "www.youtube.com":
            return
        flag = await page.evaluate("""() => {
            const flag = window.ytcfg?.get?.('LOGGED_IN');
            if (typeof flag === 'boolean') return flag;
            if (document.querySelector('ytd-masthead #avatar-btn')) return true;
            if (document.querySelector('ytd-masthead a[href*="accounts.google.com"]')) return false;
            return null;
        }""")
        if isinstance(flag, bool):
            state = "present" if flag else "absent"
            if self.session != state:
                self.feed_cache.clear()
                for ident, tab in self.tabs.items():
                    if tab["kind"] in PERSONAL_FEEDS:
                        self.snapshots.pop(ident, None)
            self.session = state

    async def check_session(self):
        page = await self.context.new_page()
        try:
            async with asyncio.timeout(22):
                await self.load_source(page, HOME)
                await page.wait_for_timeout(1200)
                await self.observe_session(page)
        finally:
            await page.close()

    async def feed_route(self, route, request):
        if not feed_request(request.url, request.resource_type, request.is_navigation_request()):
            await route.abort()
            return
        await self.route(route, request)

    async def source_page(self, kind, url):
        if kind in PERSONAL_FEEDS:
            if url != PERSONAL_FEEDS[kind]:
                raise ValueError("Invalid account feed URL")
            return await self.context.new_page()
        # Browser.new_page owns a fresh, isolated context. Closing the page
        # drops its storage too. Never fall back to the persistent profile.
        page = await self.context.browser.new_page(
            service_workers="block", accept_downloads=False, locale="en-US",
            proxy={"server": f"http://127.0.0.1:{self.port}", "bypass": "<-loopback>"})
        try:
            await page.add_init_script(path="/static/youtube-consent.js")
            await page.route("**/*", self.route)
            await page.route_web_socket("**/*", lambda ws: ws.close())
            return page
        except BaseException:
            await page.close()
            raise

    @staticmethod
    async def route(route, request):
        if request.resource_type not in {"image", "font", "media"} and request_allowed(
                request.url, request.resource_type, request.is_navigation_request()):
            await route.continue_()
        else:
            await route.abort()

    async def close(self):
        tasks = list(self.updating.values())
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        for ident in list(getattr(self, "reported", {})):
            with suppress(Exception):  # The service may have already stopped.
                await self.report(ident, "closed")
        try:
            if self.context:
                await self.context.close()
        finally:
            if self.driver:
                await self.driver.stop()

    async def load_source(self, page, url):
        if url in PERSONAL_FEEDS.values():
            url += "?hl=en"
        response = await page.goto(url, wait_until="domcontentloaded", timeout=16000)
        if not response or response.status >= 400:
            raise ValueError("YouTube unavailable")
        if urlsplit(page.url).hostname == "consent.youtube.com":
            # Dedicated server profile only. Decline optional cookies if
            # offered. Never click an unrelated control or accept cookies.
            reject = page.locator("button:visible").filter(
                has_text=re.compile(r"^\s*(Reject all|Afvis alle)\s*$", re.I))
            await reject.first.click(timeout=4500, no_wait_after=True)
            # The consent redirect can replace an in-flight navigation. Reopen
            # the validated destination after the server profile is updated.
            await page.wait_for_timeout(1000)
            response = await page.goto(url, wait_until="domcontentloaded", timeout=16000)
            if not response or response.status >= 400:
                raise ValueError("YouTube unavailable")
        if urlsplit(page.url).hostname not in {"www.youtube.com", "youtube.com", "m.youtube.com",
                                               "music.youtube.com"}:
            raise ValueError("Source needs an interactive session")

    async def refresh(self, kind):
        async with self.browse_lock, self.refresh_lock:
            return await self.refresh_source(kind)

    async def refresh_source(self, kind):
        routes = {"home": "", "subscriptions": "feed/subscriptions", "channels": "feed/channels"}
        if kind not in routes:
            raise ValueError("Unsupported feed")
        if kind in PERSONAL_FEEDS:
            since = int(time.time() * 1000)
            await self.cards(dict(kind=kind, url=PERSONAL_FEEDS[kind]), 0, force=True)
            self.invalidate_tabs(kind)
            return {"kind": kind, "requested_at": since, "queued": True}
        page = await self.source_page(kind, HOME + routes[kind])
        try:
            since = int(time.time() * 1000)
            await self.load_source(page, HOME + routes[kind])
            await page.wait_for_timeout(1500)
            self.invalidate_tabs(kind)
            return {"kind": kind, "requested_at": since, "queued": True}
        finally:
            await page.close()

    def invalidate_tabs(self, kind):
        for ident, tab in self.tabs.items():
            if tab["kind"] == kind:
                self.snapshots.pop(ident, None)
                self.rev += 1
                tab["navigation"] = self.rev

    async def new(self, url, background=False):
        for ident, tab in self.tabs.items():
            if tab["url"] == url:
                if not background:
                    self.active = ident
                    if not tab["live"]:
                        await self.go(ident, url, False)
                    self.rev += 1
                return ident
        if len(self.tabs) >= 24:
            raise ValueError("Close a tab before opening another")
        self.last += 1
        ident = self.last
        self.tabs[ident] = {"id": ident}
        self.history[ident] = ([], -1)
        if not background or not self.active:
            self.active = ident
        await self.go(ident, url)
        video = self.tabs[ident].get("video_id")
        if background and video:
            # Queue the same low-priority preparation as desktop. A failed
            # warmup must not prevent opening the tab normally on activation.
            with suppress(Exception):
                async with asyncio.timeout(1):
                    await self.core("/api/ingest/prepare-watch", {"video_id": video})
        return ident

    def record(self, ident, url, push=True):
        url = public_url(url)
        kind = source(url)[0]
        if kind in PERSONAL_FEEDS:
            url = PERSONAL_FEEDS[kind]
        hist, pos = self.history[ident]
        if push and (pos < 0 or hist[pos] != url):
            hist = (hist[:pos+1] + [url])[-50:]
            pos = len(hist) - 1
            self.history[ident] = hist, pos
        video = video_id(url)
        kind, query, title = source(url)
        self.tabs[ident].update(url=url, face="watch" if video else "yt", media_cache=None,
                                video_id=video, kind=kind, query=query, navigation=self.rev + 1,
                                title="" if video else title, live=True, state="live",
                                last_active_ms=int(time.time()*1000), can_back=pos > 0,
                                can_forward=pos + 1 < len(hist), playlist=None)
        self.rev += 1

    async def unload(self, ident):
        self.snapshots.pop(ident, None)
        self.tabs[ident].update(live=False, state="sleeping")
        self.rev += 1

    async def go(self, ident, url, push=True):
        self.record(ident, destination(url), push)
        self.snapshots.pop(ident, None)

    async def prefer_originals(self, items):
        # Only recommendations. An explicit search, subscription or link
        # must still lead to the upload the user selected.
        remaining = 2
        async def resolve(row):
            nonlocal remaining
            handle = LOCALIZED_CHANNELS.get(row.get("channel_id")) or row.get("creator_handle")
            if not self.http or not isinstance(handle, str) or not re.fullmatch(r"@[\w.-]{2,80}_da", handle, re.ASCII | re.I):
                return row
            vid = row["video_id"]
            hit = self.originals.get(vid)
            if hit and hit[0] > time.monotonic():
                return hit[1] or row
            if not remaining:
                return row
            remaining -= 1
            try:
                async with asyncio.timeout(7):
                    replacement = await original_upload(self.http, row, handle)
            except Exception:
                return row
            if len(self.originals) >= 256:
                self.originals.pop(next(iter(self.originals)))
            self.originals[vid] = (time.monotonic() + (21600 if replacement else 600), replacement)
            return replacement or row
        result = await asyncio.gather(*(resolve(row) for row in items))
        return videos(result)

    async def capture(self, tab, depth):
        # A browser is a source worker only. The Rust proxy ingests provider
        # responses. Return structured cards, never browser documents or events.
        started = int(time.time() * 1000)
        rows = []
        channel = ""
        page = await self.source_page(tab["kind"], tab["url"])
        failed = False
        try:
            await self.load_source(page, tab["url"])
            for step in range(depth + 1):
                if step:
                    await page.evaluate("window.scrollTo(0, document.documentElement.scrollHeight)")
                    await page.wait_for_timeout(1000)
                else:
                    # Complete as soon as the first screen has rendered. Small
                    # channels and empty feeds still get a bounded settling time.
                    with suppress(TimeoutError):
                        async with asyncio.timeout(1.0):
                            await page.wait_for_function(
                                """() => document.querySelectorAll(
                                'a[href^="/watch?"],a[href^="/shorts/"]').length >= 12""",
                                polling=60, timeout=0)
            if tab["kind"] in PERSONAL_FEEDS:
                await self.observe_session(page)
            if tab["kind"] == "channel":
                channel = (await page.title()).removesuffix(" - YouTube").strip()[:120]
            # Some channel layouts and continuation pages have no native feed
            # snapshot. Read only the bounded public video link fields in situ.
            rows = await page.evaluate("""() => {
                const out = [], seen = new Set();
                for (const link of document.querySelectorAll('a[href^="/watch?"],a[href^="/shorts/"]')) {
                    const u = new URL(link.href);
                    const id = u.searchParams.get('v') || u.pathname.split('/')[2];
                    if (!id || seen.has(id)) continue;
                    const card = link.closest('ytd-video-renderer,ytd-rich-item-renderer,ytd-grid-video-renderer,yt-lockup-view-model') || link;
                    const label = card.querySelector('#video-title,.yt-lockup-metadata-view-model__title,h3');
                    const title = (label?.textContent || link.title || link.textContent).trim();
                    if (!title) continue;
                    const author = card.querySelector('#channel-name a,.yt-content-metadata-view-model a[href^="/@"]') ||
                        card.querySelector('a[href^="/@"],a[href^="/channel/"]');
                    const href = author?.getAttribute('href') || '';
                    const ref = href.split(/[?#]/)[0].split('/');
                    const channel_id = ref[1]==='channel' && /^UC[a-zA-Z0-9_-]{22}$/.test(ref[2]) ? ref[2] : null;
                    let creator_handle;
                    try { if (href.startsWith('/@')) creator_handle = decodeURIComponent(ref[1]).slice(0,101); } catch {}
                    const age = Array.from(card.querySelectorAll('#metadata-line span,.yt-content-metadata-view-model__metadata-text'))
                        .map(n=>n.textContent.trim()).find(s=>s.length<=100 && / (?:ago|siden)$/i.test(s));
                    out.push({video_id:id,title:title.slice(0,300),
                        published_text:age || null,channel_id,creator_handle,
                        channel:author?.textContent.trim().slice(0,160) || ''});
                    seen.add(id);
                    if (out.length === 80) break;
                }
                return out;
            }""")
        except Exception:
            failed = True
        finally:
            await page.close()
        meta = await self.core("/api/feeds?kind=" + tab["kind"] + "&limit=40")
        match = next((m for m in meta if matches(m, tab)), None)
        fresh = match and match["captured_at"] >= started
        if tab["kind"] in {"home", "subscriptions"} and not fresh:
            # Old recommendation feeds may belong to a prior account.
            match = None
        cached = bool(match and not fresh and not rows)
        if match and (fresh or not rows):
            detail = await self.core("/api/feeds/" + str(match["id"]))
            rows = detail.get("items", []) + rows
        items = videos(rows)
        if tab["kind"] == "home":
            items = await self.prefer_originals(items)
        return dict(items=items, cached=cached, channel=channel,
                    failed=failed, more=bool(items and len(items) < 80 and depth < 3))

    def recent(self, kind):
        if self.session != "present" or self.signing_in or self.context is None:
            return None
        entry = self.feed_cache.get(kind)
        if not entry or time.monotonic() - entry[0] >= 1800:
            return None
        if time.monotonic() - entry[0] < 90:
            return dict(entry[1])
        if kind not in self.updating:
            self.updating[kind] = asyncio.create_task(self.revalidate(kind, entry))
        return dict(entry[1], cached=True)

    async def revalidate(self, kind, entry):
        try:
            async with self.browse_lock:
                # A login, manual refresh or timer may have overtaken us.
                if (self.feed_cache.get(kind) is not entry or self.signing_in
                        or self.session != "present" or self.context is None):
                    return
                result = await self.cards(dict(kind=kind, url=PERSONAL_FEEDS[kind]), 0, force=True)
                if result.get("items") and not result.get("failed"):
                    self.invalidate_tabs(kind)
        except Exception as exc:
            print("YouTube feed refresh unavailable", type(exc).__name__, flush=True)
        finally:
            self.updating.pop(kind, None)

    async def cards(self, tab, depth, force=False):
        kind = tab["kind"]
        if depth or kind not in PERSONAL_FEEDS or tab["url"] != PERSONAL_FEEDS[kind]:
            return await self.capture(tab, depth)
        if not force:
            old = self.recent(kind)
            if old:
                return old
        if self.session != "present":
            self.feed_cache.pop(kind, None)
        value = await self.capture(tab, depth)
        if self.session == "present" and value.get("items") and not value.get("failed"):
            self.feed_cache[kind] = (time.monotonic(), dict(value))
        return value

    async def personal_feed(self, kind, depth, force=False):
        """Read a fixed account page without activating or changing a PWA tab."""
        if kind not in ("home", "subscriptions") or type(depth) is not int or not 0 <= depth <= 3:
            raise ValueError()
        if not depth and not force:
            old = self.recent(kind)
            if old:
                return dict(old, depth=0, youtube=self.session_status())
        async with asyncio.timeout(38), self.browse_lock:
            if self.signing_in or self.context is None:
                raise RuntimeError("Browser busy")
            url = PERSONAL_FEEDS[kind]
            result = await self.cards(dict(kind=kind, url=url), depth, force)
            return dict(result, depth=depth, youtube=self.session_status())

    async def refresh_account(self):
        """Refresh from the persistent profile even when no clients are running."""
        async with self.browse_lock, self.refresh_lock:
            if self.signing_in or self.context is None:
                return
            if self.session != "present":
                await self.check_session()
            if self.session == "present":
                for kind in ("home", "subscriptions"):
                    if self.signing_in or self.session != "present":
                        break
                    await self.refresh_source(kind)

    async def account_timer(self):
        while True:
            try:
                await self.refresh_account()
            except Exception as exc:
                print("YouTube account refresh unavailable",type(exc).__name__,flush=True)
            await asyncio.sleep(1800)

    async def shorts(self, seen):
        # Use a disposable anonymous browser context, even with a signed-in Home.
        async with asyncio.timeout(35), self.browse_lock:
            if self.signing_in:
                return []
            if self.context is None:
                await self.open_worker()
            url = HOME+"shorts"
            page = await self.source_page("shorts", url)
            found = {}
            try:
                await self.load_source(page, url)
                for step in range(10):
                    if step == 4 and len(found)<4:
                        # Anonymous visitors sometimes get an empty Shorts page.
                        # Use only explicit Shorts links from public discovery.
                        await self.load_source(page, HOME+"results?search_query=%23shorts&hl=en")
                    await page.wait_for_timeout(650)
                    rows = await page.evaluate(r"""() => {
                        const out = [];
                        for(const a of document.querySelectorAll('a[href^="/shorts/"]'))
                            out.push([a.pathname.split('/')[2],a.title || a.innerText || a.ariaLabel]);
                        const add = obj => {
                            if (!obj || typeof obj !== 'object') return;
                            const id=obj.reelWatchEndpoint?.videoId;
                            if (id) out.push([id,null]);
                            for(const v of Object.values(obj)) add(v);
                        };
                        add(window.ytInitialData);
                        for(const reel of document.querySelectorAll('ytd-reel-video-renderer, ytm-reel-item-renderer')){
                            const id=reel.data?.videoId || reel.getAttribute('video-id');
                            if (id) out.push([id,reel.querySelector('h2')?.innerText]);
                        }
                        if(location.pathname.startsWith('/shorts/'))
                            out.push([location.pathname.split('/')[2],document.title]);
                        return out.slice(0,200);
                    }""")
                    for vid, title in rows:
                        if (isinstance(vid,str) and re.fullmatch(r"[a-zA-Z0-9_-]{11}",vid)
                                and vid not in seen and vid not in found):
                            found[vid] = dict(id=vid, files=["0.mp4"], live=True,
                                url=HOME+"shorts/"+vid, caption=str(title or "YouTube Short")[:300])
                    if len(found)>=12:
                        break
                    if step<4:
                        await page.keyboard.press("ArrowDown")
                    else:
                        await page.evaluate("window.scrollTo(0, document.documentElement.scrollHeight)")
                return list(found.values())[:24]
            finally:
                await page.close()

    async def browse(self, args):
        ident, navigation = args["id"], args["navigation"]
        async with self.browse_lock:
            if self.context is None and self.driver is not None:
                await self.open_worker()
            tab = self.tabs.get(ident)
            if (not tab or tab["face"] != "yt" or not tab["live"]
                    or tab["navigation"] != navigation or self.active != ident):
                raise ValueError("Tab changed")
            previous = self.snapshots.get(ident)
            if previous and not args.get("more"):
                return previous
            depth = min(3, previous["depth"] + 1) if previous else 0
            value = await self.cards(dict(tab), depth)
            if self.tabs.get(ident) is not tab or tab["navigation"] != navigation:
                raise ValueError("Tab changed")
            if previous:
                value["items"] = videos(previous["items"] + value["items"])
                value["more"] &= len(value["items"]) > len(previous["items"])
            value["depth"] = depth
            if value.get("channel"):
                tab["title"] = value["channel"]
            if value["items"] or not value["failed"]:
                self.snapshots[ident] = value
            return value

    async def report(self, ident, state):
        # Feed the desktop OpenTab rules without exposing the ingest API.
        tab = self.tabs[ident]
        url = tab["url"]
        if urlsplit(url).hostname not in ("www.youtube.com", "youtube.com", "m.youtube.com", "youtu.be"):
            return
        key = (url, state)
        if self.reported.get(ident) != key:
            await self.core("/api/ingest/tab", {"tab_id": f"tailnet-{ident}", "url": url,
                            "video_id": tab.get("video_id"), "title": tab["title"], "state": state})
            self.reported[ident] = key
            self.next_badges = 0

    async def update_badges(self):
        now = time.monotonic()
        if now < self.next_badges:
            return
        self.next_badges = now + 3
        watched = [t for t in self.tabs.values() if t.get("video_id")]
        if not watched:
            return
        ids = list(dict.fromkeys(t["video_id"] for t in watched))
        # Badges are optional. Never let a slow lookup hold the shell lock
        # indefinitely or make the whole tab list unavailable.
        with suppress(Exception):
            async with asyncio.timeout(0.35):
                info = await self.core("/api/ingest/tab-media", ids)
            for tab in watched:
                video = tab["video_id"]
                tab["media_cache"] = info["media"].get(video)
                if title := info["titles"].get(video):
                    tab["title"] = title

    async def state(self, *, badges=True):
        for ident, tab in self.tabs.items():
            await self.report(ident, "open" if tab["live"] else "hidden")
        if badges:
            await self.update_badges()
        return dict(rev=self.rev, active=self.active or None, warm_tabs=4, tabs=list(self.tabs.values()),
                    youtube=self.session_status())

    def session_status(self):
        return dict(state=self.session, active=self.signing_in, epoch=self.session_epoch)

    async def command(self, name, args):
        if name == "youtube_session_status":
            if self.session == "unknown" and not self.signing_in and not self.browse_lock.locked():
                async with self.browse_lock:
                    with suppress(Exception):
                        await self.check_session()
            return self.session_status()
        if name == "browse":
            return await self.browse(args)
        async with self.lock:
            if name == "tabs_state":
                return await self.state()
            if name == "tab_new":
                opened = await self.new(destination(args.get("url", "")))
                if args.get("include_state"):
                    return {"id": opened, "state": await self.state(badges=False)}
                return opened
            ident = args.get("id")
            if type(ident) is not int or ident not in self.tabs:
                raise ValueError("Unknown tab")
            tab = self.tabs[ident]
            if name == "tab_close":
                await self.report(ident, "closed")
                self.reported.pop(ident, None)
                await self.unload(ident)
                del self.tabs[ident], self.history[ident]
                if self.active == ident:
                    next_id = args.get("successor")
                    self.active = next_id if next_id in self.tabs else next(iter(self.tabs), 0)
                    if self.active and not self.tabs[self.active]["live"]:
                        await self.go(self.active, self.tabs[self.active]["url"], False)
            elif name == "tab_activate":
                self.active = ident
                if not tab["live"]:
                    await self.go(ident, tab["url"], False)
                self.rev += 1
            elif name == "tab_hibernate" and tab["face"] == "yt":
                await self.unload(ident)
            elif name == "tab_open_video":
                vid = args["video_id"]
                if not re.fullmatch(r"[a-zA-Z0-9_-]{11}", vid):
                    raise ValueError("Invalid YouTube video")
                url = HOME + "watch?v=" + vid
                if args.get("background"):
                    return await self.new(url, True)
                await self.go(ident, url)
                tab["playlist"] = args.get("playlist")
            elif name == "tab_go":
                await self.go(ident, args["input"])
            elif name == "tab_reload":
                self.feed_cache.pop(tab["kind"], None)
                await self.go(ident, tab["url"], False)
            elif name in ("tab_back", "tab_forward"):
                hist, pos = self.history[ident]
                pos += 1 if name == "tab_forward" else -1
                if 0 <= pos < len(hist):
                    self.history[ident] = hist, pos
                    await self.go(ident, hist[pos], False)
            else:
                raise ValueError("Unavailable tab command")
