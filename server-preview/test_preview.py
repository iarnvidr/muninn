"""Offline policy/security tests. Live provider acceptance is a separate check."""
import asyncio
import contextlib
import gzip
import json
import os
import ipaddress
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock
from aiohttp import web
from aiohttp.test_utils import TestClient, TestServer, make_mocked_request
from yarl import URL
from multidict import CIMultiDict
from browser import Browser
from thumbnails import safe_cover_url, remember_covers, image_type, PublicResolver
from collections import OrderedDict
import socket
from unittest.mock import patch
from gateway import (
    DESKTOP_BODY_LIMIT, DESKTOP_UNSAFE_RESPONSE, authenticated, boundary, browser_worker,
    child_environment, config, create_app, desktop_path, internal_identity_headers, proxy,
    proxy_response, trusted_owner, upstream_headers, validate_request,
)
from policy import *


class CapturedCoverTests(unittest.TestCase):
    def test_only_verified_tiktok_cover_urls_enter_private_index(self):
        valid="https://p16-sign.tiktokcdn.com/tos/example.jpeg?x-private=1"
        self.assertEqual(safe_cover_url(valid),valid)
        for value in ("http://p16-sign.tiktokcdn.com/a",
                      "https://p16-sign.tiktokcdn.com.evil.test/a",
                      "https://127.0.0.1/a", "https://user:pass@p16-sign.tiktokcdn.com/a",
                      "https://p16-sign.tiktokcdn.com:8443/a",
                      "https://p16-sign.tiktokcdn.com/a#fragment",
                      "file:///etc/passwd", "https://evil.example/a"):
            self.assertIsNone(safe_cover_url(value))
        index=OrderedDict()
        remember_covers(index,{"items":[
            {"video_id":"tt_7668090902816017671","thumbnail":valid},
            {"video_id":"aaaaaaaaaaa","thumbnail":valid},
            {"video_id":"tt_7668090902816017672","thumbnail":"https://evil.example/a"}]})
        self.assertEqual(list(index),["tt_7668090902816017671"])
        self.assertEqual(index["tt_7668090902816017671"],valid)
        self.assertEqual(image_type(b"\xff\xd8\xff\xe0", "image/jpeg"),"image/jpeg")
        self.assertEqual(image_type(b"\x89PNG\r\n\x1a\n!", "image/png"),"image/png")
        self.assertIsNone(image_type(b"<html>secret</html>","image/jpeg"))
        self.assertIsNone(image_type(b"<svg></svg>","image/svg+xml"))

    def test_private_dns_is_denied_before_any_cover_request(self):
        async def check():
            resolver=PublicResolver()
            loop=asyncio.get_running_loop()
            with patch.object(loop,"getaddrinfo",new=AsyncMock(return_value=[
                (socket.AF_INET,socket.SOCK_STREAM,6,"",("127.0.0.1",443))])):
                with self.assertRaises(OSError):
                    await resolver.resolve("p16.tiktokcdn.com",443)
            with self.assertRaises(OSError):
                await resolver.resolve("localhost",443)
        asyncio.run(check())


class PolicyTests(unittest.TestCase):
    def test_preview_mounts_browser_as_main_pwa_view(self):
        # The final OCI image contains /opt/muninn-preview only. The PWA
        # HTML is embedded into the Rust binary, and JS source tests cover it.
        # This image test must validate the actual packaged browser assets.
        preview = Path(__file__).resolve().parent
        browser = (preview / "client.js").read_text()
        discovery = (preview / "discovery.js").read_text()
        gateway = (preview / "gateway.py").read_text()
        self.assertIn("querySelector('#browser-host')", browser)
        self.assertIn("setVisible(false)", browser)
        self.assertIn("muninn:advanced-browser", browser)
        self.assertNotIn("querySelector('nav.tabs')", browser)
        self.assertIn('name="muninn-source-browser" content="enabled"', gateway)
        self.assertIn('muninn-pwa-shell-browser-v5', gateway)
        self.assertIn('"/app/discovery.js"', gateway)
        self.assertIn('discovery.js', gateway)
        self.assertIn('api/feeds?kind=', discovery)
        self.assertIn('muninn-discover-grid', discovery)
        self.assertIn("data-browse-source", discovery)
        self.assertNotIn('remote-frame', discovery)
        self.assertIn('https://www.tiktok.com/search?q=', browser)
        self.assertIn('https://www.youtube.com/results?search_query=', browser)

    def test_browser_worker_revision_changes_with_every_browser_asset(self):
        worker = "const CACHE = 'muninn-pwa-shell-v2';\nconst SHELL = ['/app/'];"
        core_revision = bytes(32)
        with tempfile.TemporaryDirectory() as directory, patch("gateway.ROOT", Path(directory)):
            root = Path(directory)
            names = ("discovery.js", "client.js", "client.css")
            for name in names:
                (root / name).write_text("initial " + name)
            initial = browser_worker(worker, core_revision)
            self.assertEqual(initial, browser_worker(worker, core_revision))
            self.assertRegex(initial, r"muninn-pwa-shell-browser-v5-[0-9a-f]{64}")
            for url in ("/app/discovery.js", "/app/browser.js", "/app/browser.css"):
                self.assertIn(url, initial)
            for name in names:
                with self.subTest(asset=name):
                    (root / name).write_text("changed " + name)
                    self.assertNotEqual(initial, browser_worker(worker, core_revision))
                    (root / name).write_text("initial " + name)
                    self.assertEqual(initial, browser_worker(worker, core_revision))
            self.assertNotEqual(initial, browser_worker(worker + "\n// upstream change", core_revision))
            # #113 changed embedded app.js but not the gateway assets or sw.js.
            # An updated core must still produce a new worker and shell cache.
            self.assertNotEqual(initial, browser_worker(worker, b"\x01" * 32))
            with self.assertRaises(web.HTTPInternalServerError):
                browser_worker("unrecognized shell", core_revision)

    def test_navigation_and_resource_boundary(self):
        for url in ['https://www.youtube.com/', 'https://accounts.google.com/ServiceLogin', 'https://youtu.be/aaaaaaaaaaa',
                    'https://www.tiktok.com/foryou', 'https://vm.tiktok.com/ZMexample/']:
            self.assertEqual(navigation_url(url), url)
        for url in ['http://youtube.com/', 'file:///etc/passwd','https://youtube.com.evil.test/',
                    'https://127.0.0.1/', 'https://youtube.com:8443/', 'https://u:p@youtube.com/']:
            with self.assertRaises(ValueError): navigation_url(url)
            self.assertFalse(request_allowed(url, 'document', True))
        self.assertTrue(request_allowed('https://i.ytimg.com/test.jpg','image',False))
        self.assertFalse(request_allowed('https://r1.googlevideo.com/videoplayback','fetch',False))
        self.assertFalse(request_allowed('https://www.youtube.com/video','media',False))
        self.assertFalse(request_allowed('https://i.ytimg.com/test','document',True))
        self.assertTrue(request_allowed('https://p16.tiktokcdn.com/cover.jpg','image',False))
        self.assertFalse(request_allowed('https://v16.tiktokv.com/tos/video','fetch',False))
        self.assertFalse(request_allowed('https://v16-webapp-prime.tiktok.com/bytes','fetch',False))
        self.assertFalse(request_allowed('https://www.tiktok.com/video/clip.mp4','fetch',False))
        with self.assertRaises(ValueError): navigation_url('https://tiktok.com.evil.test/@maker')

    def test_only_native_parser_inputs_are_captured(self):
        self.assertEqual(capture_kind('https://www.youtube.com/youtubei/v1/browse?key=secret','application/json'),'application/json')
        self.assertEqual(capture_kind('https://www.youtube.com/watch?v=aaaaaaaaaaa','text/html'),'text/html')
        self.assertEqual(capture_kind('https://www.tiktok.com/api/recommend/item_list/?msToken=private','application/json'),'application/json')
        self.assertEqual(capture_kind('https://www.tiktok.com/@creator/video/7668090902816017671','text/html'),'text/html')
        self.assertIsNone(capture_kind('https://www.tiktok.com/api/passport/account/login','application/json'))
        for url in ['https://accounts.google.com/', 'https://www.youtube.com/youtubei/v1/account', 'https://evil.test/']:
            self.assertIsNone(capture_kind(url,'application/json'))
        body=json.loads(safe_request_body('{"videoId":"aaaaaaaaaaa","context":{"user":"private"},"continuation":"next"}'))
        self.assertEqual(body, {'videoId':'aaaaaaaaaaa','continuation':'next'})
        self.assertIsNone(safe_request_body('not-json'))

    def test_public_urls_do_not_leak_login_queries(self):
        self.assertEqual(public_url('https://accounts.google.com/signin?email=private&token=secret'), 'https://accounts.google.com/signin')
        self.assertEqual(public_url('https://www.youtube.com/watch?v=aaaaaaaaaaa&token=secret'), 'https://www.youtube.com/watch?v=aaaaaaaaaaa')
        self.assertEqual(video_id('https://youtu.be/aaaaaaaaaaa'), 'aaaaaaaaaaa')
        self.assertIsNone(video_id('https://accounts.google.com/watch?v=aaaaaaaaaaa'))
        self.assertEqual(video_id('https://www.tiktok.com/@maker/video/7668090902816017671'), 'tt_7668090902816017671')
        self.assertIsNone(video_id('https://www.tiktok.com.evil.test/@maker/video/7668090902816017671'))
        self.assertEqual(public_url('https://www.tiktok.com/@maker/video/7668090902816017671?msToken=private'),
                         'https://www.tiktok.com/@maker/video/7668090902816017671')
        self.assertEqual(public_url('https://www.tiktok.com/search?q=Rust%20media&msToken=private&secUid=private'),
                         'https://www.tiktok.com/search?q=Rust+media')
        self.assertEqual(public_url('https://www.tiktok.com/foryou?q=private&msToken=private'),
                         'https://www.tiktok.com/foryou')
        self.assertFalse(key_allowed('Control+Shift+J'))

    def test_exact_origin_and_csrf(self):
        def req(method='POST',host='preview.test',origin='https://preview.test',header='pwa'):
            h={}
            if origin is not None:h['Origin']=origin
            if header is not None:h['X-Muninn-Client']=header
            return SimpleNamespace(method=method,host=host,headers=h)
        validate_request(req(),'https://preview.test','preview.test')
        validate_request(req('GET',origin=None,header=None),'https://preview.test','preview.test')
        for r in [req(host='evil.test'),req(origin='https://evil.test'),req(origin=None),req(header=None)]:
            with self.assertRaises(web.HTTPForbidden):validate_request(r,'https://preview.test','preview.test')


class OriginConfigurationTests(unittest.TestCase):
    def test_hostname_https_and_trailing_slash_origins_are_accepted(self):
        for origin in ("https://muninn-preview.test", "https://muninn-preview.test/"):
            with patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
                self.assertEqual(config(), ("https://muninn-preview.test", "muninn-preview.test"))
        with patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": "https://h:8443"}, clear=True):
            self.assertEqual(config(), ("https://h:8443", "h:8443"))
        with patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": "http://100.95.99.39:47871"}, clear=True):
            self.assertEqual(config(), ("http://100.95.99.39:47871", "100.95.99.39:47871"))

    def test_http_hostname_and_malformed_origins_are_rejected(self):
        for origin in ("http://muninn-preview.test", "https://user@preview.test",
                       "https://preview.test/path", "https://preview.test?x=1",
                       "https://preview.test:bad"):
            with self.subTest(origin=origin), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
                with self.assertRaises(RuntimeError):
                    config()

    def test_desktop_http_is_limited_to_tailnet_and_loopback_ips(self):
        with tempfile.TemporaryDirectory() as directory:
            token_file = Path(directory) / "token"
            token_file.write_text("test-token")
            base = {"MUNINN_WEB_ORIGIN": "https://preview.test", "MUNINN_WEB_AUTH": "authelia",
                    "MUNINN_WEB_TOKEN_FILE": str(token_file)}
            for origin, expected in (("http://100.95.99.39", True), ("http://127.0.0.1", True),
                                     ("http://desktop.test", False), ("https://desktop.test", True),
                                     ("https://user@host", False), ("https://host/path", False),
                                     ("https://host?x=1", False), ("https://host:bad", False),
                                     ("https://host/", True)):
                with patch.dict(os.environ, {**base, "MUNINN_DESKTOP_URL": origin}, clear=True):
                    app = create_app()
                    self.assertEqual(bool(app["desktop_url"]), expected)


    def test_literal_origin_syntax_is_validated_for_both_settings(self):
        for origin in ("https://h/?", "https://h/#", "https://h/./", "https://h/a/../",
                       "https://h/%2e/", "https://h//", "https://h:0", "https://h:",
                       "https://h:+80", "https://h:8x", "https://h:65536", "https://h:８０", "https://h／other"):
            with self.subTest(origin=origin), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
                with self.assertRaises(RuntimeError):
                    config()
                os.environ.update(MUNINN_WEB_ORIGIN="https://preview.test", MUNINN_WEB_AUTH="authelia",
                                  MUNINN_DESKTOP_URL=origin)
                self.assertEqual(create_app()["desktop_url"], "")

    def test_ipv6_authority_and_http_scope(self):
        for origin, expected in (
            ("http://[::1]:47871/", ("http://[::1]:47871", "[::1]:47871")),
            ("https://[2001:db8::1]:8443/", ("https://[2001:db8::1]:8443", "[2001:db8::1]:8443")),
            ("https://[2001:db8::1]:443/", ("https://[2001:db8::1]:443", "[2001:db8::1]:443")),
            ("http://127.9.8.7/", ("http://127.9.8.7", "127.9.8.7")),
        ):
            with self.subTest(origin=origin), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
                self.assertEqual(config(), expected)
                os.environ.update(MUNINN_WEB_ORIGIN="https://preview.test", MUNINN_WEB_AUTH="authelia",
                                  MUNINN_DESKTOP_URL=origin)
                self.assertEqual(create_app()["desktop_url"], expected[0])
        for origin in ("http://[::2]", "http://[::ffff:127.0.0.1]", "http://100.128.0.1",
                       "http://100.63.255.255", "http://localhost"):
            with self.subTest(origin=origin), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
                with self.assertRaises(RuntimeError):
                    config()


class GatewayAutheliaTests(unittest.TestCase):
    def request(self, peer="172.29.0.2", user="esben", proto="https"):
        class Transport:
            def get_extra_info(self, name):
                return (peer, 55000) if name == "peername" else None
        h = CIMultiDict({"Host": "muninn-preview.example.test"})
        if user is not None: h.add("Remote-User", user)
        if proto is not None: h.add("X-Forwarded-Proto", proto)
        return SimpleNamespace(
            transport=Transport(),
            headers=h,
            app={"auth_mode": "authelia",
                 "authority": "muninn-preview.example.test",
                 "proxy_ips": {ipaddress.ip_address("172.29.0.2")},
                 "gateway_secret": "a" * 64},
        )

    def test_desktop_gateway_routes_only_owner_requests_to_fixed_upstream(self):
        self.assertIsNone(desktop_path("GET", '/desktop/api/session'))
        self.assertEqual(desktop_path("GET", '/desktop/media/tt_7668090902816017671'),
                         '/media/tt_7668090902816017671')
        self.assertEqual(desktop_path("GET", '/desktop/api/entries'), '/api/entries')
        self.assertIsNone(desktop_path("GET", '/desktop/api/session'))
        self.assertIsNone(desktop_path("GET", '/desktop/api//entries'))
        self.assertEqual(desktop_path("GET", '/desktop/thumb/tt_7668090902816017671'),
                         '/thumb/tt_7668090902816017671')
        self.assertIsNone(desktop_path("GET", '/desktop/discover/thumb/tt_7668090902816017671'))
        for path in ('/desktop/api/../session', '/desktop/api/%2e%2e/session',
                     '/desktop/api/%2E%2E/session', '/desktop/api/%252e%252e/session',
                     '/desktop/api/%252E%252E/session', '/desktop/api/..%2fsecret',
                     '/desktop/api/%2e%2e%2fsecret', '/desktop/api/..%5csecret',
                     '/desktop/api//session', '/desktop/api/%00',
                     '/desktop/api/a%25b', '/desktop/admin', '/desktop/api',
                     '/desktop/media', '/desktop/thumb', '/desktop/api/'):
            with self.subTest(path=path):
                self.assertIsNone(desktop_path("GET", path))

    def test_encoded_slashes_are_rejected_from_actual_aiohttp_raw_path(self):
        request = make_mocked_request('GET', '/desktop/api%2Flibrary')
        self.assertEqual(request.raw_path, '/desktop/api%2Flibrary')
        self.assertIsNone(desktop_path("GET", request.raw_path.split('?', 1)[0]))
        self.assertEqual(desktop_path("GET", '/desktop/api/library'), '/api/library')

    def test_desktop_outage_never_replays_locally(self):
        async def check():
            calls = []
            class Http:
                def request(self, method, url, **kwargs):
                    calls.append(url)
                    raise OSError('unreachable')
            request = SimpleNamespace(
                path='/desktop/api/library', method='GET', raw_path='/desktop/api/library',
                query={}, headers=CIMultiDict({'Authorization':'evil', 'Cookie':'local'}),
                app={'auth_mode':'authelia', 'desktop_enabled':True, 'desktop_url':'http://fixed.invalid',
                     'desktop_token':'secret', 'desktop_http':Http(), 'http':Http()},
                read=AsyncMock(return_value=b''))
            with self.assertRaises(web.HTTPServiceUnavailable):
                await proxy(request)
            self.assertEqual(calls, [URL('http://fixed.invalid/api/library')])
        asyncio.run(check())

    def test_gateway_auth_is_not_a_spoofable_forwarded_header(self):
        valid = self.request()
        self.assertTrue(trusted_owner(valid))
        self.assertEqual(internal_identity_headers(valid)["X-Muninn-Gateway-Auth"], "a" * 64)
        for req in [self.request(peer="172.29.0.3"), self.request(peer="127.0.0.1"),
                    self.request(user=None), self.request(user="alice"),
                    self.request(proto="http"), self.request(proto=None)]:
            self.assertFalse(trusted_owner(req))
            with self.assertRaises(web.HTTPForbidden):
                internal_identity_headers(req)
        duplicate = self.request()
        duplicate.headers.add("Remote-User", "esben")
        self.assertFalse(trusted_owner(duplicate))
        duplicate = self.request()
        duplicate.headers.add("X-Forwarded-Proto", "https")
        self.assertFalse(trusted_owner(duplicate))
        forged = self.request()
        forged.headers["X-Muninn-Gateway-Auth"] = "a" * 64
        self.assertFalse(trusted_owner(forged))

    def test_authelia_healthcheck_remains_anonymous_without_opening_any_other_route(self):
        # Production Docker healthcheck originates in the container and has no
        # forward-auth identity. Rust exposes only this exact path anonymously.
        health = self.request(peer="127.0.0.1", user=None, proto=None)
        health.path = "/health"
        self.assertEqual(upstream_headers(health), {"Host": "muninn-preview.example.test"})
        for path in ("/health/", "/api/session", "/api/entries", "/app/", "/media/nonexistent"):
            health.path = path
            with self.assertRaises(web.HTTPForbidden):
                upstream_headers(health)
        owner = self.request()
        owner.path = "/api/session"
        headers = upstream_headers(owner)
        self.assertEqual(headers["Remote-User"], "esben")
        self.assertEqual(headers["X-Muninn-Gateway-Auth"], "a" * 64)
        self.assertNotIn("Cookie", headers)



class DesktopTokenFileTests(unittest.TestCase):
    def test_only_the_private_file_enables_desktop_and_whitespace_is_stripped(self):
        fixture = "offline-fixture"
        env = {"MUNINN_WEB_ORIGIN": "https://preview.test", "MUNINN_WEB_AUTH": "authelia",
               "MUNINN_DESKTOP_URL": "https://desktop.test", "MUNINN_DESKTOP_TOKEN": "unused-fixture"}
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, env, clear=True):
            self.assertFalse(create_app()["desktop_enabled"])
            path = Path(directory) / "desktop-secret"
            path.touch(mode=0o600)
            path.write_text(f"  {fixture}\n")
            os.environ["MUNINN_DESKTOP_TOKEN_FILE"] = str(path)
            app = create_app()
            self.assertTrue(app["desktop_enabled"])
            self.assertTrue(app["desktop_token"] == fixture)

    def test_nonprivate_empty_invalid_and_missing_files_are_rejected(self):
        env = {"MUNINN_WEB_ORIGIN": "https://preview.test", "MUNINN_WEB_AUTH": "authelia",
               "MUNINN_DESKTOP_URL": "https://desktop.test"}
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, env, clear=True):
            path = Path(directory) / "desktop-secret"
            os.environ["MUNINN_DESKTOP_TOKEN_FILE"] = str(path)
            with self.assertRaisesRegex(RuntimeError, "private file"):
                create_app()
            path.write_text("offline-fixture")
            path.chmod(0o644)
            with self.assertRaisesRegex(RuntimeError, "private file"):
                create_app()
            path.chmod(0o600)
            for contents in (" \n", "fixture\r\nUnexpected: header"):
                path.write_text(contents)
                with self.assertRaisesRegex(RuntimeError, "private file"):
                    create_app()
            os.environ["MUNINN_WEB_AUTH"] = "token"
            self.assertFalse(create_app()["desktop_enabled"])

    def test_desktop_settings_and_raw_token_env_do_not_reach_local_rust(self):
        inherited = {"MUNINN_DESKTOP_TOKEN": "unused-fixture", "MUNINN_DESKTOP_TOKEN_FILE": "/desktop-secret",
                     "MUNINN_DESKTOP_URL": "https://desktop.test", "MUNINN_DESKTOP_FUTURE": "value",
                     "MUNINN_WEB_TOKEN": "unused-fixture", "MUNINN_TOKEN": "unused-fixture",
                     "MUNINN_WEB_TOKEN_FILE": "/local-secret", "MUNINN_DATA_DIR": "/data"}
        for client_proxy in (True, False):
            env = child_environment(client_proxy, inherited, Path("/private"))
            self.assertFalse(any(key.startswith("MUNINN_DESKTOP_") for key in env))
            self.assertNotIn("MUNINN_WEB_TOKEN", env)
            self.assertNotIn("MUNINN_TOKEN", env)
            self.assertEqual(env["MUNINN_WEB_TOKEN_FILE"], "/local-secret")
            self.assertEqual(env["MUNINN_DATA_DIR"], "/data")


class DesktopBoundaryTests(unittest.IsolatedAsyncioTestCase):
    async def test_early_auth_errors_are_no_store_only_on_enabled_desktop_routes(self):
        for enabled, path in ((True, "/desktop/api/library"), (True, "/api/sources"),
                              (False, "/desktop/api/library"), (True, "/api/library")):
            for failure in ("host", "origin", "owner"):
                with self.subTest(enabled=enabled, path=path, failure=failure):
                    app = web.Application()
                    app.update(auth_mode="authelia", desktop_enabled=enabled,
                               authority="preview.test", origin="https://preview.test",
                               proxy_ips={ipaddress.ip_address("172.29.0.2")})
                    headers = {"Host": "other.test" if failure == "host" else "preview.test",
                               "Origin": "https://other.test" if failure == "origin" else app["origin"],
                               "Remote-User": "alice" if failure == "owner" else "esben",
                               "X-Forwarded-Proto": "https"}
                    transport = Mock()
                    transport.get_extra_info.return_value = ("172.29.0.2", 55000)
                    request = make_mocked_request("GET", path, app=app, headers=headers, transport=transport)
                    handler = AsyncMock()
                    with self.assertRaises(web.HTTPForbidden) as ctx:
                        await boundary(request, handler)
                    handler.assert_not_awaited()
                    error = ctx.exception
                    self.assertEqual(error.text, {"host": "Unexpected host", "origin": "Unexpected origin",
                                                  "owner": "Untrusted proxy or owner identity"}[failure])
                    expected = "no-store" if enabled and path != "/api/library" else None
                    self.assertEqual(error.headers.get("Cache-Control"), expected)


class DesktopProxyResponseTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.calls = []
        self.status = 200
        self.headers = {}
        self.chunks = [b'{"ok":true}']
        fixture = "offline-fixture"

        @contextlib.asynccontextmanager
        async def upstream_request(method, url, *, headers, allow_redirects, **kwargs):
            self.assertFalse(allow_redirects)
            self.assertTrue(headers.get("Authorization") == "Bearer " + fixture)
            self.assertEqual(headers.get("Accept-Encoding"), "identity")
            self.assertNotIn("Cookie", headers)
            self.calls.append((method, url, headers.get("Range")))

            async def iter_chunked(size):
                for chunk in self.chunks:
                    yield chunk

            yield SimpleNamespace(status=self.status, headers=CIMultiDict(self.headers),
                                  content=SimpleNamespace(iter_chunked=iter_chunked))

        app = web.Application(middlewares=[boundary])
        app.update(desktop_enabled=True, origin="https://preview.test", authority="preview.test",
                   auth_mode="authelia", proxy_ips={ipaddress.ip_address("127.0.0.1")},
                   desktop_url="https://desktop.test", desktop_token=fixture,
                   desktop_http=SimpleNamespace(request=upstream_request), http=Mock())
        app.router.add_route("*", "/{tail:.*}", proxy)
        self.client = TestClient(TestServer(app), headers={
            "Host": "preview.test", "Origin": "https://preview.test", "Remote-User": "esben",
            "X-Forwarded-Proto": "https", "X-Muninn-Client": "pwa", "Cookie": "local=fixture",
            "Authorization": "browser-supplied",
        })
        await self.client.start_server()
        self.addAsyncCleanup(self.client.close)

    async def test_exact_method_path_allowlist_before_bearer_is_attached(self):
        allowed = [("GET", "/api/library"), ("GET", "/api/entries"), ("GET", "/api/feeds"),
                   ("GET", "/api/feeds/latest"), ("GET", "/api/feeds/12"), ("POST", "/api/search"),
                   ("GET", "/api/video/abcdefghijk"), ("GET", "/api/watch/abcdefghijk"),
                   ("POST", "/api/watch/tt_7668090902816017671"),
                   ("GET", "/api/watch/abcdefghijk/playlist.m3u8?job=s31.1"),
                   ("GET", "/api/watch/abcdefghijk/seg/init.mp4?job=s31.1"),
                   ("GET", "/api/watch/abcdefghijk/seg/seg_00000.m4s?job=s31.1"),
                   ("GET", "/media/abcdefghijk.720"), ("HEAD", "/media/abcdefghijk.720"),
                   ("GET", "/thumb/tt_7668090902816017671"), ("POST", "/api/ingest/playback")]
        for method, path in allowed:
            with self.subTest(method=method, path=path):
                async with self.client.request(method, "/desktop" + path) as response:
                    self.assertEqual(response.status, 200)
        self.assertEqual([(method, url) for method, url, _ in self.calls],
                         [(method, URL("https://desktop.test" + path)) for method, path in allowed])
        self.calls.clear()
        denied = [("GET", "/api/feeds/12/items"), ("GET", "/api/feeds/latest/"), ("GET", "/api/feeds/x"),
                  ("GET", "/api/feedstuff"), ("HEAD", "/api/library"), ("GET", "/api/search"),
                  ("POST", "/api/search/extra"), ("GET", "/api/ingest/playback"),
                  ("GET", "/api/video/short"), ("GET", "/api/video/abcdefghijk.x"),
                  ("GET", "/api/watch/abcdefghijk/extra"), ("GET", "/api/watch/abcdefghijk/"),
                  ("POST", "/api/watch/abcdefghijk/playlist.m3u8"),
                  ("POST", "/api/watch/abcdefghijk/seg/init.mp4"), ("HEAD", "/api/watch/abcdefghijk"),
                  ("GET", "/api/watch/abcdefghijk/seg/..%2Finvalid"),
                  ("GET", "/api/watch/abcdefghijk/seg/index.m3u8"),
                  ("GET", "/api/watch/abcdefghijk/seg/seg_.m4s"), ("GET", "/api/watch/tt_123"),
                  ("GET", "/media/foo..bar"), ("POST", "/media/abcdefghijk.720"),
                  ("HEAD", "/thumb/abcdefghijk"), ("GET", "/discover/thumb/abcdefghijk")]
        for method, path in denied:
            with self.subTest(method=method, path=path):
                async with self.client.request(method, URL("/desktop" + path, encoded=True)) as response:
                    self.assertEqual(response.status, 404)
                    self.assertEqual(response.headers["Cache-Control"], "no-store")
        self.assertEqual(self.calls, [])

    async def test_watch_and_other_text_reject_native_markers_before_sending_bytes(self):
        watch = "/desktop/api/watch/abcdefghijk"
        for path, mime, chunks in (
            (watch, "application/octet-stream", [b'{"url":"/h/ab', b'12/index.m3u8"}']),
            (watch + "/seg/init.mp4", "video/mp4", [b"/s/AB12/seg.ts"]),
            (watch + "/playlist.m3u8", "application/vnd.apple.mpegurl", [b"#EXTM3U\n/s/AB12/seg.ts\n"]),
            ("/desktop/api/entries", "application/json", [b'{"url":"https://h/play?token=fixture"}']),
            ("/desktop/thumb/abcdefghijk", "text/plain", [b"Bea", b"rer fixture"]),
            ("/desktop/media/abcdefghijk.720", "audio/x-mpegurl", [b"#EXTM3U\n/h/ab12/init.mp4\n"]),
            (watch, "application/json", [rb'{"url":"\/s\/ab12\u002Findex.m3u8"}']),
            (watch, "application/json", [b'{"url":"%2Fh%2FAB12%2Findex.m3u8"}']),
        ):
            with self.subTest(path=path, mime=mime):
                self.headers = {"Content-Type": mime}
                self.chunks = chunks
                async with self.client.get(path) as response:
                    self.assertEqual(response.status, 502)
                    self.assertEqual(await response.text(), DESKTOP_UNSAFE_RESPONSE)
                    self.assertEqual(response.headers["Cache-Control"], "no-store")

    async def test_text_body_size_and_encoding_fail_closed(self):
        path = "/desktop/api/watch/abcdefghijk"
        self.chunks = [b"x" * (DESKTOP_BODY_LIMIT // 2)] * 2
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(len(await response.read()), DESKTOP_BODY_LIMIT)
        self.chunks.append(b"x")
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 502)
            self.assertEqual(await response.text(), DESKTOP_UNSAFE_RESPONSE)
        self.headers = {"Content-Encoding": "gzip"}
        self.chunks = [gzip.compress(b'{"url":"/h/ab12/playlist.m3u8"}')]
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 502)
            self.assertEqual(await response.text(), DESKTOP_UNSAFE_RESPONSE)

    async def test_token_free_watch_response_and_playlist_are_forwarded_unchanged(self):
        path = "/desktop/api/watch/abcdefghijk"
        for suffix, mime, body in (
            ("", "application/json", b'{"hls_url":"/api/watch/abcdefghijk/playlist.m3u8?job=s31.1"}'),
            ("/playlist.m3u8", "application/vnd.apple.mpegurl", b"#EXTM3U\nseg/seg_00000.m4s?job=s31.1\n"),
        ):
            self.headers = {"Content-Type": mime, "Content-Length": "999", "Cache-Control": "public"}
            self.chunks = [body]
            async with self.client.get(path + suffix) as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.headers["Content-Type"], mime)
                self.assertEqual(response.headers["Cache-Control"], "no-store")
                self.assertEqual(response.headers["Content-Length"], str(len(body)))
                self.assertEqual(await response.read(), body)

    async def test_response_headers_are_allowlisted_and_security_headers_are_on_the_wire(self):
        blocked = {"Access-Control-Allow-Origin": "*", "Access-Control-Allow-Credentials": "true",
                   "Clear-Site-Data": '"*"', "Refresh": "0;url=https://other.test", "Set-Cookie": "x=y",
                   "Location": "https://other.test", "WWW-Authenticate": "Basic", "Link": "<https://other.test>",
                   "Content-Disposition": "attachment", "Server": "upstream-server", "X-Custom": "drop"}
        self.headers = {**blocked, "Content-Type": "application/json", "Connection": "ETag", "ETag": '"drop"',
                        "X-Content-Type-Options": "upstream", "Cross-Origin-Resource-Policy": "cross-origin"}
        async with self.client.get("/desktop/api/library") as response:
            self.assertEqual(response.status, 200)
            for header in (blocked.keys() - {"Server"}) | {"ETag", "Connection"}:
                self.assertNotIn(header, response.headers)
            self.assertNotEqual(response.headers.get("Server"), "upstream-server")
            self.assertEqual(response.headers["X-Content-Type-Options"], "nosniff")
            self.assertEqual(response.headers["Cross-Origin-Resource-Policy"], "same-origin")
            self.assertEqual(response.headers["Cache-Control"], "no-store")

    async def test_media_and_thumbnails_keep_binary_bytes_and_range_headers(self):
        body = b"\x00/h/ab12/\xff" + b"\x00" * DESKTOP_BODY_LIMIT
        self.chunks = [body]
        self.status = 206
        end = len(body) - 1
        self.headers = {"Content-Type": "video/mp4", "Content-Length": str(len(body)),
                        "Content-Range": f"bytes 0-{end}/{len(body) + 1}", "Accept-Ranges": "bytes",
                        "ETag": '"edition"', "Last-Modified": "Wed, 01 Jan 2025 00:00:00 GMT",
                        "Cache-Control": "private, max-age=60", "Refresh": "0"}
        for method in ("GET", "HEAD"):
            async with self.client.request(method, "/desktop/media/abcdefghijk.720",
                                           headers={"Range": f"bytes=0-{end}"}) as response:
                self.assertEqual(response.status, 206)
                for key in self.headers.keys() - {"Refresh"}:
                    self.assertEqual(response.headers[key], self.headers[key])
                self.assertNotIn("Refresh", response.headers)
                self.assertEqual(response.headers["X-Content-Type-Options"], "nosniff")
                self.assertEqual(response.headers["Cross-Origin-Resource-Policy"], "same-origin")
                self.assertEqual(await response.read(), body if method == "GET" else b"")
                self.assertEqual(self.calls[-1][2], f"bytes=0-{end}")
        self.status = 200
        self.headers = {"Content-Type": "image/jpeg", "Content-Length": str(len(body))}
        async with self.client.get("/desktop/thumb/abcdefghijk") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.read(), body)
            self.assertEqual(response.headers["Cache-Control"], "no-store")
            self.assertEqual(self.calls[-1][1].path, "/thumb/abcdefghijk")


class DesktopDisabledAppTests(unittest.IsolatedAsyncioTestCase):
    async def test_token_legacy_app_has_no_desktop_hooks_and_health_is_anonymous(self):
        with tempfile.TemporaryDirectory() as directory:
            token_file = Path(directory) / "token"
            token_file.write_text("test-token")
            env = {"MUNINN_WEB_ORIGIN": "https://muninn-preview.test",
                   "MUNINN_WEB_AUTH": "token",
                   "MUNINN_WEB_TOKEN_FILE": str(token_file),
                   "MUNINN_PREVIEW_LEGACY_BROWSER": "1"}
            with patch.dict(os.environ, env, clear=True):
                app = create_app()
        self.assertEqual(len(app.cleanup_ctx), 1)
        self.assertFalse(app["desktop_enabled"])
        self.assertNotIn("/api/sources", {route.resource.canonical for route in app.router.routes()})

        calls = []
        class Upstream:
            status = 200
            headers = CIMultiDict()
            class Content:
                async def iter_chunked(self, size):
                    yield b'{"ok":true}'
            content = Content()
            async def __aenter__(self): return self
            async def __aexit__(self, *args): return False

        class Http:
            def request(self, method, url, **kwargs):
                calls.append((method, url, kwargs))
                return Upstream()

        request = make_mocked_request("GET", "/health", headers={"Host": "muninn-preview.test"}, app=app)
        request.app["http"] = Http()
        response = await proxy(request)
        self.assertEqual(response.status, 200)
        self.assertEqual(calls[0][0:2], ("GET", "http://127.0.0.1:47872/health"))
        self.assertNotIn("Authorization", calls[0][2]["headers"])
        self.assertNotIn("Remote-User", calls[0][2]["headers"])


class RewrittenProxyHeadersTests(unittest.IsolatedAsyncioTestCase):
    async def test_rewritten_responses_drop_upstream_encoding_and_length(self):
        class Upstream:
            status = 200
            headers = CIMultiDict({"Content-Length": "3", "Content-Encoding": "gzip", "Content-Type": "text/plain"})
            class Content:
                async def iter_chunked(self, size):
                    yield b"abc"
            content = Content()
            async def text(self): return "abc"
            async def read(self): return b"abc"
        class Http:
            def request(self, *args, **kwargs):
                class Context:
                    async def __aenter__(self): return Upstream()
                    async def __aexit__(self, *args): return False
                return Context()
        # Feed detail is inspected but not rewritten; its wire bytes and
        # encoding are covered by the compressed-feed compatibility test.
        for path in ("/app/", "/app/sw.js"):
            req = SimpleNamespace(method="GET", path=path, raw_path=path,
                headers=CIMultiDict({"Host": "preview.test"}), app={"http": Http(), "auth_mode": "token",
                "authority": "preview.test", "client_proxy": True, "core_revision": b"test", "covers": OrderedDict()},
                read=AsyncMock(return_value=b""))
            if path == "/app/sw.js":
                with patch("gateway.browser_worker", return_value="rewritten worker"):
                    response = await proxy(req)
            else:
                response = await proxy(req)
            self.assertNotIn("Content-Encoding", response.headers)
            self.assertTrue("Content-Length" not in response.headers
                            or int(response.headers["Content-Length"]) == len(response.body))

        # Content-Length is computed when aiohttp prepares the response for the
        # wire, not when proxy_response() constructs its unprepared response.

        class Upstream:
            status = 200
            headers = CIMultiDict({"Content-Length": "3", "Content-Encoding": "gzip",
                                   "Content-Type": "text/plain"})

            class Content:
                async def iter_chunked(self, size):
                    yield b"abc"

            content = Content()
            async def text(self): return "abc"
            async def read(self): return b"abc"

        class Http:
            def request(self, *args, **kwargs):
                class Context:
                    async def __aenter__(self): return Upstream()
                    async def __aexit__(self, *args): return False
                return Context()

        async def handler(request):
            request.app.update(http=Http(), auth_mode="token", authority="preview.test",
                               client_proxy=True, core_revision=b"test", covers=OrderedDict())
            return await proxy(request)

        app = web.Application()
        app.router.add_get("/{tail:.*}", handler)
        client = TestClient(TestServer(app))
        await client.start_server()
        try:
            response = await client.get("/app/")
            body = await response.read()
            self.assertEqual(len(body), int(response.headers["Content-Length"]))
            self.assertNotIn("Content-Encoding", response.headers)
            response = await client.get("/app/")
            self.assertEqual(response.status, 200)
            self.assertEqual(len(await response.read()), int(response.headers["Content-Length"]))
        finally:
            await client.close()


class DisabledGatewayCompatibilityTests(unittest.IsolatedAsyncioTestCase):
    def test_local_request_preserves_allowlisted_connection_nominated_headers(self):
        app = web.Application()
        app["auth_mode"] = "token"
        request = make_mocked_request("GET", "/media/abcdefghijk", app=app, headers={
            "Host": "preview.test", "Connection": "Range, Accept", "Range": "bytes=0-9", "Accept": "video/mp4",
        })
        self.assertEqual(upstream_headers(request), {"Host": "preview.test", "Range": "bytes=0-9", "Accept": "video/mp4"})

    async def test_local_stream_failure_propagates_without_aborting_transport(self):
        response = Mock(prepare=AsyncMock(), write=AsyncMock(), write_eof=AsyncMock())
        transport = Mock()
        request = SimpleNamespace(path="/media/abcdefghijk", method="GET", transport=transport, app={})

        async def chunks(size):
            yield b"data"
            raise OSError("upstream disconnected")

        upstream = SimpleNamespace(status=200, headers=CIMultiDict(), content=SimpleNamespace(iter_chunked=chunks))
        with patch("gateway.web.StreamResponse", return_value=response):
            with self.assertRaisesRegex(OSError, "upstream disconnected"):
                await proxy_response(request, upstream)
        transport.abort.assert_not_called()
        response.write.assert_awaited_once_with(b"data")
        response.write_eof.assert_not_awaited()

    async def test_compressed_local_feed_preserves_original_encoding_bytes_and_length(self):
        body = gzip.compress(b'{"items":[]}')

        async def handler(request):
            upstream = SimpleNamespace(status=200, read=AsyncMock(return_value=body), headers=CIMultiDict({
                "Content-Length": str(len(body)), "Content-Encoding": "gzip", "Content-Type": "application/json",
            }))
            return await proxy_response(request, upstream)

        app = web.Application()
        app["covers"] = OrderedDict()
        app.router.add_get("/api/feeds/1", handler)
        async with TestClient(TestServer(app), auto_decompress=False) as client:
            async with client.get("/api/feeds/1") as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.headers["Content-Encoding"], "gzip")
                self.assertEqual(response.headers["Content-Length"], str(len(body)))
                self.assertEqual(await response.read(), body)

    async def test_local_response_preserves_connection_nominated_headers_and_length(self):
        class Upstream:
            status = 200
            headers = CIMultiDict({"Connection": "X-Private", "X-Private": "preserve-me",
                                   "Content-Length": "4", "Content-Type": "text/plain"})

            class Content:
                async def iter_chunked(self, size):
                    yield b"data"

            content = Content()

        class Response:
            prepared = False
            headers = CIMultiDict()

            def __init__(self, status, headers):
                self.status, self.headers = status, CIMultiDict(headers)
                self.body = bytearray()

            async def prepare(self, request):
                self.prepared = True

            async def write(self, chunk):
                self.body.extend(chunk)

            async def write_eof(self):
                pass

        request = SimpleNamespace(path="/api/sources", method="GET", transport=None,
                                  app={"client_proxy": True})
        with patch("gateway.web.StreamResponse", Response):
            response = await __import__("gateway").proxy_response(request, Upstream())
        self.assertEqual(response.headers["X-Private"], "preserve-me")
        self.assertEqual(response.headers["Content-Length"], "4")
        self.assertEqual(response.body, b"data")


class TrackedPwaNavigationTests(unittest.IsolatedAsyncioTestCase):
    async def test_real_app_url_query_still_receives_browser_bootstrap(self):
        # The owner opens /app/?utm_source=chatgpt.com from ChatGPT.
        # A query must not bypass the gateway's Browse-enabled HTML response.
        paths = []
        class Upstream:
            status = 200
            headers = CIMultiDict({'Content-Type':'text/html', 'Content-Length':'37'})
            async def __aenter__(self):return self
            async def __aexit__(self,*args):return False
            async def text(self):return '<html><head><title>Muninn</title></head><body>Library</body></html>'
        class Http:
            def request(self,method,url,**kwargs):
                paths.append((method,url,kwargs.get('allow_redirects')))
                return Upstream()
        for path in ('/app/', '/app/index.html'):
            req=SimpleNamespace(
                method='GET',path=path,
                raw_path=path+'?utm_source=chatgpt.com',
                headers=CIMultiDict({'Host':'muninn-preview.example.test'}),
                app={'auth_mode':'token','authority':'muninn-preview.example.test','http':Http()},
                read=AsyncMock(return_value=b''))
            response=await proxy(req)
            self.assertEqual(response.status,200)
            self.assertEqual(response.content_type, 'text/html')
            self.assertNotIn('Content-Length', response.headers)
            self.assertIn('name="muninn-source-browser" content="enabled"',response.text)
            self.assertIn('/app/discovery.js',response.text)
            self.assertIn('/app/browser.js',response.text)
            self.assertIn('/app/browser.css',response.text)
            self.assertEqual(paths[-1],('GET','http://127.0.0.1:47872'+req.raw_path,False))


class BrowserTests(unittest.IsolatedAsyncioTestCase):
    async def test_cookies_are_private_atomic_and_scoped(self):
        with tempfile.TemporaryDirectory() as d:
            browser=Browser(Path(d),None,'http://127.0.0.1:47873','test')
            browser.context=SimpleNamespace(cookies=AsyncMock(return_value=[
                {'domain':'.youtube.com','path':'/','name':'SID','value':'fixture-private','secure':True,'httpOnly':True,'expires':-1},
                {'domain':'accounts.google.com','path':'/','name':'SID','value':'other-private','secure':True,'httpOnly':True,'expires':-1}]))
            await asyncio.gather(browser.sync_cookies(),browser.sync_cookies())
            path=Path(d)/'youtube-cookies.json'
            self.assertEqual(path.stat().st_mode & 0o777,0o600)
            rows=json.loads(path.read_text());self.assertEqual(len(rows),1)
            self.assertEqual(rows[0]['domain'],'.youtube.com')
            tt=Path(d)/'tiktok-cookies.json'
            self.assertEqual(tt.stat().st_mode & 0o777,0o600)
            self.assertEqual(json.loads(tt.read_text()),[])
            self.assertNotIn('fixture-private',json.dumps(await browser.state()))

    async def test_capture_queue_is_bounded_and_tabs_use_native_open_encounter(self):
        with tempfile.TemporaryDirectory() as d:
            browser=Browser(Path(d),None,'http://127.0.0.1:47873','test')
            for _ in range(30):browser._queue_tab('id',SimpleNamespace(url='https://www.youtube.com/watch?v=aaaaaaaaaaa'))
            self.assertEqual(browser.queue.qsize(),16)
            self.assertEqual(browser.dropped,14)
            kind,payload,epoch=browser.queue.get_nowait()
            self.assertEqual((kind,payload['state'],payload['video_id']),('tab','open','aaaaaaaaaaa'))

    async def test_private_cookies_are_refreshed_before_tab_downloads(self):
        with tempfile.TemporaryDirectory() as d:
            browser=Browser(Path(d),None,'http://127.0.0.1:47873','test')
            order=[]
            async def sync():order.append('cookies')
            async def post(*args):order.append('tab')
            browser.sync_cookies=sync;browser._post=post
            task=asyncio.create_task(browser._consume())
            browser._queue_tab('id',SimpleNamespace(url='https://www.youtube.com/watch?v=aaaaaaaaaaa'))
            await browser.queue.join()
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):await task
            self.assertEqual(order,['cookies','tab'])

    async def test_scroll_targets_pointer_before_wheel_and_rejects_outside_viewport(self):
        with tempfile.TemporaryDirectory() as d:
            browser=Browser(Path(d),None,'http://127.0.0.1:47873','test')
            order=[]
            async def move(x,y): order.append(('move',x,y))
            async def wheel(x,y): order.append(('wheel',x,y))
            browser.pages['tab']=SimpleNamespace(is_closed=lambda:False,
                mouse=SimpleNamespace(move=move,wheel=wheel))
            browser.state=AsyncMock(return_value={})
            await browser.action({'action':'scroll','tab':'tab','dy':120,'x':900,'y':400})
            self.assertEqual(order,[('move',900,400),('wheel',0,120)])
            with self.assertRaises(ValueError):
                await browser.action({'action':'scroll','tab':'tab','dy':120,'x':1280,'y':400})
            self.assertEqual(len(order),2)
            await browser.action({'action':'scroll','tab':'tab','dy':-600})
            self.assertEqual(order[-1],('wheel',0,-600))

    async def test_failed_new_navigation_releases_only_the_new_tab(self):
        with tempfile.TemporaryDirectory() as d:
            browser = Browser(Path(d), None, 'http://127.0.0.1:47873', 'test')
            existing = SimpleNamespace(is_closed=lambda: False, close=AsyncMock())
            browser.pages['existing'] = existing
            created = []
            async def new_page():
                ident = 'new-' + str(len(created))
                async def close():
                    browser.pages.pop(ident, None)
                page = SimpleNamespace(
                    goto=AsyncMock(side_effect=RuntimeError('fixture navigation failure')
                                   if len(created) < 4 else None),
                    close=AsyncMock(side_effect=close))
                created.append((ident, page))
                return page
            async def register(page):
                browser.pages[created[-1][0]] = page
            browser.context = SimpleNamespace(new_page=new_page)
            browser._register = register
            browser.sync_cookies = AsyncMock()
            browser.state = AsyncMock(return_value={'running': True})
            command = {'action': 'new', 'url': 'https://www.tiktok.com/foryou'}
            for _ in range(4):
                with self.assertRaisesRegex(RuntimeError, 'fixture navigation failure'):
                    await browser.action(command)
                self.assertEqual(list(browser.pages), ['existing'])
                created[-1][1].close.assert_awaited_once()
            self.assertEqual(await browser.action(command), {'running': True})
            self.assertEqual(list(browser.pages), ['existing', 'new-4'])
            created[-1][1].close.assert_not_awaited()
            existing.close.assert_not_awaited()

    async def test_closed_persistent_context_can_restart_without_reset(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            browser = Browser(root, None, 'http://127.0.0.1:47873', 'test')
            profile = root / 'profile'
            profile.mkdir()
            marker = profile / 'session-fixture'
            marker.write_text('keep')
            cookie = root / 'youtube-cookies.json'
            cookie.write_text('[]')
            old_context = SimpleNamespace(close=AsyncMock(), cookies=AsyncMock())
            old_driver = SimpleNamespace(stop=AsyncMock())
            browser.context, browser.driver = old_context, old_driver
            browser.pages['dead'] = SimpleNamespace(is_closed=lambda: True)
            browser._context_closed(old_context)
            state = await browser.state()
            self.assertFalse(state['running'])
            self.assertEqual(state['tabs'], [])
            await browser.sync_cookies()
            old_context.cookies.assert_not_awaited()
            events = {}
            replacement = SimpleNamespace(
                on=lambda event, callback: events.update({event: callback}),
                route=AsyncMock(), add_init_script=AsyncMock(), pages=[],
                close=AsyncMock(), cookies=AsyncMock(return_value=[]))
            launch = AsyncMock(return_value=replacement)
            driver = SimpleNamespace(chromium=SimpleNamespace(launch_persistent_context=launch),
                                     stop=AsyncMock())
            with patch('patchright.async_api.async_playwright',
                       return_value=SimpleNamespace(start=AsyncMock(return_value=driver))):
                try:
                    await browser.start()
                    self.assertTrue((await browser.state())['running'])
                    launch.assert_awaited_once()
                    self.assertEqual(launch.call_args.args[0], str(profile))
                    self.assertTrue(launch.call_args.kwargs['chromium_sandbox'])
                    old_driver.stop.assert_awaited_once()
                    old_context.close.assert_not_awaited()
                    self.assertEqual(marker.read_text(), 'keep')
                    self.assertTrue(cookie.exists())
                    browser._context_closed(old_context)
                    self.assertTrue((await browser.state())['running'])
                    events['close'](replacement)
                    self.assertFalse((await browser.state())['running'])
                finally:
                    await browser.close()

    async def test_browser_access_requires_real_muninn_session(self):
        class Response:
            status=401
            async def __aenter__(self):return self
            async def __aexit__(self,*args):pass
        calls=[]
        def get(url,**kw):calls.append((url,kw));return Response()
        request=SimpleNamespace(headers=CIMultiDict({'Cookie':'untrusted=1'}),app={'authority':'preview.test','http':SimpleNamespace(get=get)})
        with self.assertRaises(web.HTTPUnauthorized):await authenticated(request)
        self.assertEqual(calls[0][0],'http://127.0.0.1:47872/api/session')
        self.assertFalse(calls[0][1]['allow_redirects'])

if __name__=='__main__':unittest.main()
