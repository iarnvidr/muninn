"""Unix-only Tailscale Serve gateway for Muninn's desktop service."""
import asyncio
import hashlib
import os
from pathlib import Path
import re
import sys

from aiohttp import ClientSession, ClientTimeout, DummyCookieJar, UnixConnector, web
from aiohttp.web_response import ContentCoding
from yarl import URL

sys.path.append("/opt/muninn-preview")
from tabs import Tabs
from signin import PROFILE, signin
from social import Social

SOCKET = Path("/socket/muninn.sock")
CORE = "http://127.0.0.1:47872"
STATIC = Path("/static")
API = re.compile(
    r"/api/(?:automation|cache|captures|channel-groups|channels|disk|entries|featured|feeds|"
    r"history|jobs|library|logs|organization|playlist|proxy|rules|search|settings|setup|"
    r"status|subscriptions|tabs|tools|video|watch|ingest/playback)(?:/[a-zA-Z0-9._-]+)*"
)
ASSET = re.compile(r"/ui/(?:vendor/)?[a-zA-Z0-9_.-]+")
MEDIA = re.compile(r"/(?:media|thumb)/[a-zA-Z0-9_.-]+")
HLS = re.compile(r"/h/tailnet/[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+")
PRIVATE = {"Cache-Control": "private, no-store", "X-Content-Type-Options": "nosniff",
           "Referrer-Policy": "no-referrer", "X-Frame-Options": "DENY",
           "Cross-Origin-Resource-Policy": "same-origin"}


def authorize(request, host, owner):
    # Serve rewrites Host to localhost. Only Serve and the optional owner-only
    # Authelia gateway may reach this socket. Never bind this handler to TCP.
    h = request.headers
    if (not owner or h.getall("Tailscale-User-Login", []) != [owner]
            or h.getall("Host", []) not in ([host], ["localhost"])):
        raise web.HTTPForbidden()
    origins = h.getall("Origin", [])
    if origins and origins != ["https://" + host]:
        raise web.HTTPForbidden()
    # Native share shortcuts have no browser Origin. Limit that exception to a
    # single owner-only JSON operation with a non-simple custom header.
    shortcut = (request.method == "POST" and request.path == "/api/ingest"
                and not origins and not h.getall("Sec-Fetch-Site", [])
                and h.getall("X-Muninn-Client", []) == ["shortcut"]
                and h.get("Content-Type","").split(";")[0].strip().lower() == "application/json")
    if request.method not in ("GET", "HEAD") and not shortcut:
        # 'tailnet' is a fixed UI marker. The real credential stays in here.
        if (origins != ["https://" + host] or h.getall("Authorization", []) != ["Bearer tailnet"]
                or h.get("Sec-Fetch-Site") == "cross-site"):
            raise web.HTTPForbidden()
    if request.raw_path.split("?")[0] != request.path or ".." in request.path or "//" in request.path:
        raise web.HTTPBadRequest()


def asset_response(request, body, headers):
    # Only public build assets. Leave account data and seekable media untouched.
    response = web.Response(body=body, headers=headers, zlib_executor_size=32768)
    response.headers["Vary"] = "Accept-Encoding"
    encodings = request.headers.get("Accept-Encoding", "").lower().split(",")
    if request.method == "GET" and any(item.strip() == "gzip" for item in encodings):
        response.enable_compression(force=ContentCoding.gzip)
    return response


def local_file(request, name, mime):
    return asset_response(request, (STATIC / name).read_bytes(), {**PRIVATE, "Content-Type": mime})


async def gateway(request):
    app = request.app
    authorize(request, app["host"], app["owner"])
    path = request.path
    # The authenticated public edge omits Fetch-Dest. Ignore service worker
    # precache requests when the browser supplies the header directly.
    if path == "/ui/" and request.method == "GET" and request.headers.get("Sec-Fetch-Dest") in (None, "document"):
        app["social"].warm_feeds()
    if path == "/api/social/youtube/session" and request.method == "GET":
        status = await app["tabs"].command("youtube_session_status", {})
        return web.json_response(dict(status, signin="https://"+app["host"]+"/youtube/signin"), headers=PRIVATE)
    if path == "/api/social/youtube/feed" and request.method == "POST":
        try:
            data = await request.json()
            seen = data.get("seen", []) if isinstance(data, dict) else None
            if not isinstance(seen, list) or len(seen)>100 or not all(
                    isinstance(v,str) and re.fullmatch(r"[a-zA-Z0-9_-]{11}",v) for v in seen):
                raise ValueError()
        except (ValueError,TypeError):
            raise web.HTTPBadRequest() from None
        try:
            posts = await app["tabs"].shorts(set(seen))
            if posts:
                return web.json_response({"posts":posts}, headers=PRIVATE)
        except Exception as exc:
            print("Shorts unavailable", type(exc).__name__, flush=True)
        return web.json_response({"error":"No more Shorts available. Try again."},headers=PRIVATE,status=503)
    if path in ("/api/social/youtube/home","/api/social/youtube/subscriptions") and request.method == "POST":
        try:
            data = await request.json()
            if (not isinstance(data, dict) or "depth" not in data or set(data) - {"depth", "refresh"}
                    or not isinstance(data.get("refresh", False), bool)):
                raise ValueError()
            result = await app["tabs"].personal_feed(path.rsplit("/",1)[1], data["depth"], data.get("refresh", False))
            return web.json_response(result, headers=PRIVATE)
        except (ValueError,TypeError):
            raise web.HTTPBadRequest() from None
        except Exception:
            return web.json_response({"error":"YouTube is unavailable on the server."},headers=PRIVATE,status=503)
    if path == "/api/ingest" or path.startswith("/api/social/"):
        return await app["social"].handle(request, PRIVATE)
    if path.startswith(("/youtube/", "/instagram/", "/tiktok/")):
        return await signin(request)
    read = request.method in ("GET", "HEAD")
    if read and path in ("/", "/app", "/app/", "/ui"):
        raise web.HTTPFound("/ui/")
    if read and path in ("/ui/bridge.js", "/ui/bridge.css", "/ui/mobile.css",
                         "/ui/mobile.js", "/ui/manifest.webmanifest"):
        return local_file(request, path[4:], {".js": "application/javascript", ".css": "text/css",
                                      ".webmanifest": "application/manifest+json"}[Path(path).suffix])
    if read and path == "/ui/sw.js":
        body = (STATIC / "sw.js").read_text().replace("__BUILD__", app["build"])
        return web.Response(text=body, content_type="application/javascript", headers=PRIVATE)
    if read and path in ("/ui/icon-192.png", "/ui/icon-512.png"):
        return web.Response(body=(Path("/icons") / path[4:]).read_bytes(), content_type="image/png",
                            headers=PRIVATE)
    if path == "/api/feeds/refresh" and request.method == "POST":
        try:
            data = await request.json()
            return web.json_response(await app["tabs"].refresh(data["kind"]), headers=PRIVATE)
        except (ValueError, KeyError, TypeError):
            raise web.HTTPBadRequest() from None
        except Exception:
            return web.json_response({"error": "YouTube did not load. Check online mode and retry."},
                                     headers=PRIVATE, status=502)
    if path == "/shell" and request.method == "POST":
        try:
            data = await request.json()
            value = await app["tabs"].command(data["name"], data.get("args") or {})
            return web.json_response(value, headers=PRIVATE)
        except (ValueError, KeyError, TypeError, AttributeError):
            return web.json_response({"error": "Unsupported tab action or invalid YouTube URL."},
                                     headers=PRIVATE, status=400)
        except Exception:
            raise web.HTTPBadGateway(text="Server browser unavailable") from None
    if not (API.fullmatch(path) or read and (path in ("/health", "/ui/") or ASSET.fullmatch(path)
                                             or MEDIA.fullmatch(path) or HLS.fullmatch(path))):
        raise web.HTTPNotFound()
    if path == "/ui/mock.js" or path.startswith("/api/tools/"):
        raise web.HTTPNotFound()
    headers = {k: request.headers[k] for k in ("Content-Type", "Range", "If-Range") if k in request.headers}
    token = app["token"]
    headers["X-Muninn-Token"] = token
    target = URL(CORE + path.replace("/h/tailnet/", "/h/" + token + "/"), encoded=True)
    params = [(k, v) for k, v in request.query.items() if k != "token"]
    async with app["http"].request(request.method, target, headers=headers, params=params,
                                   data=await request.read() or None, allow_redirects=False) as upstream:
        # New search hits can arrive before Core's artwork cache. Resolve only
        # fixed-host YouTube JPEGs on the server, never a caller-provided URL.
        if (upstream.status == 404 and request.method == "GET"
                and re.fullmatch(r"/thumb/[A-Za-z0-9_-]{11}", path)):
            try:
                async with app["http"].get("https://i.ytimg.com/vi/" + path[7:] + "/mqdefault.jpg",
                        allow_redirects=False, timeout=ClientTimeout(total=6)) as cover:
                    if (cover.status == 200 and cover.content_type == "image/jpeg"
                            and 0 < (cover.content_length or 0) <= 524288):
                        return web.Response(body=await cover.read(), content_type="image/jpeg", headers=PRIVATE)
            except (OSError, asyncio.TimeoutError):
                pass
        copied = {k: upstream.headers[k] for k in ("Content-Type", "Content-Range", "Accept-Ranges")
                  if k in upstream.headers}
        copied.update(PRIVATE)
        if path == "/ui/" or API.fullmatch(path) or path.endswith(".m3u8"):
            # Scrub all local capability paths, including those in status JSON.
            body = (await upstream.read()).replace(token.encode(), b"tailnet")
            if path == "/ui/":
                body = body.replace(b'width=device-width, initial-scale=1"',
                                    b'width=device-width, initial-scale=1, viewport-fit=cover"')
                body = body.replace(b"</head>", b'<link rel="manifest" href="/ui/manifest.webmanifest">'
                                    b'<link rel="apple-touch-icon" href="/ui/icon-192.png">'
                                    b'<link rel="stylesheet" href="/ui/bridge.css">'
                                    b'<link rel="stylesheet" href="/ui/mobile.css"></head>')
                body = body.replace(b'<script src="/ui/app.js">', b'<script src="/ui/bridge.js"></script>'
                                    b'<script src="/ui/mobile.js"></script>'
                                    b'<script src="/ui/app.js">')
                # Keep the JS and CSS on the same release even when an older
                # service worker is serving a cached shell during an upgrade.
                body = re.sub(rb'((?:src|href)="/ui/[a-zA-Z0-9._/-]+\.(?:js|css))"',
                              lambda match: match[1] + b'?v=' + app["build"].encode() + b'"', body)
            return web.Response(body=body, status=upstream.status, headers=copied)
        if (request.method == "GET" and upstream.status == 200 and "Range" not in request.headers
                and ASSET.fullmatch(path) and path.endswith((".js", ".css"))):
            return asset_response(request, await upstream.read(), copied)
        if "Content-Length" in upstream.headers:
            copied["Content-Length"] = upstream.headers["Content-Length"]
        response = web.StreamResponse(status=upstream.status, headers=copied)
        await response.prepare(request)
        try:
            async for chunk in upstream.content.iter_chunked(256 * 1024):
                await response.write(chunk)
            await response.write_eof()
        except ConnectionResetError:
            pass  # Seeking closes the previous HTTP Range request.
        return response


async def lifetime(app):
    # Stock muninn-service prints a local token on stdout. Never log it.
    child = await asyncio.create_subprocess_exec("muninn-service", "--port", "47872",
        stdout=asyncio.subprocess.DEVNULL,
        env={**{k: v for k, v in os.environ.items() if k != "TAILNET_LOGIN"},
             "MUNINN_YOUTUBE_PROFILE": str(PROFILE)})

    async def monitor():
        await child.wait()
        os.kill(os.getpid(), 15)

    task = asyncio.create_task(monitor())
    tabs = Tabs()
    try:
        async with ClientSession(cookie_jar=DummyCookieJar(),
                                 timeout=ClientTimeout(total=None, sock_connect=5, sock_read=180)) as http:
            for _ in range(120):
                try:
                    token = (Path.home() / "token").read_text().strip()
                    async with http.get(CORE + "/api/proxy", headers={"X-Muninn-Token": token}) as r:
                        r.raise_for_status()
                        port = (await r.json())["info"]["port"]
                        break
                except OSError:
                    await asyncio.sleep(.2)
            else:
                raise RuntimeError("Service unavailable")
            async def core(path, data=None):
                async with http.request("POST" if data else "GET", CORE + path, json=data,
                                        headers={"X-Muninn-Token": token}) as response:
                    response.raise_for_status()
                    return await response.json()

            try:
                tabs.http = http
                await tabs.start(port, core)
                app.update(token=token, tabs=tabs, http=http)
                async with Social(Path.home() / "social", tabs.driver, http) as social:
                    app["social"] = social
                    timer = asyncio.create_task(tabs.account_timer())
                    try:
                        yield
                    finally:
                        timer.cancel()
                        await asyncio.gather(timer,return_exceptions=True)
            finally:
                await tabs.close()
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        if child.returncode is None:
            child.terminate()
            try:
                await asyncio.wait_for(child.wait(), 10)
            except asyncio.TimeoutError:
                child.kill()
                await child.wait()


async def check():
    async with ClientSession(connector=UnixConnector(path=str(SOCKET))) as client:
        async with client.get("http://localhost/health",
                              headers={"Tailscale-User-Login": os.environ["TAILNET_LOGIN"]}) as r:
            if r.status != 200 or not (await r.json()).get("ok"):
                raise SystemExit(1)


if __name__ == "__main__":
    if sys.argv[1:] == ["--check"]:
        asyncio.run(check())
    else:
        host, owner = os.environ["PUBLIC_HOST"], os.environ["TAILNET_LOGIN"]
        if not re.fullmatch(r"[a-z0-9.-]+\.ts\.net:[0-9]{1,5}", host) or not owner.strip():
            raise SystemExit("Set PUBLIC_HOST and TAILNET_LOGIN")
        app = web.Application(client_max_size=1024 * 1024)
        build = hashlib.sha256(Path(__file__).read_bytes())
        for asset in sorted(STATIC.iterdir()):
            build.update(asset.read_bytes())
        app.update(host=host, owner=owner, build=build.hexdigest()[:16])
        app.cleanup_ctx.append(lifetime)
        app.router.add_route("*", "/{path:.*}", gateway)
        os.umask(0o077)
        web.run_app(app, path=str(SOCKET), access_log=None, print=None, shutdown_timeout=10)
