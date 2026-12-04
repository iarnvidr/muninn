"""Container entry point and authenticated gateway; never exposes Chromium/CDP."""
from __future__ import annotations
import asyncio
import contextlib
import hashlib
import json
import os
import re
from collections import OrderedDict
import ipaddress
import secrets
import shutil
import socket
from pathlib import Path
from aiohttp import web, ClientSession, ClientTimeout, TCPConnector, ClientError, DummyCookieJar
from yarl import URL
from browser import Browser
from thumbnails import PublicResolver, TIKTOK_ID, MAX_COVER_BYTES, image_type, remember_covers

HOP = {"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade", "content-length"}
ROOT = Path(__file__).resolve().parent


def origin_ip(host):
    try:
        return ipaddress.ip_address(host) if host else None
    except ValueError:
        return None


def config():
    origin = os.environ["MUNINN_WEB_ORIGIN"]
    try:
        p = URL(origin.rstrip("/"))
        host, port = p.host, p.explicit_port
    except (ValueError, TypeError):
        raise RuntimeError("MUNINN_WEB_ORIGIN must be an exact origin") from None
    ip = origin_ip(host)
    if (p.scheme not in {"https", "http"} or not host or p.user is not None or p.password is not None
            or p.path not in {"", "/"} or p.raw_path not in {"", "/"}
            or p.query or p.fragment or p.raw_query_string or p.raw_fragment):
        raise RuntimeError("MUNINN_WEB_ORIGIN must be an exact origin")
    # Plain HTTP is permitted only on WireGuard-protected tailnet or loopback IP transport.
    if p.scheme != "https" and not (ip and (ip in ipaddress.ip_network("100.64.0.0/10") or ip in ipaddress.ip_network("127.0.0.0/8"))):
        raise RuntimeError("Remote access requires HTTPS")
    authority = p.host.lower() + ((":" + str(port)) if port else "")
    return str(p).rstrip("/"), authority


def validate_request(request, origin: str, authority: str):
    if request.host.lower() != authority:
        raise web.HTTPForbidden(text="Unexpected host")
    request_origin = request.headers.get("Origin")
    if request_origin is not None and request_origin != origin:
        raise web.HTTPForbidden(text="Unexpected origin")
    if request.method not in {"GET", "HEAD"} and (
        request_origin != origin or request.headers.get("X-Muninn-Client") != "pwa"
    ):
        raise web.HTTPForbidden(text="Browser action requires same-origin PWA request")


def resolve_trusted_traefik():
    # This is the actual Docker network peer, never X-Forwarded-For.
    peers = {ipaddress.ip_address(info[4][0]) for info in
             socket.getaddrinfo("traefik", 8082, type=socket.SOCK_STREAM)}
    if not peers or any(peer.is_loopback or peer.is_unspecified for peer in peers):
        raise RuntimeError("Missing non-loopback Traefik network peer")
    return peers


def trusted_owner(request):
    transport = request.transport
    address = transport.get_extra_info("peername") if transport else None
    try:
        peer = ipaddress.ip_address(address[0]) if address else None
    except ValueError:
        return False
    # ForwardAuth must replace Remote-User, not merely append a browser value.
    return (peer in request.app.get("proxy_ips", set())
            and request.headers.getall("Remote-User", []) == ["esben"]
            and request.headers.getall("X-Forwarded-Proto", []) == ["https"]
            and not request.headers.getall("X-Muninn-Gateway-Auth", []))


def internal_identity_headers(request):
    # A private caller cannot bypass the middleware by reaching browser helpers.
    if not trusted_owner(request):
        raise web.HTTPForbidden(text="Untrusted gateway authentication")
    return {"Host": request.app["authority"],
            "Remote-User": "esben", "X-Forwarded-Proto": "https",
            "X-Muninn-Gateway-Auth": request.app["gateway_secret"]}


@web.middleware
async def boundary(request, handler):
    validate_request(request, request.app["origin"], request.app["authority"])
    if (request.app["auth_mode"] == "authelia" and request.path != "/health"
            and not trusted_owner(request)):
        raise web.HTTPForbidden(text="Untrusted proxy or owner identity")
    try:
        response = await handler(request)
    except web.HTTPException as error:
        if request.path.startswith("/desktop/"):
            error.headers["Cache-Control"] = "no-store"
        raise
    except ValueError as error:
        response = web.json_response({"error": str(error)}, status=400)
    except Exception:
        # Provider errors, action text and URLs may contain private account data.
        response = web.json_response({"error": "Server browser operation failed. Reload the tab or reset the browser session."}, status=502)
    if not response.prepared:
        response.headers.update({"Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer"})
    return response


async def authenticated(request):
    headers = (internal_identity_headers(request)
               if request.app.get("auth_mode") == "authelia"
               else {"Host": request.app["authority"], "Cookie": request.headers.get("Cookie", "")})
    async with request.app["http"].get("http://127.0.0.1:47872/api/session", headers=headers, allow_redirects=False) as response:
        if response.status != 200:
            raise web.HTTPUnauthorized(text="Connect to Muninn before using the server browser")


async def client_capture_status(request):
    await authenticated(request)
    if not request.app.get("client_proxy"):
        raise web.HTTPNotFound()
    try:
        _, writer = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", 47874), 2)
        writer.close()
        await writer.wait_closed()
    except (OSError, TimeoutError):
        return web.json_response({"mode": "client-proxy", "ready": False}, status=503)
    return web.json_response({"mode": "client-proxy", "ready": True})


async def browser_state(request):
    await authenticated(request)
    if request.app.get("client_proxy"):
        raise web.HTTPGone(text="Remote browser retired")
    return web.json_response(await request.app["browser"].state())


async def browser_action(request):
    await authenticated(request)
    if request.app.get("client_proxy"):
        raise web.HTTPGone(text="Remote browser retired")
    value = await request.json()
    if not isinstance(value, dict):
        raise ValueError("Expected an action object")
    return web.json_response(await request.app["browser"].action(value))


async def browser_frame(request):
    await authenticated(request)
    if request.app.get("client_proxy"):
        raise web.HTTPGone(text="Remote browser retired")
    image = await request.app["browser"].frame(request.query.get("tab", ""))
    return web.Response(body=image, content_type="image/jpeg")


async def cover_art(request):
    # Fetch only covers from previously authenticated, parsed Core snapshots.
    await authenticated(request)
    ident = request.match_info["video_id"]
    if not TIKTOK_ID.fullmatch(ident):
        raise web.HTTPNotFound()
    url = request.app["covers"].get(ident)
    if url is None:
        raise web.HTTPNotFound()
    try:
        async with request.app["thumb_http"].get(
            URL(url, encoded=True), allow_redirects=False,
            headers={"Accept":"image/jpeg,image/png,image/webp"}
        ) as upstream:
            if upstream.status != 200:
                raise web.HTTPNotFound()
            if int(upstream.headers.get("Content-Length", "0")) > MAX_COVER_BYTES:
                raise web.HTTPNotFound()
            body = await upstream.content.read(MAX_COVER_BYTES + 1)
            if not body or len(body) > MAX_COVER_BYTES:
                raise web.HTTPNotFound()
            mime = image_type(body, upstream.headers.get("Content-Type", ""))
            if mime is None:
                raise web.HTTPNotFound()
            return web.Response(body=body, content_type=mime)
    except (ClientError, TimeoutError, ValueError):
        raise web.HTTPNotFound() from None


async def asset(request):
    files = {"browser.js": ("client.js", "text/javascript"), "browser.css": ("client.css", "text/css"),
             "discovery.js": ("discovery.js", "text/javascript")}
    if request.app.get("client_proxy") and request.match_info["asset"] == "browser.js":
        raise web.HTTPGone(text="Remote browser retired")
    name, mime = files[request.match_info["asset"]]
    return web.Response(body=(ROOT / name).read_bytes(), content_type=mime)


def upstream_headers(request):
    # Rust exposes only /health anonymously; the container's Docker HEALTHCHECK
    # arrives from loopback with no Authelia forwarded identity. Keep every other
    # upstream route authenticated using the verified Traefik socket peer.
    connection_fields = {token.strip().lower() for value in request.headers.getall("Connection", []) for token in value.split(",") if token.strip()}
    headers = {key: value for key, value in request.headers.items()
               if key.lower() in {"host", "origin", "cookie", "content-type", "range", "if-range", "x-muninn-client", "accept"}
               and key.lower() not in HOP and key.lower() not in connection_fields
               and (request.app["auth_mode"] != "authelia" or key.lower() != "cookie")}
    if request.app["auth_mode"] == "authelia" and request.path != "/health":
        # Never forward arbitrary identity headers; issue internal authentication
        # only for a trusted owner on a non-health endpoint.
        headers.update(internal_identity_headers(request))
    return headers


def browser_worker(text: str, core_revision: bytes, client_proxy: bool = False) -> str:
    # Bind the worker to both the gateway assets and the immutable Rust binary
    # that embeds app.js, HTML and the remaining base shell assets. A base-only
    # UI release must also install a new worker, even if sw.js is unchanged.
    # Never hash private runtime data.
    if "muninn-pwa-shell-v2" not in text or "const SHELL = [" not in text:
        raise web.HTTPInternalServerError(text="PWA shell version mismatch")
    revision = hashlib.sha256(text.encode("utf-8"))
    revision.update(b"\x00embedded-shell\x00" + core_revision)
    names = ("discovery.js", "client.css") if client_proxy else ("discovery.js", "client.js", "client.css")
    for name in names:
        revision.update(name.encode("ascii") + b"\x00")
        revision.update(hashlib.sha256((ROOT / name).read_bytes()).digest())
    cache = ("muninn-pwa-shell-client-proxy-v1-" if client_proxy else "muninn-pwa-shell-browser-v5-") + revision.hexdigest()
    shell = "const SHELL = ['/app/discovery.js','/app/browser.css'," if client_proxy else "const SHELL = ['/app/discovery.js','/app/browser.js','/app/browser.css',"
    return text.replace("muninn-pwa-shell-v2", cache).replace("const SHELL = [", shell)


def desktop_path(path):
    # The route namespace is deliberately narrow; path segments are validated
    # before constructing a URL for the remote web adapter.
    if re.search(r"%(?:2f|5c)", path, re.IGNORECASE):
        return None
    if not path.startswith("/desktop/"):
        return None
    parts = path[len("/desktop/"):].split("/")
    if not parts or any(not re.fullmatch(r"[A-Za-z0-9._~-]+", part) or part in {".", ".."} for part in parts):
        return None
    area, *tail = parts
    if area == "api":
        if tail in (["library"], ["entries"], ["search"]) or (len(tail) == 2 and tail[0] in {"video", "watch"} and re.fullmatch(r"[A-Za-z0-9_-]+", tail[1])) or (len(tail) >= 2 and tail[0] == "watch" and re.fullmatch(r"[A-Za-z0-9_-]+", tail[1])) or tail and tail[0] == "feeds":
            return "/api/" + "/".join(tail)
    if area == "media" and len(tail) == 1:
        return "/media/" + tail[0]
    if area == "discover" and len(tail) == 2 and tail[0] == "thumb":
        return "/discover/thumb/" + tail[1]
    return None


def desktop_method_allowed(method, path):
    parts = path.strip("/").split("/")
    if path == "/api/library" or path == "/api/entries" or path.startswith("/api/feeds") or path.startswith("/api/video/") or path.startswith("/discover/thumb/"):
        return method == "GET"
    if path.startswith("/api/search"):
        return method == "POST"
    if path.startswith("/api/watch/"):
        return method in {"GET", "POST"}
    if path.startswith("/media/"):
        return method in {"GET", "HEAD"}
    return False


def desktop_url(origin, path, query):
    parts = path.lstrip("/").split("/")
    if any(not part or not re.fullmatch(r"[A-Za-z0-9._~-]+", part) for part in parts):
        raise ValueError("Invalid desktop path")
    return URL(origin).with_path("/" + "/".join(parts)).with_query(query)


def desktop_enabled(mode, origin, token):
    return mode == "authelia" and bool(origin and token)


async def desktop_status(request):
    if not request.app.get("desktop_url"):
        return web.json_response({"source": "desktop", "status": "not-configured"})
    try:
        timeout = ClientTimeout(total=2, connect=1, sock_read=1)
        async with request.app["desktop_http"].get(
            desktop_url(request.app["desktop_url"], "/api/library", ""),
            headers={"Authorization": "Bearer " + request.app["desktop_token"]},
            allow_redirects=False, timeout=timeout,
        ) as response:
            if response.status == 200:
                await response.content.read(4096)
                state = "available"
            elif response.status in {401, 403}:
                state = "auth-failure"
            else:
                state = "unreachable"
    except (ClientError, TimeoutError):
        state = "unreachable"
    return web.json_response({"source": "desktop", "status": state})


async def proxy(request):
    desktop = desktop_path(request.raw_path.split("?", 1)[0]) if request.app.get("desktop_enabled") else None
    if request.path.startswith("/desktop/") and request.app.get("desktop_enabled") and desktop is None:
        raise web.HTTPNotFound()
    # The Rust adapter remains the operation authority on both cores.
    connection_fields = {token.strip().lower() for value in request.headers.getall("Connection", []) for token in value.split(",") if token.strip()}
    headers = upstream_headers(request) if desktop is None else {
        key: value for key, value in request.headers.items()
        if key.lower() in {"content-type", "range", "if-range", "accept", "x-muninn-client"} and key.lower() not in HOP and key.lower() not in connection_fields
    }
    body = await request.read()
    if desktop is None:
        url = "http://127.0.0.1:47872" + request.raw_path
        client = request.app["http"]
    else:
        if not desktop_method_allowed(request.method, desktop):
            raise web.HTTPNotFound()
        if not request.app.get("desktop_url"):
            raise web.HTTPServiceUnavailable(text="Desktop source unavailable")
        url = desktop_url(request.app["desktop_url"], desktop, request.query_string)
        headers["Authorization"] = "Bearer " + request.app["desktop_token"]
        client = request.app["desktop_http"]
    try:
        async with client.request(request.method, url, headers=headers, data=body or None, allow_redirects=False) as upstream:
            if desktop is not None and upstream.status in {301, 302, 303, 307, 308}:
                raise web.HTTPBadGateway(text="Desktop source unavailable")
            if desktop is not None and upstream.status >= 500:
                raise web.HTTPServiceUnavailable(text="Desktop source unavailable")
            return await proxy_response(request, upstream, desktop is not None)
    except (OSError, ClientError, asyncio.TimeoutError):
        if desktop is not None:
            raise web.HTTPServiceUnavailable(text="Desktop source unavailable") from None
        raise


async def proxy_response(request, upstream, desktop=False):
    connection_fields = {token.strip().lower() for value in upstream.headers.getall("Connection", []) for token in value.split(",") if token.strip()}
    copied = [(key, value) for key, value in upstream.headers.items()
              if key.lower() not in HOP
              and (not desktop or key.lower() not in connection_fields)
              and (not desktop or key.lower() not in {"set-cookie", "www-authenticate", "location"})]
    if not desktop and "Content-Length" in upstream.headers:
        copied.append(("Content-Length", upstream.headers["Content-Length"]))
    if request.path in {"/app/", "/app/index.html"} and upstream.status == 200:
        # The injected markup changes the payload length; never retain the
        # upstream Content-Length (or transfer encoding) on the new response.
        copied = [(key, value) for key, value in copied if key.lower() not in {"content-length", "content-encoding"}]
        text = await upstream.text()
        if request.app.get("client_proxy"):
            bootstrap = '<meta name="muninn-source-browser" content="enabled"><meta name="muninn-client-proxy" content="enabled"><link rel="stylesheet" href="/app/browser.css"><script src="/app/discovery.js" defer></script>'
        else:
            bootstrap = '<meta name="muninn-source-browser" content="enabled"><link rel="stylesheet" href="/app/browser.css"><script src="/app/discovery.js" defer></script><script src="/app/browser.js" defer></script>'
        text = text.replace("</head>", bootstrap + "</head>")
        return web.Response(body=text.encode(), status=upstream.status, headers=copied)
    if (request.method == "GET" and upstream.status == 200
            and re.fullmatch(r"/api/feeds/[1-9][0-9]*", request.path)):
        # Reuse only images that Core already parsed as feed items.
        # Never accept a caller-supplied URL or pass cover origins to Safari.
        body = await upstream.read()
        if len(body) <= 8 * 1024 * 1024:
            try:
                remember_covers(request.app["covers"], json.loads(body))
            except (TypeError, ValueError):
                pass
        return web.Response(body=body, status=upstream.status, headers=copied)
    if request.path == "/app/sw.js" and upstream.status == 200:
        text = await upstream.text()
        # The browser edition must have a distinct cache identity, and
        # only its static JS/CSS join the shell; screenshots stay private.
        return web.Response(body=browser_worker(text, request.app["core_revision"], request.app.get("client_proxy", False)).encode(), headers=copied)
    if desktop:
        copied = [(k, v) for k, v in copied if k.lower() != "cache-control"] + [("Cache-Control", "no-store")]
    response = web.StreamResponse(status=upstream.status, headers=copied)
    await response.prepare(request)
    if request.method != "HEAD":
        try:
            async for chunk in upstream.content.iter_chunked(256 * 1024):
                await response.write(chunk)
            await response.write_eof()
        except (ClientError, OSError, asyncio.TimeoutError, ConnectionError):
            if request.transport is not None:
                request.transport.abort()
            return response
    else:
        try:
            await response.write_eof()
        except (ClientError, OSError, asyncio.TimeoutError, ConnectionError):
            if request.transport is not None:
                request.transport.abort()
            return response
    return response

def child_environment(client_proxy: bool, inherited: dict[str, str], private: Path):
    env = {**inherited, "MUNINN_WEB_BIND": "127.0.0.1:47872"}
    if client_proxy:
        env["MUNINN_CLIENT_CAPTURE_PROXY"] = "1"
        for key in ("MUNINN_BROWSER_CAPTURE", "MUNINN_BROWSER_COOKIE_FILE", "MUNINN_BROWSER_TIKTOK_COOKIE_FILE"):
            env.pop(key, None)
    else:
        env.update({"MUNINN_BROWSER_CAPTURE": "1",
                    "MUNINN_BROWSER_COOKIE_FILE": str(private / "youtube-cookies.json"),
                    "MUNINN_BROWSER_TIKTOK_COOKIE_FILE": str(private / "tiktok-cookies.json")})
        env.pop("MUNINN_CLIENT_CAPTURE_PROXY", None)
    return env


async def lifecycle(app):
    data = Path(os.environ.get("MUNINN_DATA_DIR", "/var/lib/muninn"))
    private = data / "browser"
    if app["client_proxy"]:
        env = child_environment(True, os.environ, private)
    else:
        private.mkdir(parents=True, exist_ok=True, mode=0o700)
        env = child_environment(False, os.environ, private)
    if app["auth_mode"] == "authelia":
        # Do not mint or mount another user-facing access token. The gateway
        # pins the Traefik socket peer; a fresh secret binds it to loopback Rust.
        app["proxy_ips"] = resolve_trusted_traefik()
        app["gateway_secret"] = secrets.token_hex(32)
        env["MUNINN_WEB_GATEWAY_SECRET"] = app["gateway_secret"]
        env.pop("MUNINN_WEB_TOKEN_FILE", None)
    else:
        token_file = Path(os.environ["MUNINN_WEB_TOKEN_FILE"])
        if not token_file.is_file():
            raise RuntimeError("Missing Muninn access-token file")
        env.pop("MUNINN_WEB_GATEWAY_SECRET", None)
    core_executable = shutil.which("muninn-web")
    if core_executable is None:
        raise RuntimeError("Missing Muninn core executable")
    # The executable is immutable in the image. Hash once, before serving,
    # and launch the same executable; no per-request binary reads.
    with open(core_executable, "rb") as core_file:
        app["core_revision"] = hashlib.file_digest(core_file, "sha256").digest()
    child = await asyncio.create_subprocess_exec(core_executable, env=env)
    http = ClientSession(timeout=ClientTimeout(total=None, connect=10, sock_read=60), auto_decompress=False)
    app["http"] = http
    thumb_http = ClientSession(connector=TCPConnector(resolver=PublicResolver(), limit_per_host=6),
                               timeout=ClientTimeout(total=12), trust_env=False,
                               auto_decompress=False)
    app["thumb_http"] = thumb_http
    browser = None
    try:
        for _ in range(100):
            if child.returncode is not None:
                raise RuntimeError("Muninn core exited during startup")
            try:
                async with http.get("http://127.0.0.1:47872/health", headers={"Host": app["authority"]}) as response:
                    if response.status == 200:
                        break
            except OSError:
                pass
            await asyncio.sleep(.2)
        else:
            raise RuntimeError("Muninn core did not become healthy")
        if app["client_proxy"]:
            _, writer = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", 47874), 5)
            writer.close()
            await writer.wait_closed()
        else:
            core_token = (data / "token").read_text().strip()
            browser = Browser(private, http, "http://127.0.0.1:47873", core_token)
            app["browser"] = browser
        async def watch_core():
            await child.wait()
            # PID 1 exits nonzero and Compose restarts the complete unit.
            os._exit(1)
        watcher = asyncio.create_task(watch_core())
        try:
            yield
        finally:
            watcher.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await watcher
    finally:
        if browser:
            await browser.close()
        await thumb_http.close()
        await http.close()
        if child.returncode is None:
            child.terminate()
            try:
                await asyncio.wait_for(child.wait(), 10)
            except asyncio.TimeoutError:
                child.kill()
                await child.wait()


def create_app():
    origin, authority = config()
    app = web.Application(middlewares=[boundary], client_max_size=16 * 1024)
    app["origin"], app["authority"] = origin, authority
    mode = os.environ.get("MUNINN_WEB_AUTH", "token")
    if mode not in {"token", "authelia"}:
        raise RuntimeError("MUNINN_WEB_AUTH must be token or authelia")
    app["auth_mode"] = mode
    app["desktop_url"] = os.environ.get("MUNINN_DESKTOP_URL", "")
    app["desktop_token"] = os.environ.get("MUNINN_DESKTOP_TOKEN", "")
    if app["desktop_url"] and mode == "authelia":
        try:
            parsed = URL(app["desktop_url"])
            _ = parsed.explicit_port
            ip = origin_ip(parsed.host)
            if (parsed.scheme not in {"https", "http"} or not parsed.host or parsed.user is not None
                    or parsed.password is not None or parsed.path not in {"", "/"}
                    or parsed.raw_path not in {"", "/"} or parsed.query or parsed.fragment
                    or parsed.raw_query_string or parsed.raw_fragment
                    or (parsed.scheme != "https" and not (ip and (ip in ipaddress.ip_network("100.64.0.0/10")
                                                                   or ip in ipaddress.ip_network("127.0.0.0/8"))))):
                app["desktop_url"] = ""
        except (ValueError, TypeError):
            app["desktop_url"] = ""
    app["desktop_http"] = None
    app["desktop_enabled"] = desktop_enabled(mode, app["desktop_url"], app["desktop_token"])
    # The rejected remote browser is retained only for migration regression tests.
    app["client_proxy"] = os.environ.get("MUNINN_PREVIEW_LEGACY_BROWSER") != "1"
    app["covers"] = OrderedDict()
    app.cleanup_ctx.append(lifecycle)
    app.router.add_get("/capture/status", client_capture_status)
    if app["desktop_enabled"]:
        async def desktop_context(app):
            app["desktop_http"] = ClientSession(cookie_jar=DummyCookieJar(), timeout=ClientTimeout(total=30, connect=3, sock_read=60), trust_env=False, auto_decompress=False)
            try:
                yield
            finally:
                await app["desktop_http"].close()
        app.cleanup_ctx.append(desktop_context)
        app.router.add_get("/api/sources", desktop_status)
    app.router.add_get("/browser/state", browser_state)
    app.router.add_post("/browser/action", browser_action)
    app.router.add_get("/browser/frame", browser_frame)
    app.router.add_get(r"/discover/thumb/{video_id}", cover_art)
    app.router.add_get(r"/app/{asset:browser\.js|browser\.css|discovery\.js}", asset)
    app.router.add_route("*", "/{tail:.*}", proxy)
    return app


if __name__ == "__main__":
    web.run_app(create_app(), host="0.0.0.0", port=8080, access_log=None, print=None, shutdown_timeout=15)
