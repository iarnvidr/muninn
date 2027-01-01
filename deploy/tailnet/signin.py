"""One owner, one temporary Chrome window. The profile never leaves the server."""
import asyncio
from contextlib import asynccontextmanager, suppress
import os
from pathlib import Path
import re
import tempfile

from aiohttp import web, WSMsgType

PROFILE = Path.home() / "tailnet-browser"
LOGIN = ("https://accounts.google.com/ServiceLogin?service=youtube"
         "&continue=https%3A%2F%2Fwww.youtube.com%2F")
MODULES = Path("/usr/share/novnc")
SIGNIN_HEADERS = {
    "Cache-Control": "private, no-store", "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer", "X-Frame-Options": "DENY",
    "Cross-Origin-Resource-Policy": "same-origin",
    "Content-Security-Policy": "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
                               "connect-src 'self'; img-src 'self' data: blob:; frame-ancestors 'none'; "
                               "form-action 'none'; base-uri 'none'",
}


def chrome_path():
    return str(next(Path("/opt/chromium").glob("chromium-*/chrome-linux64/chrome")))


def asset(path):
    if path == "/youtube/signin":
        file, mime = Path("/static/signin.html"), "text/html"
    elif path in ("/youtube/signin.js", "/youtube/signin.css"):
        file = Path("/static") / path.split("/")[-1]
        mime = "text/css" if file.suffix == ".css" else "application/javascript"
    elif re.fullmatch(r"/youtube/novnc/(?:core|vendor/pako)/[a-zA-Z0-9_./-]+\.js", path):
        file = (MODULES / path.removeprefix("/youtube/novnc/")).resolve()
        if not file.is_relative_to(MODULES) or not file.is_file():
            raise web.HTTPNotFound()
        mime = "application/javascript"
    else:
        raise web.HTTPNotFound()
    return web.Response(body=file.read_bytes(), content_type=mime, headers=SIGNIN_HEADERS)


@asynccontextmanager
async def program(*args):
    # No stdout, stderr, tracing, clipboard integration, or display recording.
    env = {k: os.environ[k] for k in ("PATH", "HOME", "LANG") if k in os.environ}
    env["DISPLAY"] = ":87"
    process = await asyncio.create_subprocess_exec(*args, env=env,
        stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL)
    try:
        yield process
    finally:
        if process.returncode is None:
            with suppress(ProcessLookupError):
                process.terminate()
            try:
                await asyncio.wait_for(process.wait(), 8)
            except asyncio.TimeoutError:
                process.kill()
                await process.wait()


async def wait_socket(path, process):
    for _ in range(120):
        if process.returncode is not None:
            raise RuntimeError("Display process exited")
        if path.is_socket():
            return
        await asyncio.sleep(.05)
    raise RuntimeError("Display unavailable")


@asynccontextmanager
async def display(manage, profile=PROFILE, start=None):
    # This X display belongs solely to the login process in the isolated
    # container. No X11 or VNC port on the container, host or tailnet.
    with tempfile.TemporaryDirectory(prefix="signin-") as directory:
        sock = Path(directory) / "screen"
        async with program("Xvfb", ":87", "-screen", "0", "800x800x24",
                           "-nolisten", "tcp", "-noreset") as x:
            await wait_socket(Path("/tmp/.X11-unix/X87"), x)
            async with program("x11vnc", "-norc", "-display", ":87", "-unixsock", str(sock),
                               "-rfbport", "0", "-no6", "-noipv6", "-noremote", "-nosel",
                               "-noclipboard", "-nosetclipboard", "-nopw", "-once", "-noxdamage") as vnc:
                await wait_socket(sock, vnc)
                # Regular headed Chrome, no automation or debugging port. While
                # signing in, Google traffic does not pass through capture.
                async with program(chrome_path(), "--user-data-dir=" + str(profile),
                                   "--no-first-run", "--no-default-browser-check",
                                   "--disable-dev-shm-usage", "--disable-extensions",
                                   "--disable-sync", "--disable-background-networking",
                                   "--window-position=0,0", "--window-size=800,800",
                                   "--disable-session-crashed-bubble", "--password-store=basic",
                                   start or ("https://www.youtube.com/" if manage else LOGIN)) as chrome:
                    reader, writer = await asyncio.open_unix_connection(str(sock))
                    try:
                        yield reader, writer, chrome
                    finally:
                        writer.close()
                        with suppress(OSError):
                            await writer.wait_closed()


async def relay(ws, reader, writer, chrome):
    async def upstream():
        async for message in ws:
            if message.type != WSMsgType.BINARY:
                break
            writer.write(message.data)
            await writer.drain()

    async def downstream():
        while chunk := await reader.read(65536):
            await ws.send_bytes(chunk)

    tasks = [asyncio.create_task(f()) for f in (upstream, downstream, chrome.wait)]
    try:
        await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED, timeout=600)
    finally:
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


def check_origin(request):
    if (request.headers.getall("Origin", []) != ["https://" + request.app["host"]]
            or request.headers.get("Sec-Fetch-Site", "same-origin") != "same-origin"):
        raise web.HTTPForbidden()


async def signin(request):
    if request.method != "GET":
        raise web.HTTPMethodNotAllowed(request.method, ["GET"])
    platform = request.path.split("/")[1]
    path = request.path.replace("/" + platform + "/", "/youtube/", 1)
    if path != "/youtube/window":
        if path == "/youtube/signin" and request.headers.get("Sec-Fetch-Site") == "cross-site":
            # Opening the direct link from a different site must not
            # automatically take over the active server profile.
            raise web.HTTPFound("/ui/")
        return asset(path)
    check_origin(request)
    tabs = request.app["tabs"]
    ws = web.WebSocketResponse(heartbeat=25, compress=False, max_msg_size=1024 * 1024)
    if not ws.can_prepare(request).ok:
        raise web.HTTPBadRequest()
    social = request.app["social"]
    if tabs.signing_in or social.login or (platform != "youtube" and social.locks[platform].locked()):
        raise web.HTTPConflict()
    if platform != "youtube":
        social.login = platform
        try:
            await ws.prepare(request)
            async with social.locks[platform]:
                await social.end_feed(platform)
                async with display(False, social.profile(platform), social.login_url(platform)) as connection:
                    await relay(ws, *connection)
                social.schedule(platform, check=True)
        except Exception:
            await ws.close(code=1011, message=b"Login window unavailable")
        finally:
            social.login = None
            await ws.close()
        return ws
    tabs.signing_in = True
    try:
        await ws.prepare(request)
        async with tabs.login_profile():
            async with display(tabs.session == "present") as connection:
                await relay(ws, *connection)
    except Exception:
        await ws.close(code=1011, message=b"Login window unavailable")
    finally:
        tabs.signing_in = False
        await ws.close()
    return ws
