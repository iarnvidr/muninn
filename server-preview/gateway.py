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
import stat
from pathlib import Path
from urllib.parse import quote, unquote, unquote_to_bytes, urlsplit
from aiohttp import web, ClientSession, ClientTimeout, TCPConnector, ClientError, DummyCookieJar
from idna import uts46_remap  # Required by yarl; Python's built-in codec uses older IDNA rules.
from yarl import URL
from browser import Browser
from thumbnails import CDN_DOMAINS, PublicResolver, TIKTOK_ID, MAX_COVER_BYTES, image_type, remember_covers

HOP = {"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade", "content-length"}
ROOT = Path(__file__).resolve().parent


def config():
    origin = os.environ["MUNINN_WEB_ORIGIN"].rstrip("/")
    p = urlsplit(origin)
    if p.scheme not in {"https", "http"} or not p.netloc or p.path or p.query or p.fragment or p.username or p.password:
        raise RuntimeError("MUNINN_WEB_ORIGIN must be an exact origin")
    if p.scheme != "https" and p.hostname not in {"localhost", "127.0.0.1", "::1"}:
        raise RuntimeError("Remote access requires HTTPS")
    return origin, p.netloc.lower()


DESKTOP_ORIGIN = re.compile(
    r"(?P<scheme>https?)://(?P<host>\[[0-9a-f:.]+\]|[^\s\x00-\x1f\x7f:/?#@\[\]\x5c%]+)"
    r"(?::(?P<port>[0-9]{1,5}))?/?", re.IGNORECASE,
)
HTTP_NETWORKS = tuple(map(ipaddress.ip_network, ("100.64.0.0/10", "127.0.0.0/8", "::1/128")))


def parse_desktop_origin(value):
    # Check literal syntax before yarl can normalize a path or erase an empty
    # query, fragment, or port delimiter. Do not use this for the public origin.
    match = DESKTOP_ORIGIN.fullmatch(value)
    if match is None:
        raise ValueError("Not an exact origin")
    scheme = match["scheme"].lower()
    host = match["host"]
    port = int(match["port"]) if match["port"] is not None else None
    if port is not None and not 1 <= port <= 65535:
        raise ValueError("Invalid origin port")
    hostname = host[1:-1] if host.startswith("[") else host
    try:
        ip = ipaddress.ip_address(hostname)
    except ValueError:
        ip = None
    if host.startswith("[") and not isinstance(ip, ipaddress.IPv6Address):
        raise ValueError("Invalid IPv6 origin")
    # Plain HTTP is only for literal tailnet or loopback addresses.
    if scheme == "http" and not (ip and any(ip in network for network in HTTP_NETWORKS)):
        raise ValueError("Remote access requires HTTPS")
    # Validate IDNA's result too: a Unicode character must not normalize into
    # an authority/path delimiter. Keep brackets on literal IPv6 addresses.
    if isinstance(ip, ipaddress.IPv6Address):
        host = f"[{ip.compressed}]"
    else:
        host = hostname.encode("idna").decode("ascii").lower()
        dns_name = host.removesuffix(".")
        if len(dns_name) > 253 or not all(
            re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label) for label in dns_name.split(".")
        ):
            raise ValueError("Invalid origin host")
    authority = host + (f":{port}" if port is not None else "")
    return f"{scheme}://{authority}", authority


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


def is_desktop_path(path):
    return path == "/desktop" or path.startswith("/desktop/")


def desktop_security_headers(headers, *, thumbnail=False):
    headers["X-Content-Type-Options"] = "nosniff"
    headers["Cross-Origin-Resource-Policy"] = "same-origin"
    headers["Content-Security-Policy"] = "default-src 'none'; sandbox"
    headers["Cache-Control"] = "private, no-store" if thumbnail else "no-store"


@web.middleware
async def boundary(request, handler):
    desktop = request.app.get("desktop_enabled") and (
        is_desktop_path(request.path) or request.path == "/api/sources"
    )
    thumbnail = request.path.startswith("/desktop/thumb/")
    try:
        validate_request(request, request.app["origin"], request.app["authority"])
        if (request.app["auth_mode"] == "authelia" and request.path != "/health"
                and not trusted_owner(request)):
            raise web.HTTPForbidden(text="Untrusted proxy or owner identity")
        try:
            response = await handler(request)
        except web.HTTPException:
            raise
        except ValueError as error:
            if desktop:
                raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE) from None
            response = web.json_response({"error": str(error)}, status=400)
        except Exception:
            # Provider errors, action text and URLs may contain private account data.
            response = web.json_response({"error": "Server browser operation failed. Reload the tab or reset the browser session."}, status=502)
    except web.HTTPException as error:
        if desktop:
            desktop_security_headers(error.headers, thumbnail=thumbnail)
        raise
    if not response.prepared:
        response.headers.update({"Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer"})
        if desktop:
            desktop_security_headers(response.headers, thumbnail=thumbnail)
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
    headers = {key: value for key, value in request.headers.items()
               if key.lower() in {"host", "origin", "cookie", "content-type", "range", "if-range", "x-muninn-client", "accept"}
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
    cache_declaration = re.compile(r"(?m)^const CACHE = (['\"])muninn-pwa-shell-v[0-9]+\1;")
    if len(cache_declaration.findall(text)) != 1 or "const SHELL = [" not in text:
        raise web.HTTPInternalServerError(text="PWA shell version mismatch")
    revision = hashlib.sha256(text.encode("utf-8"))
    revision.update(b"\x00embedded-shell\x00" + core_revision)
    names = ("discovery.js", "client.css") if client_proxy else ("discovery.js", "client.js", "client.css")
    for name in names:
        revision.update(name.encode("ascii") + b"\x00")
        revision.update(hashlib.sha256((ROOT / name).read_bytes()).digest())
    cache = ("muninn-pwa-shell-client-proxy-v1-" if client_proxy else "muninn-pwa-shell-browser-v5-") + revision.hexdigest()
    shell = "const SHELL = ['/app/discovery.js','/app/browser.css'," if client_proxy else "const SHELL = ['/app/discovery.js','/app/browser.js','/app/browser.css',"
    return cache_declaration.sub(f"const CACHE = '{cache}';", text).replace("const SHELL = [", shell, 1)


# Desktop is for metadata and thumbnails only. Playback stays on local Core.
YOUTUBE_ID = r"[A-Za-z0-9_-]{11}"
# Direct thumbnail requests can still read already-cached TikTok artwork.
VIDEO_ID = rf"(?:{YOUTUBE_ID}|tt_[0-9]{{15,22}})"
DESKTOP_YOUTUBE_THUMB_ID = re.compile(rf"(?!tt_){YOUTUBE_ID}")
DESKTOP_ID_FORMATS = {
    "video_id": re.compile(rf"(?:{YOUTUBE_ID}|tt_[0-9]+)"),
    "channel_id": re.compile(r"(?:UC[A-Za-z0-9_-]{22}|@[A-Za-z0-9._-]{1,64})"),
    # Core entry IDs include a cache variant, unlike provider video IDs.
    "entry_id": re.compile(rf"{VIDEO_ID}\.(?:audio|360|480|720|1080)"),
}
DESKTOP_NUMERIC_ID = re.compile(r"[0-9]{1,20}")
DESKTOP_LINK_ID = re.compile(rf"link:{YOUTUBE_ID}")
DESKTOP_ROUTES = re.compile(
    rf"GET /(?:api/(?:library|entries|feeds(?:/(?:latest|[0-9]+))?)|thumb/{VIDEO_ID})"
    r"|POST /api/search"
)
# Match the desktop bridge's public filters. Never relay free-form values,
# even under an allowed name, or give unknown parameters upstream semantics.
DESKTOP_PAGE_QUERY = dict.fromkeys(("limit", "offset"), re.compile(r"[0-9]{1,7}"))
DESKTOP_FEED_QUERY = {
    **DESKTOP_PAGE_QUERY,
    "kind": re.compile(r"home|subscriptions|search|related|channel|other|"
                       r"tiktok-(?:for-you|following|profile|search|related)"),
}
DESKTOP_QUERY_FIELDS = {
    "/api/library": DESKTOP_PAGE_QUERY,
    "/api/entries": {**DESKTOP_PAGE_QUERY, "state": re.compile(r"(?:complete|partial|protected|speculative)?")},
    "/api/feeds": DESKTOP_FEED_QUERY,
    "/api/feeds/latest": DESKTOP_FEED_QUERY,
}
DESKTOP_CREDENTIAL_QUERY_NAME = re.compile(
    r"(?:^|[^a-z0-9])(?:(?:access|refresh|auth|id|session)?token|(?:api|access)?key|"
    r"auth|authorization|bearer|credentials?|secret|password|passwd|cookie|session(?:id)?|"
    r"signature|sig|jwt|oauth|policy|x-(?:amz|goog)-[a-z0-9_-]+)(?:$|[^a-z0-9])",
)
DESKTOP_JSON_MIME = re.compile(r"application/json(?:[ \t]*;[ \t]*charset=utf-8)?", re.IGNORECASE | re.ASCII)
DESKTOP_IMAGE_MIMES = {mime: mime for mime in ("image/jpeg", "image/png", "image/webp", "image/gif")}
DESKTOP_PRIVATE_URL_FIELDS = {"source_url", "thumbnail", "thumb", "thumb_url", "cover", "cover_url", "avatar"}
DESKTOP_EXTERNAL_URL = re.compile(r"(?:https?:|[/\x5c]{2})", re.IGNORECASE | re.ASCII)
DESKTOP_URL_LINE_WHITESPACE = str.maketrans("", "", "\t\r\n")
DESKTOP_URL_LEADING_SPACE = "".join(map(chr, range(33)))
DESKTOP_HTTP_SCHEME = r"https?:"
DESKTOP_TEXT_URL_CHARS = r'[^\s\x00-\x1f\x7f<>"]'
DESKTOP_HOST_CHAR = r"[a-zA-Z0-9_.%\x2d]|[^\x00-\x7f\s]"
DESKTOP_HOST_DOT = r"[.\u3002\uff0e\uff61]|%2e|%e3%80%82|%ef%bc%8e|%ef%bd%a1"
DESKTOP_TEXT_URL = re.compile(
    # Browsers accept special-scheme URLs without a literal :// delimiter.
    rf'{DESKTOP_HTTP_SCHEME}{DESKTOP_TEXT_URL_CHARS}+'
    rf'|(?:(?<![/\x5c])[/\x5c]{{2,}}(?:[^\s\x00-\x1f\x7f/\x5c?#<>"]*@)?'
    rf'(?P<network_host>\[[0-9a-f:.]+\]|(?:{DESKTOP_HOST_CHAR})+)'
    # Without a scheme or slashes, require a dotted hostname. Include URL
    # host escapes and Unicode dot variants so they reach canonicalization.
    rf'|(?<![/@\x5c]|{DESKTOP_HOST_CHAR})(?=(?:{DESKTOP_HOST_CHAR})*?(?:{DESKTOP_HOST_DOT})(?:{DESKTOP_HOST_CHAR}))'
    rf'(?P<bare_host>(?:{DESKTOP_HOST_CHAR})+))'
    # Match a path, query, fragment, or the end of the authority token.
    rf'(?::[0-9]*)?(?:[/?#\x5c]{DESKTOP_TEXT_URL_CHARS}*|(?![\w.@:%-]))',
    re.IGNORECASE | re.ASCII,
)
DESKTOP_TEXT_QUERY_URL = re.compile(
    rf'(?<!{DESKTOP_TEXT_URL_CHARS})[^\s\x00-\x1f\x7f<>"?#]*\?{DESKTOP_TEXT_URL_CHARS}*'
)
DESKTOP_EMBEDDED_HTTP = re.compile(DESKTOP_HTTP_SCHEME, re.IGNORECASE | re.ASCII)
DESKTOP_PROVIDER_DOMAINS = (
    "youtube.com", "youtu.be", "youtube-nocookie.com", "googlevideo.com", "ytimg.com", "ggpht.com", "tiktok.com",
) + CDN_DOMAINS
DESKTOP_SIGNED_QUERY = re.compile(
    rb"(?:^|[&;])(?:(?:x-)?(?:sig(?:nature)?|expires?)|(?:access[_-])?token|key|"
    rb"x-(?:amz|goog)-[a-z0-9_-]+|policy|hdnea|hdnts)(?:=|[&;]|$)", re.IGNORECASE,
)
DESKTOP_BODY_LIMIT = 1024 * 1024
DESKTOP_THUMBNAIL_LIMIT = 2 * 1024 * 1024
DESKTOP_JSON_DEADLINE = 30
DESKTOP_THUMBNAIL_DEADLINE = 60
DESKTOP_UNSAFE_RESPONSE = "Desktop source returned an unsafe response"
DESKTOP_UNAVAILABLE = "Desktop source unavailable"
DESKTOP_TOKEN_SHAPE = re.compile(rb"/(?:h|s)/[0-9a-f]+/|\bbearer\b", re.IGNORECASE)
DESKTOP_TOKEN_QUERY = re.compile(rb"[?&]token=", re.IGNORECASE)
JSON_ASCII_ESCAPE = re.compile(rb"\x5c(?:/|u00([0-7][0-9a-fA-F]))")


def desktop_path(method, raw_path):
    # Do not normalize/percent-decode route segments before the credential check.
    if raw_path.startswith("/desktop/"):
        path = raw_path[len("/desktop"):]
        if DESKTOP_ROUTES.fullmatch(f"{method} {path}"):
            return path
    return None


def desktop_query(request, path):
    allowed = DESKTOP_QUERY_FIELDS.get(path)
    if allowed is None:
        allowed = DESKTOP_PAGE_QUERY if path.startswith("/api/feeds/") else {}
    query = {}
    for name, value in request.query.items():
        # aiohttp already decoded the name. Reject nested escapes and URL
        # line whitespace variants as well, but allowlist only exact names.
        candidate = unquote(name).translate(DESKTOP_URL_LINE_WHITESPACE).lower()
        if DESKTOP_CREDENTIAL_QUERY_NAME.search(candidate):
            raise web.HTTPBadRequest(text="Credential query parameters are not allowed")
        pattern = allowed.get(name)
        if pattern is not None:
            if name in query or not pattern.fullmatch(value):
                raise web.HTTPBadRequest(text="Invalid desktop query parameter")
            query[name] = value
    return query


def connection_fields(headers):
    return {field.strip().lower() for value in headers.getall("Connection", [])
            for field in value.split(",") if field.strip()}


def unsafe_desktop_body(body, bearer, *, check_token_query=True):
    # Also inspect ASCII URL characters escaped in JSON or percent-encoded.
    candidate = body.replace(b"\x00", b"")  # UTF-16/32 ASCII characters
    unescaped = JSON_ASCII_ESCAPE.sub(
        lambda match: bytes([int(match[1], 16)]) if match[1] else b"/", candidate
    )
    exact, encoded = bearer.encode("ascii"), quote(bearer, safe="").encode("ascii")
    return any(exact in value or encoded in value or DESKTOP_TOKEN_SHAPE.search(value)
               or (check_token_query and DESKTOP_TOKEN_QUERY.search(value))
               for value in (candidate, unescaped, unquote_to_bytes(unescaped)))


async def bounded_desktop_body(upstream, limit):
    body = bytearray()
    # read(n) is allowed to return short before EOF. Inspect the complete body
    # before preparing a downstream reply.
    async for chunk in upstream.content.iter_chunked(64 * 1024):
        if len(body) + len(chunk) > limit:
            raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
        body.extend(chunk)
    return bytes(body)


async def checked_desktop_body(upstream, bearer):
    body = await bounded_desktop_body(upstream, DESKTOP_BODY_LIMIT)
    # Still reject credentials and native paths before projection. A bare
    # token= parameter can belong to a provider URL; disambiguate on decoded
    # JSON text below, then recheck the complete projected response.
    if unsafe_desktop_body(body, bearer, check_token_query=False):
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
    return body


async def checked_desktop_thumbnail(upstream, mime, bearer):
    body = await bounded_desktop_body(upstream, DESKTOP_THUMBNAIL_LIMIT)
    if mime == "image/gif":
        valid = body.startswith((b"GIF87a", b"GIF89a"))
    else:
        valid = image_type(body, mime) == mime
    if not valid or bearer.encode("ascii") in body:
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
    # Do not relay upstream metadata headers. The signature check does not
    # decode the image or strip metadata embedded in its bytes.
    return body


def desktop_provider_host(host):
    # Special-scheme hosts are percent-decoded and mapped with UTS #46 before
    # comparison. We only need the ASCII suffix, not DNS validation or lookup.
    try:
        host = unquote_to_bytes(host).decode("utf-8")
        if not host.isascii():
            host = uts46_remap(host, std3_rules=False)
    except UnicodeError:
        return False
    host = host.lower().removesuffix(".")
    return any(host == domain or host.endswith("." + domain) for domain in DESKTOP_PROVIDER_DOMAINS)


def desktop_signed_url(url):
    query = url.partition("#")[0].partition("?")[2]
    return DESKTOP_SIGNED_QUERY.search(unquote_to_bytes(query)) is not None


def desktop_authority_url_spans(value):
    for match in DESKTOP_TEXT_URL.finditer(value):
        url = match[0]
        host = match["network_host"] or match["bare_host"]
        # An absolute link can also be embedded in the path or query of a
        # scheme-less link. Remove the whole reference in that case.
        if host is None or DESKTOP_EMBEDDED_HTTP.search(url):
            yield match.span()
            continue
        if desktop_provider_host(host) or desktop_signed_url(url):
            yield match.span()


def desktop_text_url_spans(value):
    yield from desktop_authority_url_spans(value)
    for match in DESKTOP_TEXT_QUERY_URL.finditer(value):
        if desktop_signed_url(match[0]):
            yield match.span()


def merged_desktop_spans(spans):
    start = end = 0
    for next_start, next_end in sorted(spans):
        if next_start >= end:
            if end > start:
                yield start, end
            start, end = next_start, next_end
        else:
            end = max(end, next_end)
    if end > start:
        yield start, end


def desktop_text_redactions(value):
    # Retain matches at original text boundaries as well: removing a newline
    # can join a bare hostname to the preceding word.
    yield from desktop_text_url_spans(value)
    normalized = value.translate(DESKTOP_URL_LINE_WHITESPACE)
    if normalized == value:
        return
    gaps = re.finditer(r"[\t\r\n]+", value)
    gap = next(gaps, None)
    offset = 0

    def original_index(index):
        nonlocal gap, offset
        while gap is not None and gap.start() <= index + offset:
            offset += gap.end() - gap.start()
            gap = next(gaps, None)
        return index + offset

    # Translate only the matched spans back, not the surrounding display text.
    for start, end in merged_desktop_spans(desktop_text_url_spans(normalized)):
        yield original_index(start), original_index(end - 1) + 1


def redact_desktop_spans(value, spans):
    parts = []
    last_end = 0
    for start, end in merged_desktop_spans(spans):
        parts.extend((value[last_end:start], "[link removed]"))
        last_end = end
    if not parts:
        return value
    parts.append(value[last_end:])
    return "".join(parts)


def decoded_desktop_url_bytes(value):
    return unquote_to_bytes(value.translate(DESKTOP_URL_LINE_WHITESPACE)).translate(None, b"\t\r\n")


def validate_desktop_json_text(value, *, url_field=False):
    if isinstance(value, str):
        candidate = decoded_desktop_url_bytes(value)
        if DESKTOP_TOKEN_SHAPE.search(candidate):
            raise ValueError("Native desktop credential marker")
        if DESKTOP_TOKEN_QUERY.search(candidate):
            if url_field:
                raise ValueError("Tokenized desktop URL")
            # Keep scrubbing already-recognized signed authority links in
            # display text, but don't let new redactions hide native relative
            # token queries or ones formed by browser whitespace removal.
            spans = ((start, end) for start, end in desktop_authority_url_spans(value)
                     if DESKTOP_TOKEN_QUERY.search(unquote_to_bytes(value[start:end])))
            remaining = redact_desktop_spans(value, spans)
            if DESKTOP_TOKEN_QUERY.search(decoded_desktop_url_bytes(remaining)):
                raise ValueError("Tokenized desktop URL")
    elif isinstance(value, dict):
        for key, item in value.items():
            validate_desktop_json_text(key)
            validate_desktop_json_text(item, url_field=key == "url")
    elif isinstance(value, list):
        for item in value:
            validate_desktop_json_text(item)


def valid_desktop_id(key, item, *, search, record, feed_snapshot):
    if key == "id":
        if search:
            kind = record.get("kind", "video")
            if kind == "video":
                key = "video_id"
            elif kind == "channel":
                key = "channel_id"
            else:
                return False
        elif not feed_snapshot:
            # Library rows and nested cached entries also use the bare key.
            if record.get("state") == "link":
                return (isinstance(item, str) and DESKTOP_LINK_ID.fullmatch(item) is not None
                        and item.removeprefix("link:") == record.get("video_id"))
            if isinstance(item, str) and any(
                DESKTOP_ID_FORMATS[field].fullmatch(item) for field in ("video_id", "entry_id")
            ):
                return True
    pattern = DESKTOP_ID_FORMATS.get(key)
    if pattern is not None:
        return isinstance(item, str) and pattern.fullmatch(item) is not None
    # Snapshot/feed IDs and other numeric IDs can be JSON integers or digit strings.
    if type(item) is int:
        return 0 <= item < 10**20
    return isinstance(item, str) and DESKTOP_NUMERIC_ID.fullmatch(item) is not None


def project_desktop_json(value, *, search, feed_snapshot=False):
    if isinstance(value, str):
        return redact_desktop_spans(value, desktop_text_redactions(value))
    if isinstance(value, list):
        return [project_desktop_json(item, search=search, feed_snapshot=feed_snapshot) for item in value]
    if not isinstance(value, dict):
        return value
    projected = {}
    for key, item in value.items():
        # Drop rather than rename keys so redaction cannot collide with another member.
        if key in DESKTOP_PRIVATE_URL_FIELDS or next(desktop_text_redactions(key), None) is not None:
            continue
        if key == "id" or key.endswith("_id"):
            if valid_desktop_id(key, item, search=search, record=value, feed_snapshot=feed_snapshot):
                projected[key] = item
            continue
        if key == "url" and isinstance(item, str):
            # Browsers ignore URL line whitespace and leading C0 controls.
            candidate = item.translate(DESKTOP_URL_LINE_WHITESPACE).lstrip(DESKTOP_URL_LEADING_SPACE)
            if DESKTOP_EXTERNAL_URL.match(candidate):
                continue
        projected[key] = project_desktop_json(item, search=search)
    video_id = projected.get("video_id")
    # The search API returns `id` rather than `video_id` for video hits.
    if video_id is None and search and value.get("kind", "video") == "video":
        video_id = projected.get("id")
    # The adapter does not queue a thumbnail cache fill for TikTok IDs.
    if isinstance(video_id, str) and DESKTOP_YOUTUBE_THUMB_ID.fullmatch(video_id):
        projected["thumbnail"] = f"/desktop/thumb/{video_id}"
    return projected


def reject_json_constant(_):
    raise ValueError("Invalid JSON constant")


def desktop_json_response_body(body, bearer, *, search, feed_snapshot=False):
    try:
        value = json.loads(body.decode("utf-8"), parse_constant=reject_json_constant)
        validate_desktop_json_text(value)
        projected = project_desktop_json(value, search=search, feed_snapshot=feed_snapshot)
        body = json.dumps(projected, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode("utf-8")
    except (ValueError, RecursionError):
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE) from None
    # The projection can add a thumbnail URL to every item, so also bound
    # the outgoing JSON and recheck decoded/re-encoded text for credentials.
    if len(body) > DESKTOP_BODY_LIMIT or unsafe_desktop_body(body, bearer):
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
    return body


def desktop_client_session():
    # Host is generated from the upstream URL, never the incoming browser Host.
    return ClientSession(cookie_jar=DummyCookieJar(), trust_env=False, auto_decompress=False,
                         skip_auto_headers={"User-Agent", "Content-Type"},
                         timeout=ClientTimeout(total=None, connect=3, sock_read=60))


def desktop_auth_headers(bearer, accept):
    return {"Authorization": "Bearer " + bearer, "Accept": accept, "Accept-Encoding": "identity"}


async def desktop_status(request):
    # This endpoint reports connectivity only, not desktop playback capabilities.
    if not request.app.get("desktop_url"):
        return web.json_response({"source": "desktop", "status": "not-configured"})
    try:
        timeout = ClientTimeout(total=2, connect=1, sock_read=1)
        async with request.app["desktop_http"].get(
            URL(request.app["desktop_url"]).with_path("/api/library"),
            headers=desktop_auth_headers(request.app["desktop_token"], "application/json"),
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
    if request.app.get("desktop_enabled") and is_desktop_path(request.path):
        path = desktop_path(request.method, request.raw_path.split("?", 1)[0])
        if path is None:
            raise web.HTTPNotFound()
        return await proxy_desktop(request, path)
    # The local Rust adapter still owns its operation allowlist, session
    # lifecycle, CSRF checks and media transfer semantics.
    headers = upstream_headers(request)
    body = await request.read()
    url = "http://127.0.0.1:47872" + request.raw_path
    async with request.app["http"].request(request.method, url, headers=headers,
                                           data=body or None, allow_redirects=False) as upstream:
        return await proxy_response(request, upstream)


async def proxy_desktop(request, path):
    url = URL(request.app["desktop_url"]).with_path(path).with_query(desktop_query(request, path))
    bearer = request.app["desktop_token"]
    thumbnail = path.startswith("/thumb/")
    search = path == "/api/search"
    feed_snapshot = path == "/api/feeds" or path.startswith("/api/feeds/")
    nominated = connection_fields(request.headers)
    # Start with gateway-owned auth and negotiation headers, never browser identity
    # or CSRF headers. Fetch full, unconditional representations for inspection.
    accept = "image/*" if thumbnail else "application/json"
    if "accept" not in nominated:
        accept = request.headers.get("Accept", accept)
    headers = desktop_auth_headers(bearer, accept)
    if search:
        headers["Content-Type"] = "application/json"
        if "content-type" not in nominated:
            headers["Content-Type"] = request.headers.get("Content-Type", "application/json")
    deadline = DESKTOP_THUMBNAIL_DEADLINE if thumbnail else DESKTOP_JSON_DEADLINE
    response = None
    headers_sent = False
    try:
        # A client-session timeout alone cannot bound backpressure on writes.
        async with asyncio.timeout(deadline):
            body = await request.read() if search else None
            async with request.app["desktop_http"].request(request.method, url, headers=headers,
                                                            data=body or None, allow_redirects=False) as upstream:
                if thumbnail and not 200 <= upstream.status < 300:
                    raise web.HTTPBadGateway(text=DESKTOP_UNAVAILABLE)
                if upstream.status in {206, 416}:
                    raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
                if 300 <= upstream.status < 400:
                    raise web.HTTPBadGateway(text=DESKTOP_UNAVAILABLE)
                response_headers = desktop_response_headers(upstream, thumbnail=thumbnail)
                if (not thumbnail and 200 <= upstream.status < 300
                        and (path == "/api/feeds" or path == "/api/feeds/latest"
                             or path in {"/api/library", "/api/entries"}
                             or re.fullmatch(r"/api/feeds/[0-9]+", path))):
                    offsets = upstream.headers.getall("X-Next-Offset", [])
                    if len(offsets) == 1 and "x-next-offset" not in connection_fields(upstream.headers):
                        raw_offset = offsets[0].strip(' ' + chr(9))
                        if re.fullmatch(r"[0-9]+", raw_offset) and len(raw_offset) <= 7:
                            significant = raw_offset.lstrip("0")
                            if significant:
                                offset = int(significant)
                                if 1 <= offset <= 1_000_000:
                                    response_headers["X-Next-Offset"] = str(offset)
                if upstream.status >= 500:
                    raise web.HTTPServiceUnavailable(text=DESKTOP_UNAVAILABLE)
                if thumbnail:
                    body = await checked_desktop_thumbnail(upstream, response_headers["Content-Type"], bearer)
                else:
                    body = await checked_desktop_body(upstream, bearer)
                    body = desktop_json_response_body(body, bearer, search=search, feed_snapshot=feed_snapshot)
                response_headers["Content-Length"] = str(len(body))
                response = web.StreamResponse(status=upstream.status, headers=response_headers)
                await response.prepare(request)
                headers_sent = True
                if body:
                    await response.write(body)
                await response.write_eof()
    except (OSError, ClientError, TimeoutError) as error:
        if headers_sent:
            if request.transport is not None:
                request.transport.abort()
        elif isinstance(error, TimeoutError):
            raise web.HTTPGatewayTimeout(text="Desktop source timed out") from None
        else:
            raise web.HTTPServiceUnavailable(text=DESKTOP_UNAVAILABLE) from None
    return response


def desktop_response_headers(upstream, *, thumbnail):
    # Desktop doesn't forward Content-Encoding, so encoded bytes are neither
    # safe to scan nor safe to send. Ask for identity and fail closed otherwise.
    if any(value.strip().lower() != "identity" for value in upstream.headers.getall("Content-Encoding", [])):
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
    nominated = connection_fields(upstream.headers)
    types = upstream.headers.getall("Content-Type", [])
    if len(types) != 1 or "content-type" in nominated:
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
    mime = types[0].strip()
    if thumbnail:
        canonical = DESKTOP_IMAGE_MIMES.get(mime.lower())
    else:
        canonical = "application/json; charset=utf-8" if DESKTOP_JSON_MIME.fullmatch(mime) else None
    if canonical is None:
        raise web.HTTPBadGateway(text=DESKTOP_UNSAFE_RESPONSE)
    headers = {"Content-Type": canonical, "Referrer-Policy": "no-referrer"}
    desktop_security_headers(headers, thumbnail=thumbnail)
    return headers


async def proxy_response(request, upstream):
    copied = [(key, value) for key, value in upstream.headers.items() if key.lower() not in HOP]
    if request.path in {"/app/", "/app/index.html"} and upstream.status == 200:
        text = await upstream.text()
        if request.app.get("client_proxy"):
            bootstrap = '<meta name="muninn-source-browser" content="enabled"><meta name="muninn-client-proxy" content="enabled"><link rel="stylesheet" href="/app/browser.css"><script src="/app/discovery.js" defer></script>'
        else:
            bootstrap = '<meta name="muninn-source-browser" content="enabled"><link rel="stylesheet" href="/app/browser.css"><script src="/app/discovery.js" defer></script><script src="/app/browser.js" defer></script>'
        body = text.replace("</head>", bootstrap + "</head>").encode()
    elif (request.method == "GET" and upstream.status == 200
            and re.fullmatch(r"/api/feeds/[1-9][0-9]*", request.path)):
        # Reuse only images that Core already parsed as feed items.
        # The response itself is untouched, including any content encoding.
        body = await upstream.read()
        if len(body) <= 8 * 1024 * 1024:
            try:
                remember_covers(request.app["covers"], json.loads(body))
            except (TypeError, ValueError):
                pass
        return web.Response(body=body, status=upstream.status, headers=copied)
    elif request.path == "/app/sw.js" and upstream.status == 200:
        text = await upstream.text()
        # The browser edition must have a distinct cache identity, and
        # only its static JS/CSS join the shell; screenshots stay private.
        body = browser_worker(text, request.app["core_revision"], request.app.get("client_proxy", False)).encode()
    else:
        response = web.StreamResponse(status=upstream.status, headers=copied)
        if "Content-Length" in upstream.headers:
            response.headers["Content-Length"] = upstream.headers["Content-Length"]
        await response.prepare(request)
        if request.method != "HEAD":
            async for chunk in upstream.content.iter_chunked(256 * 1024):
                await response.write(chunk)
        await response.write_eof()
        return response
    # HOP already excludes Content-Length as on main. The local session does
    # not auto-decompress; retain Content-Encoding as on main unless the
    # rewriting client actually decoded the upstream representation.
    if getattr(request.app.get("http"), "auto_decompress", False):
        copied = [(key, value) for key, value in copied if key.lower() != "content-encoding"]
    return web.Response(body=body, status=upstream.status, headers=copied)


def read_desktop_token(path):
    try:
        # Inspect the opened file, not just its pathname. Non-blocking open
        # avoids hanging startup if a configured path is actually a FIFO.
        with open(path, encoding="utf-8", opener=lambda name, flags: os.open(name, flags | os.O_NONBLOCK)) as secret_file:
            mode = os.fstat(secret_file.fileno()).st_mode
            if not stat.S_ISREG(mode) or mode & 0o077:
                raise ValueError("Not a private file")
            contents = secret_file.read(1025)
            token = contents.strip()
            if len(contents) > 1024 or not re.fullmatch(r"[A-Za-z0-9._~+/-]+=*", token):
                raise ValueError("Not a bearer token")
            return token
    except (OSError, ValueError):
        raise RuntimeError("MUNINN_DESKTOP_TOKEN_FILE must contain a bearer in a private file") from None


def child_environment(client_proxy: bool, inherited: dict[str, str], private: Path):
    env = {key: value for key, value in inherited.items()
           if not key.startswith("MUNINN_DESKTOP_") and key not in {"MUNINN_TOKEN", "MUNINN_WEB_TOKEN"}}
    env["MUNINN_WEB_BIND"] = "127.0.0.1:47872"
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
    app["desktop_url"] = ""
    app["desktop_token"] = ""
    desktop_origin = os.environ.get("MUNINN_DESKTOP_URL")
    if mode == "authelia" and desktop_origin:
        with contextlib.suppress(ValueError):
            app["desktop_url"], _ = parse_desktop_origin(desktop_origin)
        token_file = os.environ.get("MUNINN_DESKTOP_TOKEN_FILE")
        if app["desktop_url"] and token_file:
            app["desktop_token"] = read_desktop_token(token_file)
    app["desktop_http"] = None
    app["desktop_enabled"] = bool(app["desktop_url"] and app["desktop_token"])
    # The rejected remote browser is retained only for migration regression tests.
    app["client_proxy"] = os.environ.get("MUNINN_PREVIEW_LEGACY_BROWSER") != "1"
    app["covers"] = OrderedDict()
    app.cleanup_ctx.append(lifecycle)
    app.router.add_get("/capture/status", client_capture_status)
    if app["desktop_enabled"]:
        async def desktop_context(app):
            app["desktop_http"] = desktop_client_session()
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
