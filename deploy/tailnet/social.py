"""Owner-only social archive. Profiles, expiring URLs and files stay on the server."""
import asyncio
import gzip
from contextlib import asynccontextmanager, suppress
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import tempfile
import time
from urllib.parse import urlsplit

from aiohttp import web
from signin import chrome_path

PROVIDERS = ("instagram", "tiktok")
LIMIT = 384 * 1024 * 1024
LOGIN = {"instagram": "https://www.instagram.com/accounts/login/",
         "tiktok": "https://www.tiktok.com/login"}
IG = "https://www.instagram.com/api/v1/"
ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"


def canonical(platform, value):
    """Only direct post URLs, never arbitrary downloader inputs or redirects."""
    if not isinstance(value, str) or len(value) > 2048:
        raise ValueError()
    u = urlsplit(value.strip())
    if u.scheme != "https" or u.netloc.lower() not in {platform+".com", "www."+platform+".com", "m."+platform+".com"}:
        raise ValueError()
    if platform == "instagram":
        m = re.fullmatch(r"/(?:[^/]+/)?(p|reels?|tv)/([a-zA-Z0-9_-]{4,64})/?", u.path)
        if m:
            return "https://www.instagram.com/p/" + m[2] + "/"
    if platform == "tiktok":
        m = re.fullmatch(r"/(@[\w.-]{1,96})/(video|photo)/(\d{10,24})/?", u.path, re.ASCII)
        if m:
            return "https://www.tiktok.com" + u.path.rstrip("/")
    raise ValueError()


def key(platform, url):
    code = url.rstrip("/").rsplit("/", 1)[-1]
    return hashlib.sha256((platform+":"+code).encode()).hexdigest()[:32]


def instagram_pk(code):
    pk = 0
    for c in code:
        pk = pk*64+ALPHABET.index(c)
    return pk


def count(value):
    if str(value).isascii() and str(value).isdigit() and len(str(value)) <= 15:
        return int(value)
    return None


def comment_page(platform, packet, parent, cursor):
    """Keep provider profiles, signed media and other opaque metadata server-side."""
    ig = platform == "instagram"
    field = "child_comments" if ig and parent else "comments"
    items = packet.get(field)
    total = count(packet.get(("child_comment_count" if parent else "comment_count") if ig else "total"))
    if items is None and total == 0:
        items = []
    if not isinstance(items, list):
        raise ValueError()
    comments = []
    for item in items[:100]:
        if not isinstance(item, dict):
            continue
        ident = str(item.get("pk" if ig else "cid"))
        user = item.get("user") or {}
        text = item.get("text")
        if not re.fullmatch(r"[0-9]{1,32}", ident) or not isinstance(user, dict):
            continue
        if not text and (item.get("image_list") or item.get("giphy_media_info") or item.get("sticker")):
            text = "[Media]"
        if not isinstance(text, str) or not text:
            continue
        author = user.get("username" if ig else "unique_id") or user.get("nickname") or "Unknown"
        likes = count(item.get("comment_like_count" if ig else "digg_count"))
        comments.append(dict(id=ident, author=str(author)[:150], text=text[:6000],
            created=count(item.get("created_at" if ig else "create_time")),
            likes=str(likes) if likes is not None else "",
            replies=count(item.get("child_comment_count" if ig else "reply_comment_total")) or 0))
    after = None
    if packet.get("has_more") and count(packet.get("cursor")):
        after = str(packet["cursor"])
    return dict(comments=comments, total=total, cursor=after if after != cursor else None)


def create_db(root):
    root.mkdir(exist_ok=True, mode=0o700, parents=True)
    db = sqlite3.connect(root / "catalog.sqlite")
    db.row_factory = sqlite3.Row
    db.executescript("""
        PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS posts (
          id TEXT PRIMARY KEY, platform TEXT, url TEXT, created REAL, author TEXT DEFAULT '',
          caption TEXT DEFAULT '', transcript TEXT DEFAULT '', tags TEXT DEFAULT '',
          saved INTEGER DEFAULT 0, liked INTEGER DEFAULT 0, links INTEGER DEFAULT 0,
          files TEXT DEFAULT '[]', poster TEXT DEFAULT '', state TEXT DEFAULT 'link', error TEXT DEFAULT '');
        CREATE TABLE IF NOT EXISTS kept_posts (post_id TEXT PRIMARY KEY REFERENCES posts(id));
        CREATE TABLE IF NOT EXISTS accounts (platform TEXT PRIMARY KEY, connected INTEGER DEFAULT 0,
          last REAL DEFAULT 0, status TEXT DEFAULT '');
    """)
    with db:
        db.executemany("INSERT OR IGNORE INTO accounts(platform) VALUES(?)", [(p,) for p in PROVIDERS])
    return db


def remember(db, platform, value, label, author="", caption="", created=None):
    if label not in ("saved", "liked", "links"):
        raise ValueError()
    url = canonical(platform, value)
    ident = key(platform, url)
    db.execute(f"""INSERT INTO posts(id,platform,url,created,{label},author,caption)
        VALUES(?,?,?,?,1,?,?) ON CONFLICT(id) DO UPDATE SET {label}=1,
        author=coalesce(nullif(excluded.author,''),posts.author),
        caption=coalesce(nullif(excluded.caption,''),posts.caption)""",
        (ident, platform, url, created or time.time(), str(author or "")[:150], str(caption or "")[:6000]))
    return ident


def instagram_liked_codes(body):
    """Extract only the post codes from the Likes grid's web layout data."""
    data = json.loads(body.removeprefix("for (;;);"))
    pending = [data]
    while pending:
        value = pending.pop()
        if isinstance(value,dict):
            pending.extend(reversed(value.values()))
        elif isinstance(value,list):
            pending.extend(reversed(value))
        elif isinstance(value,str) and "media_code" in value and "media_image_url" in value:
            # The layout is a serialized string, not executable code.
            yield from re.findall(
                r'"media_id",\s*"media_code",\s*"media_product_type",\s*"media_type",'
                r'\s*"media_image_url",[^)]{1,160}\),\s*\([^,]{1,60},\s*"[0-9_]{10,50}",'
                r'\s*"([a-zA-Z0-9_-]{4,64})"',value.replace("\\",""))


def first_url(candidates):
    if isinstance(candidates, dict):
        candidates = candidates.get("urlList") or candidates.get("url_list")
    if isinstance(candidates, str):
        return candidates
    for item in candidates or []:
        if isinstance(item, str):
            return item
        if isinstance(item, dict) and item.get("url"):
            return item["url"]
    return ""


def extract(platform, item):
    if platform == "instagram":
        item = item.get("media") or item
        code = item.get("code") or item.get("shortcode")
        if not code:
            raise ValueError()
        url = canonical(platform, "https://www.instagram.com/p/"+code)
        author = (item.get("user") or item.get("owner") or {}).get("username")
        caption = (item.get("caption") or {}).get("text")
        nodes = item.get("carousel_media") or [n["node"] for n in
                 (item.get("edge_sidecar_to_children") or {}).get("edges", [])] or [item]
        sources = []
        for n in nodes:
            video = first_url(n.get("video_versions")) or n.get("video_url")
            image = first_url((n.get("image_versions2") or {}).get("candidates")) or n.get("display_url")
            sources.append(video or image)
    else:
        author = (item.get("author") or {}).get("uniqueId")
        caption = item.get("desc")
        photos = (item.get("imagePost") or {}).get("images")
        kind = "photo" if photos else "video"
        url = canonical(platform, f"https://www.tiktok.com/@{author}/{kind}/{item.get('id')}")
        sources = [first_url(n.get("imageURL")) for n in photos] if photos else [
            first_url((item.get("video") or {}).get("playAddr"))]
    return url, author, caption, sources


def media_url(platform, url):
    hosts = {"instagram": ("cdninstagram.com", "fbcdn.net"),
             "tiktok": ("tiktokcdn.com", "tiktokcdn-us.com", "tiktokcdn-eu.com", "tiktokv.com",
                        "tiktok.com", "tiktokv.us", "byteoversea.com")}
    parsed = urlsplit(url or "")
    return (parsed.scheme == "https" and parsed.port in (None, 443) and not parsed.username
            and any((parsed.hostname or "").endswith("."+h) for h in hosts[platform]))


def extension(head):
    if head.startswith(b"\xff\xd8\xff"):
        return "jpg"
    if head.startswith(b"\x89PNG\r\n\x1a\n"):
        return "png"
    if head[:4] == b"RIFF" and head[8:12] == b"WEBP":
        return "webp"
    if head[4:8] == b"ftyp" and head[8:12] not in (b"avif", b"heic", b"mif1"):
        return "mp4"
    raise ValueError()


def connection(data, name):
    """Find a Relay connection in an embedded post or a pagination response."""
    if isinstance(data, dict):
        if isinstance(data.get(name), dict) and isinstance(data[name].get("edges"), list):
            return data[name]
        data = data.values()
    elif not isinstance(data, list):
        return None
    for value in data:
        if (result := connection(value, name)) is not None:
            return result


class InstagramDiscussion:
    """One read-only post page per profile. Let the site request each continuation."""
    def __init__(self, page, url):
        self.page, self.url = page, url
        self.pages = {}
        self.pending = asyncio.Queue(12)
        page.on("response", self.note)

    def note(self, response):
        if response.status != 200 or urlsplit(response.url).hostname != "www.instagram.com":
            return
        name = response.request.headers.get("x-fb-friendly-name","")
        if name == "PolarisPostCommentsPaginationQuery" and not self.pending.full():
            self.pending.put_nowait(response)

    async def initial(self):
        await self.page.add_init_script("""document.addEventListener('play',e=>e.target.pause?.(),true)""")
        await self.page.goto(self.url,wait_until="domcontentloaded",timeout=18000)
        if "/accounts/login" in self.page.url:
            raise PermissionError()
        if canonical("instagram",self.page.url) != self.url:
            raise ValueError()
        scripts = await self.page.locator('script[type="application/json"]').evaluate_all("""
          nodes=>nodes.filter(n=>n.textContent.includes('"comments_connection"')).map(n=>n.textContent)
        """)
        for script in scripts:
            found = connection(json.loads(script), "comments_connection")
            if found is not None:
                return found
        raise ValueError("No discussion in post")

    async def more(self):
        if self.pending.empty():
            await self.page.evaluate("""()=>{
              for(let n=document.querySelector('a[href*="/c/"]') || document.querySelector('time');n;n=n.parentElement){
                if(n.scrollHeight>n.clientHeight && /auto|scroll/.test(getComputedStyle(n).overflowY)){
                  n.scrollTop=n.scrollHeight;return;
                }
              }
              window.scrollTo(0,document.documentElement.scrollHeight);
            }""")
        response = await asyncio.wait_for(self.pending.get(),9)
        return connection(await response.json(),"comments_connection")

    async def replies(self, parent):
        # Scope the button to the row containing this comment's permalink.
        link = self.page.locator(f'a[href*="/c/{parent}/"]').first
        row = link.locator('xpath=ancestor::div[.//*[@role="button" and contains(., "repl")]][1]')
        toggle = row.get_by_role("button",name=re.compile(r"^(View|Load).*repl",re.I)).first
        def child_response(r):
            return (r.status == 200 and urlsplit(r.url).hostname == "www.instagram.com"
                    and "ChildComments" in r.request.headers.get("x-fb-friendly-name","")
                    and parent in (r.request.post_data or ""))
        async with self.page.expect_response(child_response,timeout=10000) as waiting:
            await toggle.click(timeout=5500)
        return connection(await (await waiting.value).json(),"child_comments_connection")

    async def read(self, parent, cursor):
        index = int(cursor or 0)
        pages = self.pages.setdefault(parent,[])
        if index < len(pages):
            return pages[index]
        if index != len(pages) or (index and not pages[-1]["cursor"]):
            raise ValueError()
        if parent:
            if not any(item["id"] == parent for page in self.pages.get(None,[]) for item in page["comments"]):
                raise ValueError()
            data = await self.replies(parent)
        else:
            data = await self.more() if index else await self.initial()
        if not data:
            raise ValueError()
        info = data.get("page_info") or {}
        field = "child_comments" if parent else "comments"
        packet = {field:[edge["node"] for edge in data["edges"]], "cursor":index+1,
                  "has_more":info.get("has_next_page") or (parent and info.get("has_previous_page"))}
        result = comment_page("instagram",packet,parent,cursor)
        pages.append(result)
        return result


class LiveFeed:
    """One short-lived recommendation page per provider, shared with the library worker."""
    def __init__(self, platform, browser):
        self.platform, self.browser = platform, browser
        self.queue = asyncio.Queue(12)
        self.sources = {}
        self.details = {}
        self.urls = {}
        self.discussion = None
        self.last = time.monotonic()
        self.page = None
        self.first_batch = None
        self.served_at = None
        self.started = set()
        self.preview = None
        self.origin = "https://www."+platform+".com/"

    def note(self, response):
        u = urlsplit(response.url)
        if response.status != 200 or u.hostname != "www."+self.platform+".com":
            return
        if self.platform == "instagram":
            if ("graphql" not in u.path or response.request.headers.get("x-fb-friendly-name")
                    != "PolarisClipsTabDesktopPaginationQuery"):
                return
        elif u.path != "/api/recommend/item_list/":
            return
        if not self.queue.full():
            self.queue.put_nowait(response)

    def decode(self, packet):
        ig = self.platform == "instagram"
        nodes = ([edge["node"] for edge in packet["data"]["xdt_api__v1__clips__home__connection_v2"]["edges"]]
                 if ig else packet.get("itemList", []))
        posts = []
        for node in nodes[:40]:
            try:
                url, author, caption, sources = extract(self.platform, node)
                ident = key(self.platform, url)
                if (ident in self.sources or not 1 <= len(sources) <= 40 or
                        not all(media_url(self.platform, src) for src in sources)):
                    continue
                video = not node.get("imagePost") if not ig else bool(
                    (node.get("media") or node).get("video_versions") or node.get("video_url"))
                files = [str(n)+(".mp4" if video else ".jpg") for n in range(len(sources))]
                posts.append(dict(id=ident, url=url, files=files, live=True,
                                  comment_count=count((node.get("media") or node).get("comment_count")
                                      if ig else (node.get("stats") or {}).get("commentCount")),
                                  author=str(author or "")[:150], caption=str(caption or "")[:4000]))
                self.sources[ident] = dict(zip(files, sources))
                self.urls[ident] = url
                self.details[ident] = (author, caption)
                if len(self.sources) > 160:
                    oldest = next(iter(self.sources))
                    del self.sources[oldest], self.details[oldest], self.urls[oldest]
                    self.started.discard(oldest)
            except (ValueError, KeyError, TypeError, AttributeError):
                continue
        return posts

    async def next(self, reset):
        self.last = time.monotonic()
        if not self.page or self.page.is_closed():
            self.page = await self.ctx.new_page()
            self.page.on("response", self.note)
            await self.page.add_init_script("""document.addEventListener('play',e=>{
                if(e.target.tagName==='VIDEO'){ e.target.muted=true; e.target.pause(); }
            },true)""")
            reset = True
        if reset:
            self.queue = asyncio.Queue(12)
            # A recommendation request can complete well before the site has
            # finished loading its scripts, especially on a busy server.
            await self.page.goto(self.origin+("reels/" if self.platform=="instagram" else ""),
                                 wait_until="commit", timeout=18000)
        for step in range(13):
            if self.queue.empty() and (not reset or step):
                await self.page.keyboard.press("ArrowDown")
            try:
                response = await asyncio.wait_for(self.queue.get(), 8 if reset and not step else 0.9)
                posts = self.decode(await response.json())
                if posts:
                    return posts
            except (TimeoutError, KeyError, TypeError, ValueError):
                continue
        raise ValueError("No recommendations")

    async def chunk(self, source, start, end):
        # The provider URL comes exclusively from this page. No caller-supplied
        # destination, cookies or headers are forwarded.
        if not media_url(self.platform, source):
            raise ValueError()
        self.last = time.monotonic()
        end = min(start+2097151, end)
        response = await self.ctx.request.get(source, max_redirects=0, timeout=18000,
            headers={"Referer":self.origin, "Range":f"bytes={start}-{end}"})
        try:
            mime = response.headers.get("content-type","").split(";")[0]
            if mime not in ("video/mp4","image/jpeg","image/webp","image/png","application/octet-stream"):
                raise ValueError()
            if response.status not in (200,206):
                raise ValueError()
            body = await response.body()
            if response.status == 206:
                match = re.fullmatch(r"bytes (\d+)-(\d+)/(\d+)",response.headers.get("content-range",""))
                if not match or int(match[1]) != start or int(match[2])+1 != start+len(body):
                    raise ValueError()
                size = int(match[3])
            else:
                size = len(body)
                body = body[start:end+1]
            if not body or size > LIMIT or start+len(body)>size:
                raise ValueError()
            return body, size, mime
        finally:
            await response.dispose()

    def available(self, now):
        if not self.first_batch or now-self.first_batch[0] >= 300:
            return []
        posts = self.first_batch[1]
        # A quick page reload should restore the opening batch. On a later
        # visit continue with clips that have never been requested.
        if self.served_at is not None and now-self.served_at >= 30:
            posts = [p for p in posts if p["id"] not in self.started]
        return [p for p in posts if p["id"] in self.sources]

    def prepare(self, post):
        source = self.sources.get(post["id"], {}).get("0.mp4")
        if not source or (self.preview and self.preview[0] == source):
            return
        if self.preview and not self.preview[1].done():
            return

        async def prefix():
            try:
                body, size, mime = await self.chunk(source, 0, 262143)
                return body[:262144], size, mime
            except Exception:
                return None  # The real request can retry via the ordinary range path.

        self.preview = (source, asyncio.create_task(prefix()))

    async def first_range(self, source, start, end):
        if start < 262144 and self.preview and self.preview[0] == source:
            result = await asyncio.shield(self.preview[1])
            if result and start < len(result[0]):
                body, size, mime = result
                return body[start:end+1], size, mime
        return await self.chunk(source, start, min(end, start+262143))

    async def stream(self, request, source, headers):
        raw = request.headers.get("Range")
        match = re.fullmatch(r"bytes=(\d{1,15})-(\d{0,15})", raw or "bytes=0-")
        if not match:
            raise web.HTTPRequestRangeNotSatisfiable()
        start, end = int(match[1]), int(match[2] or LIMIT)
        if end < start or start >= LIMIT:
            raise web.HTTPRequestRangeNotSatisfiable()
        async with asyncio.timeout(25):
            # Send the first bytes without waiting for a full 2 MiB range.
            self.last = time.monotonic()
            data, size, mime = await self.first_range(source, start, end)
        last = min(size-1,end)
        h = dict(headers, **{"Accept-Ranges":"bytes","Content-Length":str(last-start+1)})
        if raw:
            h["Content-Range"] = f"bytes {start}-{last}/{size}"
        response = web.StreamResponse(status=206 if raw else 200, headers=h)
        response.content_type = mime
        await response.prepare(request)
        # A swipe or seek cancels the previous browser range request.
        with suppress(ConnectionError):
            if request.method != "HEAD":
                while True:
                    await response.write(data)
                    start += len(data)
                    if start > last or not request.transport or request.transport.is_closing():
                        break
                    data, _, _ = await self.chunk(source, start, last)
            await response.write_eof()
        return response


class Social:
    def __init__(self, root, driver, http):
        self.root, self.driver, self.http = root, driver, http
        self.db = create_db(root)
        self.login = None
        self.live = {}
        self.opening = {}
        self.last_warm = {}
        self.locks = {p: asyncio.Lock() for p in PROVIDERS}
        self.comment_locks = {p: asyncio.Lock() for p in PROVIDERS}
        self.queue = asyncio.Queue()
        self.pending = set()
        self.sources = {}  # Short-lived provider URLs never enter the catalog.
        self.epoch = time.time_ns()
        self.library_cache = {}

    def profile(self, platform):
        return self.root / ("browser-" + platform)

    def account(self, platform):
        return self.db.execute("SELECT * FROM accounts WHERE platform=?", (platform,)).fetchone()

    def login_url(self, platform):
        return "https://www."+platform+".com/" if self.account(platform)["connected"] else LOGIN[platform]

    def schedule(self, platform, ident="", check=False):
        if (platform, ident) in self.pending:
            return
        self.pending.add((platform, ident))
        self.queue.put_nowait((platform, ident, check))
        if ident:
            with self.db:
                self.db.execute("UPDATE posts SET state='pending',error='' WHERE id=?", (ident,))

    async def __aenter__(self):
        for row in self.db.execute("SELECT platform,id FROM posts WHERE state='pending'").fetchall():
            self.schedule(*row)
        self.tasks = [asyncio.create_task(self.worker()), asyncio.create_task(self.timer())]
        return self

    async def __aexit__(self, *exc):
        tasks = [*self.tasks, *self.opening.values()]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        for platform in list(self.live):
            await self.end_feed(platform)
        self.db.close()

    async def end_feed(self, platform):
        feed = self.live.pop(platform, None)
        if feed:
            if feed.preview:
                feed.preview[1].cancel()
                await asyncio.gather(feed.preview[1], return_exceptions=True)
            with suppress(Exception):
                await feed.browser.__aexit__(None, None, None)

    async def live_feed(self, platform):
        if platform not in self.live:
            feed = LiveFeed(platform, self.browser(platform))
            feed.ctx = await feed.browser.__aenter__()
            self.live[platform] = feed
        return self.live[platform]

    async def recommendations(self, platform, reset):
        async with self.locks[platform]:
            if self.login == platform:
                return []
            try:
                async with asyncio.timeout(39):
                    feed = await self.live_feed(platform)
                    try:
                        posts = await feed.next(reset)
                    except ValueError:
                        if reset:
                            raise
                        posts = await feed.next(True)
                    if posts:
                        feed.first_batch = (time.monotonic(), posts)
                        feed.served_at = None if reset else time.monotonic()
                        if reset:
                            feed.prepare(posts[0])
                    return posts
            except Exception as exc:
                # Keep previous playable posts if just the next page failed.
                print("Recommendations unavailable", platform, type(exc).__name__, flush=True)
                feed = self.live.get(platform)
                if feed and (not feed.sources or not feed.ctx.browser or not feed.ctx.browser.is_connected()):
                    await self.end_feed(platform)
                return []

    def begin_open(self, platform):
        task = asyncio.create_task(self.recommendations(platform, True))
        self.opening[platform] = task
        task.add_done_callback(lambda _: self.opening.pop(platform, None))
        return task

    def warm_feeds(self):
        # Only on foreground app activity. No periodic fetches while idle,
        # no writes to the archive and no interference with an active feed.
        now = time.monotonic()
        for platform in PROVIDERS:
            if (self.login == platform or platform in self.opening or self.locks[platform].locked()
                    or not self.account(platform)["connected"]
                    or now-self.last_warm.get(platform, -300) < 60):
                continue
            feed = self.live.get(platform)
            if feed:
                if now-feed.last < 60:
                    continue
                remaining = feed.available(now)
                if remaining:
                    feed.prepare(remaining[0])
                    continue
            self.last_warm[platform] = now
            self.begin_open(platform)

    async def open_recommendations(self, platform):
        # A reload can disconnect the first client while Chromium is starting.
        # Share that work and keep the result only while its media is still live.
        feed = self.live.get(platform)
        now = time.monotonic()
        available = feed.available(now) if feed else []
        if available:
            feed.last = now
            if feed.served_at is None or now-feed.served_at >= 30:
                feed.first_batch = (feed.first_batch[0], available)
                feed.served_at = now
                feed.prepare(available[0])
            return available
        task = self.opening.get(platform)
        if task is None:
            if self.locks[platform].locked():
                return None
            task = self.begin_open(platform)
        posts = await asyncio.shield(task)
        feed = self.live.get(platform)
        if feed and posts and feed.served_at is None:
            feed.served_at = time.monotonic()
        return posts

    async def timer(self):
        while True:
            for p in PROVIDERS:
                a = self.account(p)
                if a["connected"] and time.time()-a["last"] >= 43200:
                    self.schedule(p)
                if p in self.live and not self.locks[p].locked():
                    async with self.locks[p]:
                        if time.monotonic()-self.live[p].last > 300:
                            await self.end_feed(p)
            await asyncio.sleep(45)

    async def handle(self, request, headers):
        path = request.path.removeprefix("/api/social/")
        if path == "warm" and request.method == "POST":
            self.warm_feeds()
            return web.json_response({"ok": True}, headers=headers)
        read = request.method in ("GET", "HEAD")
        lookup = re.fullmatch(r"post/([a-f0-9]{32})", path)
        if read and lookup:
            row = self.db.execute("SELECT platform FROM posts WHERE id=?", (lookup[1],)).fetchone()
            if not row:
                raise web.HTTPNotFound(text="Saved post not found.")
            path = row["platform"]
        stream = re.fullmatch(r"stream/([a-f0-9]{32})/(\d{1,2}\.(?:mp4|jpg))",path)
        if read and stream:
            for feed in list(self.live.values()):
                source = feed.sources.get(stream[1],{}).get(stream[2])
                if source:
                    try:
                        if request.method == "GET":
                            feed.started.add(stream[1])
                        return await feed.stream(request,source,headers)
                    except (web.HTTPException,ConnectionError):
                        raise
                    except Exception:
                        raise web.HTTPBadGateway() from None
            raise web.HTTPGone()
        match = re.fullmatch(r"file/([a-f0-9]{32})/(\d{1,5}\.(?:mp4|jpg|webp|png|m4a|mp3))", path)
        if read and match:
            file = self.root / match[1] / match[2]
            if not file.is_file() or file.resolve() != file:
                raise web.HTTPNotFound()
            return web.FileResponse(file, headers=headers)
        if request.path == "/api/ingest" and request.method == "POST":
            try:
                body = await request.json()
                domain = urlsplit(body["url"]).hostname
            except (ValueError,TypeError,KeyError,AttributeError):
                domain = None
            platform = next((p for p in PROVIDERS if domain and
                (domain == p+".com" or domain.endswith("."+p+".com"))), None)
            if not platform:
                return web.json_response({"error":"Share an Instagram or TikTok link."},status=400,headers=headers)
            action = "add"
        else:
            platform, _, action = path.partition("/")
        if platform not in PROVIDERS:
            raise web.HTTPNotFound()

        def reply(data, status=200):
            return web.json_response(data, status=status, headers=headers)

        if (read and not action) or (request.method == "POST" and action == "library"):
            version = self.db.execute("PRAGMA data_version").fetchone()[0]
            revision = f"{self.epoch}-{self.db.total_changes}-{version}"
            a = self.account(platform)
            busy = any(p == platform for p, _ in self.pending) or self.login == platform
            info = dict(revision=revision, busy=busy, connected=bool(a["connected"]),
                status="Sign-in window open" if self.login == platform else
                       "Updating library…" if busy else a["status"],
                signin="https://"+request.app["host"]+"/"+platform+"/signin")
            if action == "library":
                try:
                    body = await request.json()
                except (ValueError,TypeError):
                    raise web.HTTPBadRequest() from None
                if not isinstance(body,dict) or not isinstance(body.get("revision"),str):
                    raise web.HTTPBadRequest()
                if body["revision"] == revision:
                    return reply(info)
            # Keep one compressed representation per provider. The revision
            # covers this connection as well as OCR and other external writes.
            compress = "gzip" in (x.strip().lower() for x in request.headers.get("Accept-Encoding", "").split(","))
            def packed(body):
                return web.Response(body=body, content_type="application/json",
                    headers={**headers, "Content-Encoding":"gzip", "Vary":"Accept-Encoding"})
            cached = self.library_cache.get(platform)
            if not lookup and compress and cached and cached[0] == info:
                return packed(cached[1])
            rows = []
            exports = {}
            if self.db.execute("SELECT 1 FROM sqlite_master WHERE name='inbox_exports'").fetchone():
                for item in self.db.execute("""SELECT e.post_id,e.status,e.name,e.url FROM inbox_exports e
                        JOIN posts p ON e.post_id=p.id WHERE p.platform=? AND e.consumer='mealie'""",(platform,)):
                    exports[item["post_id"]] = dict(item)
            analyzed = self.db.execute("SELECT 1 FROM sqlite_master WHERE name='analysis'").fetchone()
            columns = "p.*, k.post_id IS NOT NULL AS kept"
            source = "posts p LEFT JOIN kept_posts k ON k.post_id=p.id"
            if analyzed:
                columns += """,a.transcript AS speech,a.speech_state,a.ocr,a.ocr_state,
                    a.category,a.subcategory,a.audio,a.classifier"""
                source += " LEFT JOIN analysis a ON p.id=a.post_id"
            query = f"SELECT {columns} FROM {source} WHERE p.platform=?"
            args = (platform,)
            if lookup:
                query += " AND p.id=?"
                args += (lookup[1],)
            else:
                query += " ORDER BY p.created DESC"
            for r in self.db.execute(query, args):
                post = dict(r)
                post["kept"] = bool(post["kept"])
                if post["id"] in exports:
                    post["mealie"] = exports[post["id"]]
                post["transcript"] = post.pop("speech",None) or post["transcript"]
                post["labels"] = [k for k in ("saved","liked","links") if post.pop(k)]
                post["files"] = json.loads(post["files"])
                if lookup:
                    return reply(post)
                rows.append(post)
            response = reply(dict(posts=rows, **info))
            if compress:
                body = await asyncio.to_thread(gzip.compress, response.body, compresslevel=2)
                self.library_cache[platform] = (info, body)
                return packed(body)
            return response
        if request.method != "POST":
            raise web.HTTPNotFound()
        try:
            data = await request.json()
            if not isinstance(data, dict):
                raise ValueError()
            if action == "comments":
                ident, parent, cursor = data.get("id"), data.get("parent"), data.get("cursor")
                if (not isinstance(ident,str) or not re.fullmatch("[a-f0-9]{32}",ident) or
                        parent is not None and (not isinstance(parent,str) or not re.fullmatch("[0-9]{1,32}",parent)) or
                        cursor is not None and (not isinstance(cursor,str) or not re.fullmatch("[0-9]{1,15}",cursor))):
                    return reply({"error":"Invalid comment request."},400)
                feed = self.live.get(platform)
                url = feed.urls.get(ident) if feed else None
                if not url:
                    row = self.db.execute("SELECT url FROM posts WHERE platform=? AND id=?",(platform,ident)).fetchone()
                    if not row:
                        return reply({"error":"Post expired."},410)
                    url = row["url"]
                try:
                    async with asyncio.timeout(34), self.comment_locks[platform]:
                        # Serialize discussion cursors, but release the provider lock before
                        # reading the separate Instagram page or the TikTok request API.
                        async with self.locks[platform]:
                            if self.login == platform:
                                return reply({"error":"Sign-in in progress."},409)
                            if request.transport is None or request.transport.is_closing():
                                raise ConnectionResetError()
                            url = canonical(platform,url)
                            feed = self.live.get(platform)
                            if platform == "instagram":
                                feed = await self.live_feed(platform)
                                discussion = feed.discussion
                                if not parent and not cursor:
                                    if discussion:
                                        await discussion.page.close()
                                    discussion = feed.discussion = InstagramDiscussion(await feed.ctx.new_page(),url)
                                if not discussion or discussion.url != url:
                                    return reply({"error":"Discussion expired."},410)
                            elif not feed:
                                # A temporary profile must remain exclusively owned until closed.
                                async with self.browser(platform) as ctx:
                                    return reply(await self.tiktok_comments(ctx,url,parent,cursor))
                            feed.last = time.monotonic()
                        if platform == "instagram":
                            return reply(await discussion.read(parent,cursor))
                        return reply(await self.tiktok_comments(feed.ctx,url,parent,cursor))
                except PermissionError:
                    return reply({"error":"Check sign-in."},403)
                except Exception as exc:
                    print("Comments unavailable", platform, type(exc).__name__, flush=True)
                    return reply({"error":"Comments unavailable."},502)
            if action == "feed":
                if self.login == platform:
                    return reply({"error":"Sign-in in progress."},409)
                if data.get("reset") is True:
                    posts = await self.open_recommendations(platform)
                elif self.locks[platform].locked() or platform in self.opening:
                    posts = None
                else:
                    posts = await self.recommendations(platform, False)
                if posts is None:
                    return reply({"error":"Library busy. Try again shortly."},409)
                if not posts:
                    return reply({"error":"No more posts returned. Retry or check sign-in."},503)
                # Only durable archive IDs can be shared as Muninn links.
                ids = [post["id"] for post in posts]
                marks = ",".join("?" for _ in ids)
                stored = {r[0] for r in self.db.execute(
                    f"SELECT id FROM posts WHERE platform=? AND id IN ({marks})", [platform, *ids])}
                return reply({"posts":[dict(post, saved=post["id"] in stored) for post in posts]})
            if action == "add":
                url = await self.resolve(platform, data["url"])
                feed = self.live.get(platform)
                info = feed.details.get(key(platform,url), ("","")) if feed else ("","")
                with self.db:
                    ident = remember(self.db, platform, url, "links", *info)
                if self.db.execute("SELECT files FROM posts WHERE id=?", (ident,)).fetchone()[0] == "[]":
                    if platform in self.live and ident in self.live[platform].sources:
                        self.sources[ident] = list(self.live[platform].sources[ident].values())
                    self.schedule(platform, ident)
                return reply({"ok":True,"id":ident,"platform":platform}, 202)
            if action == "sync":
                if not self.account(platform)["connected"]:
                    return reply({"error":"Sign in before syncing saved and liked posts."}, 409)
                self.schedule(platform)
                return reply({"ok":True}, 202)
            ident = data["id"]
            if not isinstance(ident,str) or not self.db.execute(
                    "SELECT 1 FROM posts WHERE id=? AND platform=?", (ident,platform)).fetchone():
                raise ValueError()
            if action == "retry":
                self.schedule(platform, ident)
            elif action == "keep" and isinstance(data.get("kept"), bool):
                with self.db:
                    if data["kept"]:
                        self.db.execute("INSERT OR IGNORE INTO kept_posts(post_id) VALUES(?)", (ident,))
                    else:
                        self.db.execute("DELETE FROM kept_posts WHERE post_id=?", (ident,))
            elif action == "edit" and isinstance(data.get("tags"), str):
                with self.db:
                    self.db.execute("UPDATE posts SET tags=? WHERE id=?", (data["tags"].strip()[:250], ident))
            else:
                raise ValueError()
            return reply({"ok":True})
        except (ValueError, KeyError, TypeError):
            return reply({"error":"Use a direct HTTPS post, reel or video link for this service."},400)

    async def resolve(self, platform, value):
        if platform == "tiktok" and isinstance(value,str) and re.fullmatch(
                r"https://(?:(?:vm|vt)\.tiktok\.com/|www\.tiktok\.com/t/)[\w-]{4,36}/?(?:\?.*)?", value):
            try:
                async with self.http.get(value.split("?")[0], allow_redirects=False, timeout=10) as r:
                    value = r.headers.get("Location")
            except Exception:
                raise ValueError() from None
        return canonical(platform,value)

    @asynccontextmanager
    async def browser(self, platform):
        if platform in self.live:
            ctx = self.live[platform].ctx
            before = set(ctx.pages)
            try:
                yield ctx
            finally:
                for page in set(ctx.pages)-before:
                    with suppress(Exception):
                        await page.close()
            return
        ctx = await self.driver.chromium.launch_persistent_context(str(self.profile(platform)),
            executable_path=chrome_path(), headless=True, chromium_sandbox=True, service_workers="block",
            accept_downloads=False, args=["--mute-audio", "--disable-background-networking",
                                          "--disk-cache-size=16777216", "--media-cache-size=8388608",
                                          "--disable-extensions", "--password-store=basic"])
        try:
            ctx.set_default_timeout(12000)
            yield ctx
        finally:
            await ctx.close()

    async def worker(self):
        while True:
            platform, ident, check = await self.queue.get()
            try:
                async with self.locks[platform]:
                    if not ident:
                        await self.sync(platform,check)
                    else:
                        await self.fetch(platform,ident)
            except Exception:
                with self.db:
                    if ident:
                        self.db.execute("""UPDATE posts SET state='link', error=? WHERE id=?""",
                            ("Link saved. Media unavailable. Try signing in or refreshing later.",ident))
                    else:
                        self.db.execute("UPDATE accounts SET status=?,last=? WHERE platform=?",
                            ("Could not check the account. Open sign-in and try again.",time.time(),platform))
            finally:
                self.pending.discard((platform,ident))
                self.queue.task_done()

    async def ig(self, ctx, endpoint, params=None):
        response = await ctx.request.get(IG+endpoint, params=params or {}, timeout=18000, max_redirects=0,
            headers={"X-IG-App-ID":"567067343352427" if endpoint=="feed/liked/" else "936619743392459",
                     "Referer":"https://www.instagram.com/", "Accept":"application/json"})
        try:
            if response.status in (401,403) or 300 <= response.status < 400:
                raise PermissionError()
            if response.status == 404:
                raise FileNotFoundError("Instagram feed endpoint unavailable")
            data = await response.json()
            if data.get("message") == "login_required":
                raise PermissionError()
            if not response.ok or data.get("status") != "ok":
                raise ValueError()
            return data
        finally:
            await response.dispose()

    async def tiktok_comments(self, ctx, url, parent, cursor):
        code = url.rstrip("/").rsplit("/",1)[1]
        endpoint = "https://www.tiktok.com/api/comment/list/"
        params = dict(aid="1988",count="20",cursor=cursor or "0")
        if parent:
            endpoint += "reply/"
            params.update(item_id=code,comment_id=parent)
        else:
            params.update(aweme_id=code)
        response = await ctx.request.get(endpoint,params=params,timeout=18000,max_redirects=0,
                                         headers={"Referer":url,"Accept":"application/json"})
        try:
            if response.status in (401,403):
                raise PermissionError()
            packet = await response.json()
            if not response.ok or packet.get("status_code") != 0:
                raise ValueError()
        finally:
            await response.dispose()
        return comment_page("tiktok",packet,parent,cursor)

    async def instagram_feed(self, ctx, label):
        endpoint = "feed/saved/posts/" if label=="saved" else "feed/liked/"
        cursor, seen = "", set()
        for _ in range(100):
            try:
                data = await self.ig(ctx,endpoint,{"max_id":cursor} if cursor else {})
            except (FileNotFoundError, json.JSONDecodeError):
                async for batch in self.instagram_page(ctx,label):
                    yield batch
                return
            items = data["items"]
            yield items
            cursor = str(data.get("next_max_id") or data.get("max_id") or "")
            if not items or not cursor or data.get("more_available") is False:
                return
            if cursor in seen:
                raise ValueError()
            seen.add(cursor)
            await asyncio.sleep(1)
        raise ValueError()

    async def instagram_page(self,ctx,label):
        # Some web accounts no longer receive the JSON feeds. Read only the
        # signed-in account's own Saved or Likes page, never a redirected Home.
        page = await ctx.new_page()
        layouts = asyncio.Queue()
        def capture_layout(response):
            u = urlsplit(response.url)
            if (u.hostname=="www.instagram.com" and u.path=="/async/wbloks/fetch/"
                    and response.ok and urlsplit(page.url).path.rstrip("/")==path.rstrip("/")):
                layouts.put_nowait(response)
        try:
            path = "/your_activity/interactions/likes/"
            if label == "saved":
                await page.goto("https://www.instagram.com/",wait_until="domcontentloaded",timeout=30000)
                await page.locator('a[href^="/direct/inbox"]').first.wait_for(state="attached")
                profile = await page.evaluate(r"""()=>{
                  const link = [...document.querySelectorAll('a[href]')].find(a=>
                    a.querySelector('img') && /^\/[\w.]{1,30}\/$/.test(a.pathname));
                  return link?.pathname;
                }""")
                if not re.fullmatch(r"/[a-zA-Z0-9._]{1,30}/",profile or ""):
                    raise PermissionError()
                path = profile+"saved/all-posts/"
            else:
                page.on("response",capture_layout)
            await page.goto("https://www.instagram.com"+path,wait_until="domcontentloaded",timeout=30000)
            cards = page.locator('main a[href*="/p/"],main a[href*="/reel/"]')
            scroll = cards if label=="saved" else page.locator('main [role="button"] img')
            await scroll.first.wait_for(state="attached",timeout=15000)
            seen = set()
            empty = 0
            for _ in range(100):
                current = urlsplit(page.url)
                if current.hostname!="www.instagram.com" or current.path.rstrip("/")!=path.rstrip("/"):
                    raise PermissionError()
                batch = []
                while not layouts.empty():
                    layout = layouts.get_nowait()
                    with suppress(json.JSONDecodeError):
                        for code in instagram_liked_codes(await layout.text()):
                            if code not in seen:
                                seen.add(code)
                                batch.append({"code":code})
                for href in await cards.evaluate_all("nodes=>nodes.map(a=>a.href)"):
                    with suppress(ValueError):
                        code = canonical("instagram",href).split("/")[-2]
                        if code not in seen:
                            seen.add(code)
                            batch.append({"code":code})
                if batch:
                    empty = 0
                    yield batch
                else:
                    empty += 1
                    if empty >= 3:
                        if not seen:
                            raise ValueError("No matching posts")
                        return
                await scroll.last.scroll_into_view_if_needed()
                await page.evaluate("window.scrollTo(0,document.body.scrollHeight)")
                await asyncio.sleep(2)
            raise ValueError("Page limit")
        finally:
            await page.close()

    async def tiktok_feed(self, ctx, label):
        page = await ctx.new_page()
        segments = {"/api/user/collect/item_list/","/api/collection/item_list/"} if label=="saved" else {"/api/favorite/item_list/"}
        selector = '[data-e2e="favorites-tab"]' if label=="saved" else '[data-e2e="liked-tab"]'
        responses = asyncio.Queue()
        def collect(r):
            u = urlsplit(r.url)
            if u.hostname=="www.tiktok.com" and u.path in segments:
                responses.put_nowait(r)
        page.on("response", collect)
        try:
            await page.goto("https://www.tiktok.com/",wait_until="domcontentloaded",timeout=30000)
            user = await page.evaluate("""()=>{
              const root=JSON.parse(document.querySelector('script#__UNIVERSAL_DATA_FOR_REHYDRATION__')?.textContent||'{}');
              return root.__DEFAULT_SCOPE__?.['webapp.app-context']?.user?.uniqueId;
            }""")
            if not user:
                profile = page.locator('a[data-e2e="nav-profile"], [data-e2e="nav-profile"] a').first
                href = await profile.get_attribute("href")
                user = urlsplit(href or "").path.removeprefix("/@").rstrip("/")
            if not re.fullmatch(r"[\w.-]{1,96}",user or "",re.ASCII):
                raise PermissionError()
            await page.goto("https://www.tiktok.com/@"+user,wait_until="domcontentloaded",timeout=30000)
            if "/login" in page.url:
                raise PermissionError()
            await page.locator('[data-e2e="edit-profile-entrance"]').first.wait_for(state="attached")
            tab = page.locator(selector).first
            if not await tab.count():
                tab = page.get_by_text("Favorites" if label=="saved" else "Liked",exact=True).first
            await tab.click()
            previous = None
            for _ in range(100):
                try:
                    r = await asyncio.wait_for(responses.get(),6)
                except asyncio.TimeoutError:
                    # Card layout served to some browser profiles.
                    cards = page.locator('[data-e2e="user-post-item"] a[href*="/@"]')
                    selected = set()
                    for _ in range(100):
                        urls = await cards.evaluate_all("nodes=>nodes.map(a=>a.href)")
                        batch = []
                        for url in dict.fromkeys(urls):
                            with suppress(ValueError):
                                post = canonical("tiktok", url).split("/")
                                if post[-1] in selected:
                                    continue
                                selected.add(post[-1])
                                batch.append({"id":post[-1], "author":{"uniqueId":post[-3][1:]},
                                    "imagePost":{"images":[{}]} if post[-2]=="photo" else {}})
                        if not selected:
                            raise ValueError()
                        if not batch:
                            return
                        yield batch
                        await page.evaluate("window.scrollTo(0,document.body.scrollHeight)")
                        await asyncio.sleep(2)
                    raise ValueError("Page limit")
                data = await r.json()
                if data.get("statusCode",0) or not isinstance(data.get("itemList"),list):
                    raise ValueError()
                ids = tuple(str(item.get("id")) for item in data["itemList"])
                if ids and ids==previous:
                    continue
                previous = ids
                yield data["itemList"]
                if not data.get("hasMore"):
                    return
                await page.evaluate("window.scrollTo(0,document.body.scrollHeight)")
            raise ValueError()
        finally:
            await page.close()

    async def sync(self, platform, check):
        good, failed, added = [], [], 0
        feed = self.instagram_feed if platform=="instagram" else self.tiktok_feed
        authorized = False
        started = time.time()
        async with self.browser(platform) as ctx:
            for label in ("saved","liked"):
                try:
                    async for batch in feed(ctx,label):
                        authorized = True
                        fresh = 0
                        for item in batch:
                            try:
                                url, author, caption, sources = extract(platform,item)
                            except (AttributeError, KeyError, ValueError, TypeError):
                                continue
                            old = self.db.execute("SELECT * FROM posts WHERE id=?", (key(platform,url),)).fetchone()
                            with self.db:
                                ident = remember(self.db,platform,url,label,author,caption,started-added*.01)
                            if not old or not old[label]:
                                fresh += 1
                                added += 1
                            if not old or (old["state"]=="link" and (check or not old["error"])):
                                if sources and all(sources) and len(sources) <= 40:
                                    self.sources[ident] = sources
                                self.schedule(platform,ident)
                        if batch and not fresh and not check:
                            break
                    good.append(label)
                except Exception:
                    failed.append(label)
        message = ("Synced "+" and ".join(good)+f" · {added} new" if good else "Sync incomplete")
        if failed:
            message += " · Couldn't load "+" or ".join(failed)+". Check your account and retry."
        with self.db:
            self.db.execute("UPDATE accounts SET status=?,connected=?,last=? WHERE platform=?",
                (message,int(authorized),time.time(),platform))

    async def fetch(self, platform, ident):
        row = self.db.execute("SELECT * FROM posts WHERE id=?",(ident,)).fetchone()
        url, sources, author, caption = row["url"], [], "", ""
        sources = self.sources.pop(ident,[])
        if sources:
            try:
                await self.store_media(platform,ident,url,sources,author,caption,guest=False)
                return
            except Exception:
                # The CDN link may have expired while waiting for earlier downloads.
                sources = []
        async with self.browser(platform) as ctx:
            if platform=="instagram" and self.account(platform)["connected"]:
                pk = instagram_pk(url.rstrip("/").split("/")[-1])
                with suppress(Exception):
                    data = await self.ig(ctx,f"media/{pk}/info/")
                    _,author,caption,sources = extract(platform,data["items"][0])
            if not sources or not all(sources):
                page = await ctx.new_page()
                with suppress(Exception):
                    await page.goto(url, wait_until="domcontentloaded",timeout=30000)
                    if platform=="tiktok":
                        node = page.locator("script#__UNIVERSAL_DATA_FOR_REHYDRATION__")
                        doc = json.loads(await node.text_content(timeout=5000))
                        item = doc["__DEFAULT_SCOPE__"]["webapp.video-detail"]["itemInfo"]["itemStruct"]
                        if item["id"] == url.split("/")[-1]:
                            _,author,caption,sources = extract(platform,item)
                    else:
                        code = url.split("/")[-2]
                        item = await page.evaluate("""code=>{
                          for(const s of document.querySelectorAll('script[type="application/json"]')){
                            if(!s.textContent.includes(code))continue;
                            const todo=[JSON.parse(s.textContent)];
                            while(todo.length){
                              const v=todo.pop();
                              if(!v || typeof v!=='object')continue;
                              if((v.code===code || v.shortcode===code) &&
                                (v.image_versions2 || v.video_url || v.display_url || v.carousel_media))return v;
                              todo.push(...Object.values(v));
                            }
                          }
                        }""",code)
                        if item:
                            _,author,caption,sources = extract(platform,item)
                if platform=="tiktok" and not sources and "/photo/" in url:
                    with suppress(Exception):
                        images = page.locator('[data-e2e="feed-video"]').first.locator(
                            '.swiper-slide:not(.swiper-slide-duplicate) img')
                        await images.first.wait_for(state="attached",timeout=6000)
                        if canonical(platform,page.url) == url:
                            sources = await images.evaluate_all("nodes=>nodes.map(i=>i.currentSrc || i.src)")
                            author = url.split("/")[-3][1:]
                            caption = await page.locator('meta[property="og:description"]').get_attribute(
                                "content", timeout=1500)
        await self.store_media(platform,ident,url,sources,author,caption)

    async def store_media(self,platform,ident,url,sources,author,caption,guest=True):
        with tempfile.TemporaryDirectory(dir=self.root) as tmp:
            directory = Path(tmp)
            files = []
            if sources and all(sources) and len(sources) <= 40:
                try:
                    for n, source in enumerate(sources):
                        files.append(await self.download(source, platform, directory, n))
                except Exception:
                    files = []
            if not files:
                if not guest:
                    raise ValueError()
                meta = await self.guest_video(directory,url)
                files = ["0.mp4"]
                author = meta.get("uploader") or author
                caption = meta.get("description") or meta.get("title") or caption
            if files[0].endswith(".mp4"):
                await self.command("ffmpeg","-v","error","-nostdin","-protocol_whitelist","file",
                    "-i",str(directory/files[0]),"-frames:v","1","-vf","scale=480:-2",str(directory/"999.jpg"))
                poster = "999.jpg"
            else:
                poster = files[0]
            target = self.root / ident
            target.mkdir(exist_ok=True)
            for name in set(files+[poster]):
                (directory/name).replace(target/name)
            with self.db:
                self.db.execute("""UPDATE posts SET state='ready',error='',files=?,poster=?,
                    author=coalesce(nullif(?,''),author),caption=coalesce(nullif(?,''),caption)
                    WHERE id=?""",(json.dumps(files),poster,str(author or "")[:150],str(caption or "")[:6000],ident))
                if self.db.execute("SELECT 1 FROM sqlite_master WHERE name='analysis'").fetchone():
                    self.db.execute("DELETE FROM analysis WHERE post_id=?",(ident,))
            for old in target.iterdir():
                if (old.name not in files and old.name!=poster and old.name not in ("998.mp3","998.m4a")
                        and not old.name.startswith("preview-") and old.is_file()):
                    old.unlink()

    async def download(self, source, platform, directory, n):
        if not media_url(platform,source):
            raise ValueError()
        if platform in self.live:
            feed = self.live[platform]
            body, size, _ = await feed.chunk(source,0,LIMIT)
            name = str(n)+"."+extension(body[:16])
            with (directory/name).open("wb") as file:
                file.write(body)
                while file.tell()<size:
                    body, _, _ = await feed.chunk(source,file.tell(),size-1)
                    file.write(body)
            return name
        async with self.http.get(source,allow_redirects=False,timeout=100,
                headers={"Referer":"https://www."+platform+".com/"}) as r:
            if r.status != 200 or (r.content_length or 0)>LIMIT:
                raise ValueError()
            head = await r.content.readexactly(16)
            name = str(n)+"."+extension(head)
            with (directory/name).open("wb") as file:
                file.write(head)
                async for chunk in r.content.iter_chunked(131072):
                    if file.tell()+len(chunk)>LIMIT:
                        raise ValueError()
                    file.write(chunk)
            return name

    async def command(self,*args):
        process = await asyncio.create_subprocess_exec(*args,stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL)
        try:
            if await asyncio.wait_for(process.wait(),150):
                raise ValueError()
        finally:
            if process.returncode is None:
                with suppress(ProcessLookupError):
                    process.kill()
                await process.wait()

    async def guest_video(self,directory,url):
        # No authentication material or browser-specific arguments go to yt-dlp.
        await self.command("yt-dlp","--ignore-config","--no-playlist","--playlist-items","1",
            "--no-cache-dir","--max-filesize",str(LIMIT),"--retries","1","--write-info-json",
            "-f","b[ext=mp4]","-o",str(directory/"guest.%(ext)s"),"--",url)
        video = directory/"guest.mp4"
        with video.open("rb") as f:
            if extension(f.read(16))!="mp4" or video.stat().st_size>LIMIT:
                raise ValueError()
        video.replace(directory/"0.mp4")
        return json.loads((directory/"guest.info.json").read_text())
