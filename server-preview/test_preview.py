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
from urllib.parse import quote, urlsplit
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
    DESKTOP_BODY_LIMIT, DESKTOP_TEXT_URL, DESKTOP_THUMBNAIL_LIMIT, DESKTOP_UNAVAILABLE, DESKTOP_UNSAFE_RESPONSE,
    authenticated, boundary, browser_worker,
    child_environment, config, create_app, desktop_client_session, desktop_path, desktop_status,
    internal_identity_headers, parse_desktop_origin, proxy, proxy_response, trusted_owner,
    upstream_headers, validate_request,
)
from policy import *


class CapturedCoverTests(unittest.TestCase):
    def test_text_url_scrubber_handles_unicode_casefold_overlap_quickly(self):
        import time

        crafted = "k" * 5000 + "K" * 50
        started = time.monotonic()
        DESKTOP_TEXT_URL.search(crafted)
        self.assertLess(time.monotonic() - started, 0.5)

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
            next_worker = worker.replace("shell-v2", "shell-v3")
            for client_proxy in (True, False):
                updated = browser_worker(next_worker, core_revision, client_proxy)
                self.assertNotIn("muninn-pwa-shell-v3", updated)
                self.assertIn("/app/discovery.js", updated)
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
        self.assertEqual(json.loads(safe_request_body('{"videoId":"aaaaaaaaaaa"}')), {"videoId": "aaaaaaaaaaa"})
        for invalid in ('null', '[]', '42', '""'):
            self.assertIsNone(safe_request_body('{"continuation":' + invalid + '}'))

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
        for authority in ("localhost", "localhost:47871", "127.0.0.1:47871", "[::1]:47871"):
            origin = f"http://{authority}"
            with self.subTest(origin=origin), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
                self.assertEqual(config(), (origin, authority))

    def test_http_hostname_and_malformed_origins_are_rejected(self):
        for origin in ("http://muninn-preview.test", "https://user@preview.test",
                       "https://preview.test/path", "https://preview.test?x=1", "https://preview.test#fragment",
                       "http://100.95.99.39:47871", "http://127.9.8.7/", "ftp://preview.test"):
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


    def test_literal_desktop_origin_syntax_is_validated(self):
        for origin in ("https://h/?", "https://h/#", "https://h/./", "https://h/a/../",
                       "https://h/%2e/", "https://h//", "https://h:0", "https://h:",
                       "https://h:+80", "https://h:8x", "https://h:65536", "https://h:８０", "https://h／other",
                       "https://h:bad", "https://h..test", "https://-h.test", "https://h_test",
                       "https://[::1]junk:443", "https://[::gg]", "https://::1", "https://[fe80::1%25eth0]"):
            with self.subTest(origin=origin), patch.dict(os.environ, {
                "MUNINN_WEB_ORIGIN": "https://preview.test", "MUNINN_WEB_AUTH": "authelia",
                "MUNINN_DESKTOP_URL": origin,
            }, clear=True):
                with self.assertRaises(ValueError):
                    parse_desktop_origin(origin)
                self.assertEqual(create_app()["desktop_url"], "")

    def test_public_validation_retains_main_slash_and_port_behavior(self):
        # Main strips all trailing slashes and uses netloc (does not parse its port).
        for value, expected in (
            ("https://h//", ("https://h", "h")),
            ("https://h:bad", ("https://h:bad", "h:bad")),
            ("https://H:00443/", ("https://H:00443", "h:00443")),
        ):
            with self.subTest(value=value), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": value}, clear=True):
                self.assertEqual(config(), expected)
        for value in ("https://h/?", "https://h/#", "https://h/./", "https://h/a/../", "https://h/%2e/"):
            with self.subTest(value=value), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": value}, clear=True):
                with self.assertRaises(RuntimeError):
                    config()
        for value in ("https://h:", "https://h:0", "https://h:+80", "https://h:8x", "https://h:65536", "https://h:８０"):
            with self.subTest(value=value), patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": value}, clear=True):
                self.assertEqual(config(), (value, urlsplit(value).netloc))
        value = "https://h／other"
        with patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": value}, clear=True):
            with self.assertRaises(ValueError):
                config()

    def test_public_ipv6_authority_matches_child_environment_and_health(self):
        value = "https://[2001:0DB8:0000:0000::0001]:443/"
        with patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": value}, clear=True):
            origin, authority = config()
            self.assertEqual(origin, value.rstrip("/"))
            self.assertEqual(authority, "[2001:0db8:0000:0000::0001]:443")
            # health.py takes netloc directly; the gateway compares Host case-insensitively.
            host = urlsplit(value).netloc
            self.assertEqual(authority, host.lower())
            validate_request(SimpleNamespace(host=host, method="GET", headers={}), origin, authority)
            inherited = child_environment(True, os.environ, Path("/unused"))
            self.assertEqual(inherited["MUNINN_WEB_ORIGIN"], value)

    def test_ipv6_authority_and_http_scope(self):
        for origin, expected in (
            ("http://[::1]:47871/", ("http://[::1]:47871", "[::1]:47871")),
            ("https://[2001:db8::1]:8443/", ("https://[2001:db8::1]:8443", "[2001:db8::1]:8443")),
            ("https://[2001:db8:0::1]:8443/", ("https://[2001:db8::1]:8443", "[2001:db8::1]:8443")),
            ("https://[2001:db8::1]:443/", ("https://[2001:db8::1]:443", "[2001:db8::1]:443")),
            ("http://127.9.8.7/", ("http://127.9.8.7", "127.9.8.7")),
            ("http://100.64.0.0:47871", ("http://100.64.0.0:47871", "100.64.0.0:47871")),
            ("http://100.127.255.255", ("http://100.127.255.255", "100.127.255.255")),
        ):
            with self.subTest(origin=origin), patch.dict(os.environ, {
                "MUNINN_WEB_ORIGIN": "https://preview.test", "MUNINN_WEB_AUTH": "authelia",
                "MUNINN_DESKTOP_URL": origin,
            }, clear=True):
                self.assertEqual(parse_desktop_origin(origin), expected)
                self.assertEqual(create_app()["desktop_url"], expected[0])
        for origin in ("http://[::2]", "http://[::ffff:127.0.0.1]", "http://100.128.0.1",
                       "http://100.63.255.255", "http://localhost"):
            with self.subTest(origin=origin):
                with self.assertRaises(ValueError):
                    parse_desktop_origin(origin)
                if origin != "http://localhost":
                    with patch.dict(os.environ, {"MUNINN_WEB_ORIGIN": origin}, clear=True):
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
        self.assertIsNone(desktop_path("GET", '/desktop/media/tt_7668090902816017671'))
        self.assertEqual(desktop_path("GET", '/desktop/api/entries'), '/api/entries')
        self.assertIsNone(desktop_path("GET", '/desktop/api/session'))
        self.assertIsNone(desktop_path("GET", '/desktop/api//entries'))
        self.assertEqual(desktop_path("GET", '/desktop/thumb/tt_7668090902816017671'),
                         '/thumb/tt_7668090902816017671')
        self.assertIsNone(desktop_path("GET", '/desktop/discover/thumb/tt_7668090902816017671'))
        self.assertIsNone(desktop_path("GET", '/desktop/api/video/abcdefghijk'))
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
                              (True, "/desktop/thumb/abcdefghijk"),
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
                    if path.startswith("/desktop/thumb/"):
                        expected = "private, no-store"
                    self.assertEqual(error.headers.get("Cache-Control"), expected)
                    self.assertEqual(error.headers.get("Content-Security-Policy"),
                                     "default-src 'none'; sandbox" if expected else None)
                    self.assertEqual(error.headers.get("X-Content-Type-Options"), "nosniff" if expected else None)
                    self.assertEqual(error.headers.get("Cross-Origin-Resource-Policy"), "same-origin" if expected else None)


class DesktopProxyResponseTests(unittest.IsolatedAsyncioTestCase):
    IMAGE_SIGNATURES = {
        "image/jpeg": b"\xff\xd8\xff",
        "image/png": b"\x89PNG\r\n\x1a\n",
        "image/webp": b"RIFF\x00\x00\x00\x00WEBP",
        "image/gif": b"GIF89a",
    }

    @staticmethod
    def fake_adapter(handler):
        # Keep the fake's routes independent of the gateway allowlist.
        app = web.Application()
        for path in ("/api/library", "/api/entries", "/api/feeds", "/api/feeds/latest",
                     r"/api/feeds/{id:0*[1-9][0-9]*}", "/thumb/{id}"):
            app.router.add_get(path, handler)
        app.router.add_post("/api/search", handler)
        return app

    async def asyncSetUp(self):
        self.calls = []
        self.status = 200
        self.headers = {"Content-Type": "application/json"}
        self.chunks = [b'{"ok":true}']
        self.read_gate = None
        self.fixture = "offline-fixture" + "/+="

        async def unused_handler(request):
            raise AssertionError("This mock resolves routes without calling their handlers")

        adapter = self.fake_adapter(unused_handler)

        @contextlib.asynccontextmanager
        async def upstream_request(method, url, *, headers, allow_redirects, **kwargs):
            self.assertFalse(allow_redirects)
            self.assertTrue(headers.get("Authorization") == "Bearer " + self.fixture)
            self.assertEqual(headers.get("Accept-Encoding"), "identity")
            self.assertNotIn("Cookie", headers)
            self.calls.append((method, url, {name: value for name, value in headers.items() if name != "Authorization"}))

            async def iter_chunked(size):
                if self.read_gate is not None:
                    await self.read_gate.wait()
                for chunk in self.chunks:
                    yield chunk

            route = await adapter.router.resolve(make_mocked_request(method, url.raw_path_qs))
            if route.http_exception is not None:
                async def error_body(size):
                    yield b'{"error":"operation not exposed by this server"}'

                yield SimpleNamespace(status=route.http_exception.status,
                                      headers=CIMultiDict({"Content-Type": "application/json"}),
                                      content=SimpleNamespace(iter_chunked=error_body))
            else:
                yield SimpleNamespace(status=self.status, headers=CIMultiDict(self.headers),
                                      content=SimpleNamespace(iter_chunked=iter_chunked))

        app = web.Application(middlewares=[boundary])
        app.update(desktop_enabled=True, origin="https://preview.test", authority="preview.test",
                   auth_mode="authelia", proxy_ips={ipaddress.ip_address("127.0.0.1")},
                   desktop_url="https://desktop.test", desktop_token=self.fixture, gateway_secret="local-fixture",
                   desktop_http=SimpleNamespace(request=upstream_request), http=Mock())
        self.app = app
        app.router.add_get("/api/sources", desktop_status)
        app.router.add_route("*", "/{tail:.*}", proxy)
        self.client = TestClient(TestServer(app), headers={
            "Host": "preview.test", "Origin": "https://preview.test", "Remote-User": "esben",
            "X-Forwarded-Proto": "https", "X-Muninn-Client": "pwa", "Cookie": "local=fixture",
            "Authorization": "browser-supplied",
        })
        await self.client.start_server()
        self.addAsyncCleanup(self.client.close)

    async def test_paged_desktop_cursor_is_validated_and_only_exposed_on_json_routes(self):
        cases = (
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "42"}, "42"),
            ("/desktop/api/feeds/12", 200, {"X-Next-Offset": "1000000"}, "1000000"),
            ("/desktop/api/feeds/0012", 200, {"X-Next-Offset": "00042"}, "42"),
            ("/desktop/api/library", 200, {"X-Next-Offset": "2"}, "2"),
            ("/desktop/api/entries", 200, {"X-Next-Offset": "3"}, "3"),
            ("/desktop/api/feeds/latest", 200, {}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "9" * 5000}, None),
            ("/desktop/api/search", 200, {"X-Next-Offset": "2"}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Other": "private"}, None),
            ("/desktop/api/feeds", 200, {"X-Next-Offset": "1"}, "1"),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "0"}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "1000001"}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "1x"}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "42\t"}, "42"),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "\t42 "}, "42"),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "42" + chr(92)}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "42t"}, None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "0" * 5000 + "1"}, None),
            ("/desktop/api/feeds/latest", 200, CIMultiDict([("X-Next-Offset", "1"), ("X-Next-Offset", "2")]), None),
            ("/desktop/api/feeds/latest", 200, {"X-Next-Offset": "2", "Connection": "X-Next-Offset"}, None),
            ("/desktop/thumb/abcdefghijk", 200, {"Content-Type": "image/jpeg", "X-Next-Offset": "2"}, None),
            ("/desktop/api/feeds/latest", 503, {"X-Next-Offset": "2"}, None),
        )
        for path, status, headers, expected in cases:
            with self.subTest(path=path, status=status, headers=dict(headers)):
                self.status = status
                self.headers = CIMultiDict(headers)
                if "/thumb/" not in path:
                    self.headers.setdefault("Content-Type", "application/json")
                self.chunks = [self.IMAGE_SIGNATURES["image/jpeg"] if "/thumb/" in path else b"{}"]
                request = (self.client.post(path, json={"query": "fixture"}) if path == "/desktop/api/search"
                           else self.client.get(path))
                async with request as response:
                    expected_body = (DESKTOP_UNAVAILABLE.encode() if status == 503 else
                                     self.IMAGE_SIGNATURES["image/jpeg"] if "/thumb/" in path else b"{}")
                    self.assertEqual(response.status, 503 if status == 503 else 200)
                    self.assertEqual(await response.read(), expected_body)
                    cursors = response.headers.getall("X-Next-Offset", [])
                    self.assertEqual(cursors, [expected] if expected is not None else [])
                    if path == "/desktop/api/feeds/latest" and headers == {"X-Other": "private"}:
                        self.assertNotIn("X-Other", response.headers)

    async def test_desktop_adapter_headers_on_the_wire(self):
        calls = []

        async def upstream(request):
            # Keep the authorization value out of assertions that print values.
            authorized = request.headers.getall("Authorization", []) == ["Bearer " + self.fixture]
            headers = sorted((name.lower(), value) for name, value in request.headers.items()
                             if name.lower() != "authorization")
            calls.append((request.method, request.path, authorized, headers, await request.read()))
            return web.json_response({"ok": True})

        async with TestServer(self.fake_adapter(upstream)) as server, desktop_client_session() as session:
            async with session.get(server.make_url("/api/video/abcdefghijk")) as response:
                self.assertEqual(response.status, 404)
            with patch.dict(self.app, desktop_url=str(server.make_url("/")), desktop_http=session):
                browser_headers = {"Accept": "application/json, */*;q=0.1", "Referer": "https://preview.test/app/",
                                   "X-Forwarded-For": "192.0.2.1", "X-Forwarded-Host": "preview.test",
                                   "User-Agent": "browser-fixture", "Accept-Encoding": "gzip",
                                   "Sec-Fetch-Site": "same-origin", "Content-Type": "application/json; charset=utf-8"}
                search = b'{"query":"fixture","category":"videos"}'
                for method, path, body in (("GET", "/api/library", None), ("POST", "/api/search", search)):
                    async with self.client.request(method, "/desktop" + path, headers=browser_headers,
                                                   data=body) as response:
                        self.assertEqual(response.status, 200)
                        self.assertEqual(await response.json(), {"ok": True})

            common = [("host", server.make_url("/").raw_authority),
                      ("accept", browser_headers["Accept"]), ("accept-encoding", "identity")]
            post = common + [("content-type", browser_headers["Content-Type"]), ("content-length", str(len(search)))]
            self.assertEqual(calls, [("GET", "/api/library", True, sorted(common), b""),
                                     ("POST", "/api/search", True, sorted(post), search)])

    async def test_exact_method_path_allowlist_before_bearer_is_attached(self):
        allowed = [("GET", "/api/library"), ("GET", "/api/entries"), ("GET", "/api/feeds"),
                   ("GET", "/api/feeds/latest"), ("GET", "/api/feeds/12?limit=2"), ("POST", "/api/search"),
                   ("GET", "/thumb/abcdefghijk"), ("GET", "/thumb/tt_7668090902816017671")]
        for method, path in allowed:
            with self.subTest(method=method, path=path):
                thumbnail = path.startswith("/thumb/")
                self.headers = {"Content-Type": "image/jpeg" if thumbnail else "application/json"}
                self.chunks = [self.IMAGE_SIGNATURES["image/jpeg"] if thumbnail else b'{"ok":true}']
                async with self.client.request(method, "/desktop" + path) as response:
                    self.assertEqual(response.status, 200)
                    await response.read()
        self.assertEqual([(method, url) for method, url, _ in self.calls],
                         [(method, URL("https://desktop.test" + path)) for method, path in allowed])
        self.calls.clear()
        denied = [("GET", "/api/feeds/12/items"), ("GET", "/api/feeds/latest/"), ("GET", "/api/feeds/x"),
                  ("GET", "/api/feedstuff"), ("HEAD", "/api/library"), ("GET", "/api/search"),
                  ("POST", "/api/search/extra"), ("GET", "/api/ingest/playback"),
                  ("GET", "/api/video/abcdefghijk"), ("GET", "/api/video/tt_7668090902816017671"),
                  ("GET", "/api/video/short"), ("GET", "/api/video/abcdefghijk.x"),
                  ("GET", "/api/watch/abcdefghijk/extra"), ("GET", "/api/watch/abcdefghijk/"),
                  ("POST", "/api/watch/abcdefghijk/playlist.m3u8"),
                  ("POST", "/api/watch/abcdefghijk/seg/init.mp4"), ("HEAD", "/api/watch/abcdefghijk"),
                  ("GET", "/api/watch/abcdefghijk/seg/..%2Finvalid"),
                  ("GET", "/api/watch/abcdefghijk/seg/index.m3u8"),
                  ("GET", "/api/watch/abcdefghijk/seg/seg_.m4s"), ("GET", "/api/watch/tt_123"),
                  ("GET", "/media/foo..bar"), ("POST", "/media/abcdefghijk.720"),
                  ("HEAD", "/thumb/abcdefghijk"), ("GET", "/discover/thumb/abcdefghijk"),
                  ("GET", "/api/watch/abcdefghijk"), ("POST", "/api/watch/tt_7668090902816017671"),
                  ("GET", "/api/watch/abcdefghijk/playlist.m3u8?job=s31.1"),
                  ("GET", "/api/watch/abcdefghijk/seg/init.mp4?job=s31.1"),
                  ("GET", "/api/watch/abcdefghijk/seg/seg_00000.m4s?job=s31.1"),
                  ("GET", "/media/abcdefghijk.720"), ("HEAD", "/media/abcdefghijk.720"),
                  ("POST", "/api/ingest/playback"), ("GET", "/api%2Flibrary"),
                  ("POST", "/api/entries"), ("GET", "/thumb/abcdefghijk/extra")]
        for method, path in denied:
            with self.subTest(method=method, path=path):
                async with self.client.request(method, URL("/desktop" + path, encoded=True)) as response:
                    self.assertEqual(response.status, 404)
                    self.assert_security_headers(response, thumbnail=path.startswith("/thumb/"))
        self.assertEqual(self.calls, [])

    async def test_desktop_query_is_allowlisted_per_route(self):
        cases = (
            ("GET", "/api/library", "limit=10&offset=2&kind=home&unknown=drop", "limit=10&offset=2"),
            ("GET", "/api/entries", "state=complete&offset=3&kind=home", "state=complete&offset=3"),
            ("GET", "/api/feeds", "kind=home&limit=25&offset=4&state=complete", "kind=home&limit=25&offset=4"),
            ("GET", "/api/feeds/latest", "kind=subscriptions&offset=5&unknown=drop", "kind=subscriptions&offset=5"),
            ("GET", "/api/feeds/12", "kind=home&limit=6&offset=1", "limit=6&offset=1"),
            ("POST", "/api/search", "limit=10&kind=home", ""),
            ("GET", "/thumb/abcdefghijk", "limit=10&cache=drop", ""),
        )
        for method, path, incoming, forwarded in cases:
            with self.subTest(path=path):
                thumbnail = path.startswith("/thumb/")
                self.headers = {"Content-Type": "image/jpeg" if thumbnail else "application/json"}
                self.chunks = [self.IMAGE_SIGNATURES["image/jpeg"] if thumbnail else b'{"ok":true}']
                async with self.client.request(method, f"/desktop{path}?{incoming}") as response:
                    self.assertEqual(response.status, 200)
                    await response.read()
        self.assertEqual([(method, url.path, url.raw_query_string) for method, url, _ in self.calls],
                         [(method, path, forwarded) for method, path, _, forwarded in cases])

    async def test_desktop_query_rejects_credentials_before_upstream(self):
        for method, path in (("GET", "/api/feeds"), ("POST", "/api/search"), ("GET", "/thumb/abcdefghijk")):
            for name in ("token", "ACCESS_TOKEN", "%74oken", "%2574oken", "to%09ken", "key", "auth", "api-key",
                         "Authorization", "client_secret", "accessToken", "X-Amz-Signature"):
                with self.subTest(path=path, name=name):
                    url = URL(f"/desktop{path}?limit=2&{name}=fixture", encoded=True)
                    async with self.client.request(method, url) as response:
                        self.assertEqual(response.status, 400)
                        self.assertEqual(await response.text(), "Credential query parameters are not allowed")
                        self.assert_security_headers(response, thumbnail=path.startswith("/thumb/"))
        self.assertEqual(self.calls, [])

    async def test_desktop_query_rejects_ambiguous_or_free_form_filters(self):
        for query in ("kind=home&kind=search", "limit=fixture", "kind=home%26token%3Dfixture", "offset=-1"):
            async with self.client.get("/desktop/api/feeds?" + query) as response:
                self.assertEqual(response.status, 400)
                self.assertEqual(await response.text(), "Invalid desktop query parameter")
                self.assert_security_headers(response)
        self.assertEqual(self.calls, [])

    def assert_security_headers(self, response, *, thumbnail=False):
        self.assertEqual(response.headers["Cache-Control"], "private, no-store" if thumbnail else "no-store")
        self.assertEqual(response.headers["X-Content-Type-Options"], "nosniff")
        self.assertEqual(response.headers["Cross-Origin-Resource-Policy"], "same-origin")
        self.assertEqual(response.headers["Content-Security-Policy"], "default-src 'none'; sandbox")

    async def assert_unsafe_response(self, path, *, thumbnail=False):
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 502)
            self.assertEqual(await response.text(), DESKTOP_UNSAFE_RESPONSE)
            self.assert_security_headers(response, thumbnail=thumbnail)

    async def test_json_rejects_native_markers_before_sending_bytes(self):
        for chunks in (
            [b'{"url":"/h/ab', b'12/index.m3u8"}'],
            [b'{"url":"/s/AB12/seg.ts"}'],
            [b'{"url":"https://h/play?token=fixture"}'],
            [b'{"description":"Open /play?token=fixture"}'],
            [b'{"text":"Bea', b'rer fixture"}'],
            [rb'{"url":"\/s\/ab12\u002Findex.m3u8"}'],
            [b'{"url":"%2Fh%2FAB12%2Findex.m3u8"}'],
        ):
            self.chunks = chunks
            await self.assert_unsafe_response("/desktop/api/entries")

    async def test_json_rejects_browser_normalized_native_paths_and_queries_before_projection(self):
        for reference in ("/h/a\tb12/index.m3u8", "/\rs/ab12\n/seg.ts", "/%09h/ab12/index.m3u8",
                          "/play?to\r\nken=fixture", "/play?to%09ken=fixture", "/play?token=fixture"):
            for metadata in ({"title": reference}, {reference: "value"}, {"url": reference},
                             {"thumbnail": {"nested": [reference]}}):
                self.chunks = [json.dumps({"items": [{"metadata": metadata}]}).encode()]
                await self.assert_unsafe_response("/desktop/api/feeds/latest")
        self.chunks = [json.dumps({"url": "clip.m3u8?token=fixture"}).encode()]
        await self.assert_unsafe_response("/desktop/api/feeds/latest")

    async def test_json_rejects_the_configured_bearer_without_a_url_marker(self):
        for representation in (self.fixture, quote(self.fixture, safe=""), quote(self.fixture, safe="").lower(),
                               self.fixture.replace("/", r"\/")):
            body = ('{"description":"' + representation + '"}').encode("ascii")
            self.chunks = [body[:22], body[22:]]
            await self.assert_unsafe_response("/desktop/api/feeds/12")
        self.status = 404
        await self.assert_unsafe_response("/desktop/api/feeds/12")

    async def test_json_strips_range_and_validators_and_rejects_partial_responses(self):
        headers = {"Range": "bytes=0-4", "If-Range": '"edition"', "If-None-Match": '"edition"',
                   "If-Modified-Since": "Wed, 01 Jan 2025 00:00:00 GMT", "Accept": "application/json"}
        async with self.client.get("/desktop/api/library", headers=headers) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"ok": True})
        forwarded = CIMultiDict(self.calls[-1][2])
        for name in headers.keys() - {"Accept"}:
            self.assertNotIn(name, forwarded)
        self.assertEqual(forwarded["Accept"], headers["Accept"])
        for self.status in (206, 416):
            self.headers["Content-Range"] = "bytes 0-4/10" if self.status == 206 else "bytes */10"
            await self.assert_unsafe_response("/desktop/api/library")

    async def test_response_mime_must_match_the_route(self):
        for thumbnail, path in ((False, "/desktop/api/library"), (True, "/desktop/thumb/abcdefghijk")):
            other_route_mime = "application/json" if thumbnail else "image/jpeg"
            for mime in ("text/html", "text/plain", "image/svg+xml", "application/octet-stream",
                         "application/vnd.apple.mpegurl", "audio/x-mpegurl", "video/mp4", other_route_mime,
                         "application/json; bogus=foo", "application/json; charset=utf-8, text/html", None):
                with self.subTest(path=path, mime=mime):
                    self.headers = {} if mime is None else {"Content-Type": mime}
                    await self.assert_unsafe_response(path, thumbnail=thumbnail)
        self.headers = CIMultiDict([("Content-Type", "application/json"), ("Content-Type", "text/html")])
        await self.assert_unsafe_response("/desktop/api/library")
        self.headers = {"Content-Type": "application/json", "Connection": "Content-Type"}
        await self.assert_unsafe_response("/desktop/api/library")

    async def test_mime_rejects_non_utf8_charset_and_image_parameters(self):
        self.headers = {"Content-Type": "application/json; charset=" + "a" * 64}
        await self.assert_unsafe_response("/desktop/api/library")
        self.headers = {"Content-Type": "image/jpeg; charset=utf-8"}
        await self.assert_unsafe_response("/desktop/thumb/abcdefghijk", thumbnail=True)

    async def test_text_body_size_and_encoding_fail_closed(self):
        path = "/desktop/api/feeds/12"
        body = b'{"title":"' + b"x" * (DESKTOP_BODY_LIMIT - len(b'{"title":""}')) + b'"}'
        split = DESKTOP_BODY_LIMIT // 2
        self.chunks = [body[:split], body[split:]]
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(len(await response.read()), DESKTOP_BODY_LIMIT)
        self.chunks.append(b" ")  # Still valid JSON, but now over the limit.
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 502)
            self.assertEqual(await response.text(), DESKTOP_UNSAFE_RESPONSE)
        self.headers["Content-Encoding"] = "gzip"
        self.chunks = [gzip.compress(b'{"url":"/h/ab12/playlist.m3u8"}')]
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 502)
            self.assertEqual(await response.text(), DESKTOP_UNSAFE_RESPONSE)

    async def test_malformed_desktop_json_returns_fixed_502(self):
        for body in (b'{"title":', b'{"count":NaN}', b'{"title":"\xff"}'):
            with self.subTest(body=body):
                self.chunks = [body]
                await self.assert_unsafe_response("/desktop/api/library")

    async def test_desktop_feed_scrubs_urls_from_display_fields_and_nested_metadata(self):
        link = "[link removed]"
        signed_title = "https://p16-sign.tiktokcdn.com/example.jpeg?x-signature=fixture&x-expires=42"
        signed_channel = "images.example.test/cover.jpg?size=120&X-Amz-Signature=fixture"
        references = ["YouTube.com/watch?v=abcdefghijk", "youtu.be/abcdefghijk",
                      "www.tiktok.com/@creator/video/123", "rr1.googlevideo.com/videoplayback",
                      "i.ytimg.com/vi/abcdefghijk/default.jpg", "yt3.ggpht.com/avatar",
                      "//cdn.example.test/art?size=100&Expires=42", "http://example.test/story"]
        references.extend(f"cdn.example.test/path?a=1&{name}=fixture" for name in (
            "sig", "signature", "expire", "Expires", "token", "key", "X-Amz-Credential", "policy", "%73ig",
        ))
        descriptions = ["See " + url + " for details" for url in references]
        urls_to_keep = ["images.example.test/cover.jpg?size=120", "/relative/path", "ordinary text"]
        ids = {"video_id": "abcdefghijk", "channel_id": "UCabcdefghijklmnopqrstuv",
               "id": "abcdefghijk.360"}
        feed = {"id": 12, "query": "From youtu.be/abcdefghijk to https://example.test/story", "items": [{
            **ids, "title": f"Clip at {signed_title} is live", "channel": f"Creator at {signed_channel}",
            "metadata": {"description": descriptions + urls_to_keep, "id": "youtu.be/opaque-id"},
        }]}
        self.chunks = [json.dumps(feed).encode()]
        async with self.client.get("/desktop/api/feeds/latest") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"id": 12, "query": f"From {link} to {link}", "items": [{
                **ids, "title": f"Clip at {link} is live", "channel": f"Creator at {link}",
                "thumbnail": "/desktop/thumb/abcdefghijk",
                "metadata": {"description": [f"See {link} for details"] * len(references) + urls_to_keep},
            }]})

    async def test_desktop_feed_drops_url_bearing_member_names_in_nested_objects(self):
        keep = {"[link removed]": "literal member name", "ordinary.name": "ordinary value"}
        hidden = {
            "artwork at https://i.ytimg.com/vi/abcdefghijk/default.jpg": "absolute",
            "youtu.be/abcdefghijk": "provider",
            "cdn.example.test/art?sig=fixture": "signed",
            "asset at /\n/[2001:db8::1]:8443/art?Signa\tture=fixture": "normalized",
        }
        feed = {"items": [{"metadata": {"references": [{**keep, **hidden}]}}]}
        self.chunks = [json.dumps(feed).encode()]
        async with self.client.get("/desktop/api/feeds/latest") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"items": [{"metadata": {"references": [keep]}}]})

    async def test_desktop_feed_scrubs_browser_normalized_references_from_text(self):
        feed = {"items": [{
            "title": "Clip at hT\tT\rP\nS:/\n/example.test/a now",
            "description": "Plain\ntext and //\t[2001:d\rb8::1]:8443/art?size=120&%73ig=fixture today",
            "metadata": {"related": [
                "Open https:example.test/clip now",
                "Open https:" + chr(92) * 2 + "example.test/clip now",
                "Line break\nyoutu.be/abcdefghijk here",
                "Keep //[2001:db8::2]/art?size=120 and ordinary\ttext",
                "Two: https://example.test/one and /\t/[::ffff:192.0.2.1]?policy=fixture",
                "Also //viewer@[2001:db8::1]:443/art?Expires=42 today",
            ]},
        }]}
        self.chunks = [json.dumps(feed).encode()]
        async with self.client.get("/desktop/api/feeds/latest") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"items": [{
                "title": "Clip at [link removed] now",
                "description": "Plain\ntext and [link removed] today",
                "metadata": {"related": [
                    "Open [link removed] now",
                    "Open [link removed] now",
                    "Line break\n[link removed] here",
                    "Keep //[2001:db8::2]/art?size=120 and ordinary\ttext",
                    "Two: [link removed] and [link removed]",
                    "Also [link removed] today",
                ]},
            }]})

    async def test_desktop_feed_scrubs_signed_relative_reference_names_and_values(self):
        references = ("/art/cover?sig=fixture", "../cover?size=120&%73ignature=fixture",
                      "cover.jpg?Expires=42#fragment", "?X-Amz-Credential=fixture",
                      "/cover?size=120&Poli\tcy=fixture", "/art?x-signature=fixture",
                      "art/cover?hdnea=fixture", "../cover?hdnts=fixture",
                      "cdn.example.test/art?hdnea=fixture", "cdn.example.test/art?hdnts=fixture")
        keep = ("/art/cover?size=120", "cover.jpg?size=120#fragment", "/cover#fragment?sig=example",
                "art/cover?hdneax=fixture", "../cover?xhdnts=fixture")
        self.chunks = [json.dumps({"metadata": {
            "text": [f"See {reference} today" for reference in references] + list(keep),
            "members": {**dict.fromkeys(references + keep, "fixture"),
                        "relative-value": "../cover?hdnea=fixture",
                        "scheme-less-value": "cdn.example.test/art?hdnts=fixture"},
        }}).encode()]
        async with self.client.get("/desktop/api/feeds/latest") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"metadata": {
                "text": ["See [link removed] today"] * len(references) + list(keep),
                "members": {**dict.fromkeys(keep, "fixture"),
                            "relative-value": "[link removed]",
                            "scheme-less-value": "[link removed]"},
            }})

    async def test_desktop_feed_scrubs_canonical_provider_names_and_values(self):
        references = ("//%79outube.com/watch?v=abcdefghijk", "YOUTUBE。COM/watch?v=abcdefghijk",
                      "//viewer@ｉ．ｙｔｉｍｇ．ｃｏｍ./art", "//%E2%80%8Byoutu.be/abcdefghijk",
                      "i%2Eytimg%2ecom/art", "//yout\rube｡com:/watch?v=abcdefghijk")
        keep = ("//notyoutube.com/art", "//youtube.com.example.org/art", "//other.com/artwork")
        self.chunks = [json.dumps({"metadata": {
            "text": [f"See {reference} today" for reference in references] + list(keep),
            "members": dict.fromkeys(references + keep, "fixture"),
        }}, ensure_ascii=False).encode()]
        async with self.client.get("/desktop/api/feeds/latest") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"metadata": {
                "text": ["See [link removed] today"] * len(references) + list(keep),
                "members": dict.fromkeys(keep, "fixture"),
            }})

    async def test_desktop_feed_validates_id_fields_by_format(self):
        signed_url = "https://p16-sign.tiktokcdn.com/example.jpeg?sig=fixture"
        valid = {"video_id": "tt_1234567890123456789", "channel_id": "@creator.name_1-2",
                 "entry_id": "abcdefghijk.720", "snapshot_id": "0012", "feed_id": 34,
                 "row_id": "12345678901234567890", "cached": {"id": "tt_1234567890123456789.audio"}}
        items = [valid, {"title": "Clip", "channel_id": signed_url, "video_id": "UCabcdefghijklmnopqrstuv",
                         "id": signed_url, "row_id": "abcdefghijk", "feed_id": "１２", "snapshot_id": False,
                         "other_id": {"title": signed_url}, "group_id": [12], "owner_id": 10**20,
                         "entry_id": "abcdefghijk.example"},
                 {"channel_id": "abcdefghijk", "video_id": 12345678901}]
        for path, body, expected in (
            ("/desktop/api/feeds/latest", {"id": "0012", "items": items},
             {"id": "0012", "items": [valid, {"title": "Clip"}, {}]}),
            ("/desktop/api/feeds/12", {"id": "abcdefghijk", "items": []}, {"items": []}),
            ("/desktop/api/feeds", [{"id": "0012"}, {"id": "abcdefghijk.360"}], [{"id": "0012"}, {}]),
        ):
            with self.subTest(path=path):
                self.chunks = [json.dumps(body).encode()]
                async with self.client.get(path) as response:
                    self.assertEqual(response.status, 200)
                    self.assertEqual(await response.json(), expected)

    async def test_desktop_library_preserves_only_matching_saved_link_ids(self):
        saved = {"id": "link:abcdefghijk", "video_id": "abcdefghijk", "state": "link"}
        self.chunks = [json.dumps([saved, {**saved, "id": "link:lmnopqrstuv"},
                                 {**saved, "id": "link:youtube.com?v=abc"}]).encode()]
        async with self.client.get("/desktop/api/library") as response:
            self.assertEqual(response.status, 200)
            item = {"video_id": "abcdefghijk", "state": "link", "thumbnail": "/desktop/thumb/abcdefghijk"}
            self.assertEqual(await response.json(), [{**item, "id": saved["id"]}, item, item])

    async def test_desktop_feed_scrubs_authorities_without_paths_from_title_and_channel(self):
        references = ("//cdn.example.com?sig=abc", "cdn.example.com?Expires=1&Signature=x", "youtube.com?v=abc",
                      "//host?sig=abc", "www.cdn.example.unlisted?Policy=x", "youtu.be#frag", "youtube.com",
                      "//ytimg.com", "cdn.example.unlisted:8443?X-Amz-Signature=x#frag", "cdn.example.com?token=fixture")
        unsigned = ("//host?x=1", "cdn.example.com?size=120", "cdn.example.com#frag", "cdn.example.com", "notyoutube.com")
        items = [{"title": f"Clip at {url}", "channel": f"Creator at {url} today"} for url in references + unsigned]
        self.chunks = [json.dumps({"items": items}).encode()]
        async with self.client.get("/desktop/api/feeds/latest") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"items": [
                {"title": "Clip at [link removed]", "channel": "Creator at [link removed] today"},
            ] * len(references) + items[len(references):]})

    async def test_desktop_feed_projects_nested_provider_urls_to_gateway_thumbnails(self):
        cover = "https://p16-sign.tiktokcdn.com/example.jpeg?x-signature=fixture&x-expires=42"
        youtube_thumb = "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg"
        source = "https://www.tiktok.com/foryou"
        tiktok_id = "tt_7668090902816017671"
        youtube_id = "abcdefghijk"
        unsupported_ids = ("short-id", "abcdefghij!", "tt_12345678")
        feed = {"id": 12, "captured_at": 1234, "count": 2 + len(unsupported_ids), "source_url": source, "items": [
            {"video_id": tiktok_id, "title": "TikTok clip", "channel": "Creator", "thumbnail": cover,
             "thumb_url": "/thumb/" + tiktok_id, "metadata": [{"cover": cover, "cover_url": cover}]},
            {"video_id": youtube_id, "title": "YouTube clip", "thumbnail": youtube_thumb,
             "creator": {"thumb": youtube_thumb, "avatar": youtube_thumb, "url": youtube_thumb,
                         "links": [{"url": "/relative"}, {"url": "\tHtT\nPs:" + youtube_thumb[6:]},
                                   {"url": "//i.ytimg.com/vi/abcdefghijk/hqdefault.jpg"}]}},
        ] + [{"video_id": ident, "thumbnail": cover} for ident in unsupported_ids]}
        # Short TikTok IDs can remain metadata, but never get artwork.
        expected = {"id": 12, "captured_at": 1234, "count": feed["count"], "items": [
            {"video_id": tiktok_id, "title": "TikTok clip", "channel": "Creator", "metadata": [{}]},
            {"video_id": youtube_id, "title": "YouTube clip", "thumbnail": "/desktop/thumb/" + youtube_id,
             "creator": {"links": [{"url": "/relative"}, {}, {}]}},
        ] + [{}, {}, {"video_id": "tt_12345678"}]}
        listed_feed = {key: value for key, value in feed.items() if key != "items"}
        expected_listing = [{key: value for key, value in expected.items() if key != "items"}]
        for path, upstream_body, projected in (
            ("/desktop/api/feeds", [listed_feed], expected_listing),
            ("/desktop/api/feeds/latest", feed, expected),
            ("/desktop/api/feeds/12", feed, expected),
            ("/desktop/api/library", feed["items"], expected["items"]),
            ("/desktop/api/entries", feed["items"], expected["items"]),
        ):
            with self.subTest(path=path):
                self.chunks = [json.dumps(upstream_body).encode()]
                async with self.client.get(path) as response:
                    self.assertEqual(response.status, 200)
                    self.assertEqual(await response.json(), projected)
                    self.assertEqual(response.headers["Content-Length"], str(len(await response.read())))
                    for url in (cover, youtube_thumb, source):
                        self.assertNotIn(url, await response.text())

    async def test_desktop_search_projects_video_ids_without_rewriting_channels(self):
        self.chunks = [b'{"items":[{"id":"abcdefghijk","kind":"video","title":"Video"},'
                       b'{"id":"UCabcdefghijklmnopqrstuv","kind":"channel","title":"Creator"},'
                       b'{"id":"tt_7668090902816017671","kind":"video","title":"TikTok"},'
                       b'{"id":"../unsafe","kind":"video","title":"Invalid ID"},'
                       b'{"id":"abcdefghijk","kind":"channel","title":"Invalid channel ID"},'
                       b'{"id":"@creator","kind":"channel","title":"Creator handle"}]}']
        async with self.client.post("/desktop/api/search", json={"query": "fixture", "category": "videos"}) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(await response.json(), {"items": [
                {"id": "abcdefghijk", "kind": "video", "title": "Video", "thumbnail": "/desktop/thumb/abcdefghijk"},
                {"id": "UCabcdefghijklmnopqrstuv", "kind": "channel", "title": "Creator"},
                {"id": "tt_7668090902816017671", "kind": "video", "title": "TikTok"},
                {"kind": "video", "title": "Invalid ID"},
                {"kind": "channel", "title": "Invalid channel ID"},
                {"id": "@creator", "kind": "channel", "title": "Creator handle"},
            ]})

    async def test_token_free_metadata_is_forwarded_unchanged_with_correct_framing(self):
        for path, mime, body in (
            ("/api/library", "application/json", b'{"id":"abcdefghijk"}'),
            ("/api/feeds/12", "Application/JSON; Charset=UTF-8", b'{"entries":[]}'),
        ):
            self.headers = {"Content-Type": mime, "Content-Length": "999", "Cache-Control": "public"}
            self.chunks = [body]
            async with self.client.get("/desktop" + path) as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.headers["Content-Type"], "application/json; charset=utf-8")
                self.assert_security_headers(response)
                self.assertEqual(response.headers["Content-Length"], str(len(body)))
                self.assertEqual(await response.read(), body)

    async def test_response_headers_are_allowlisted_and_security_headers_are_on_the_wire(self):
        blocked = {"Access-Control-Allow-Origin": "*", "Access-Control-Allow-Credentials": "true",
                   "Clear-Site-Data": '"*"', "Refresh": "0;url=https://other.test", "Set-Cookie": "x=y",
                   "Location": "https://other.test", "WWW-Authenticate": "Basic", "Link": "<https://other.test>",
                   "Content-Disposition": "attachment", "Server": "upstream-server", "X-Custom": "drop",
                   "Expires": "Thu, 01 Jan 2037 00:00:00 GMT", "Pragma": "cache", "ETag": '"drop"',
                   "Last-Modified": "Wed, 01 Jan 2025 00:00:00 GMT", "Accept-Ranges": "bytes"}
        self.headers = {**blocked, "Content-Type": "application/json", "Connection": "ETag",
                        "Cache-Control": "public, max-age=3600", "Content-Security-Policy": "default-src *",
                        "X-Content-Type-Options": "upstream", "Cross-Origin-Resource-Policy": "cross-origin"}
        async with self.client.get("/desktop/api/library") as response:
            self.assertEqual(response.status, 200)
            for header in (blocked.keys() - {"Server"}) | {"ETag", "Connection"}:
                self.assertNotIn(header, response.headers)
            self.assertNotEqual(response.headers.get("Server"), "upstream-server")
            self.assert_security_headers(response)

    async def test_thumbnails_keep_binary_bytes_but_not_upstream_cache_headers(self):
        for mime, signature in self.IMAGE_SIGNATURES.items():
            body = signature + b"\x00/h/ab12/\xff" + b"\x00" * DESKTOP_BODY_LIMIT
            self.chunks = [body[:2], body[2:]]
            self.headers = {"Content-Type": mime.upper(), "Content-Length": "2",
                            "ETag": '"edition"', "Last-Modified": "Wed, 01 Jan 2025 00:00:00 GMT",
                            "Expires": "Thu, 01 Jan 2037 00:00:00 GMT", "Pragma": "cache",
                            "Cache-Control": "public, max-age=60", "Refresh": "0"}
            async with self.client.get("/desktop/thumb/abcdefghijk") as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.headers["Content-Type"], mime)
                self.assertEqual(response.headers["Content-Length"], str(len(body)))
                self.assertEqual(await response.read(), body)
                self.assert_security_headers(response, thumbnail=True)
                for key in self.headers.keys() - {"Content-Type", "Content-Length", "Cache-Control"}:
                    self.assertNotIn(key, response.headers)
                self.assertEqual(self.calls[-1][1].path, "/thumb/abcdefghijk")

    async def test_thumbnail_rejects_configured_bearer_across_chunks_before_sending_bytes(self):
        bearer = self.fixture.encode("ascii")
        # A complete one-pixel GIF, so the extra bytes follow its trailer.
        gif = bytes.fromhex("47494638396101000100800000000000ffffff2c00000000010001000002024401003b")
        for mime, signature in self.IMAGE_SIGNATURES.items():
            with self.subTest(mime=mime):
                self.headers = {"Content-Type": mime}
                image = gif if mime == "image/gif" else signature + b"image bytes"
                self.chunks = [image + bearer[:8], bearer[8:]]
                await self.assert_unsafe_response("/desktop/thumb/abcdefghijk", thumbnail=True)

    async def test_thumbnail_non_success_returns_fixed_error_without_reading_upstream(self):
        self.headers = {"Content-Type": "image/jpeg", "Location": "https://example.test/elsewhere"}
        self.read_gate = asyncio.Event()  # A body read would block.
        for self.status in (302, 304, 401, 404, 416, 500, 503):
            with self.subTest(status=self.status):
                async with asyncio.timeout(2), self.client.get("/desktop/thumb/abcdefghijk") as response:
                    self.assertEqual(response.status, 502)
                    self.assertEqual(await response.text(), DESKTOP_UNAVAILABLE)
                    self.assertNotIn("Location", response.headers)
                    self.assert_security_headers(response, thumbnail=True)

    async def test_thumbnail_rejects_mislabeled_bodies_and_mismatched_signatures(self):
        for mime, signature in self.IMAGE_SIGNATURES.items():
            self.headers = {"Content-Type": mime}
            other_mime = "image/png" if mime == "image/jpeg" else "image/jpeg"
            for body in (b"", b'{"error":"fixture"}', signature[:-1], self.IMAGE_SIGNATURES[other_mime]):
                with self.subTest(mime=mime, body=body):
                    self.chunks = [body]
                    await self.assert_unsafe_response("/desktop/thumb/abcdefghijk", thumbnail=True)

    async def test_thumbnail_bounds_total_body_without_trusting_content_length(self):
        path = "/desktop/thumb/abcdefghijk"
        self.headers = {"Content-Type": "image/gif"}
        signature = b"GIF87a"
        body = signature + b"\x00" * (DESKTOP_THUMBNAIL_LIMIT - len(signature))
        self.chunks = [body[:65536], body[65536:]]
        async with self.client.get(path) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(response.headers["Content-Length"], str(DESKTOP_THUMBNAIL_LIMIT))
            self.assertEqual(await response.read(), body)
        self.chunks.append(b"x")
        await self.assert_unsafe_response(path, thumbnail=True)

    async def test_thumbnail_rejects_partial_and_encoded_responses(self):
        path = "/desktop/thumb/abcdefghijk"
        self.headers = {"Content-Type": "image/jpeg", "Content-Range": "bytes 0-2/10"}
        self.chunks = [self.IMAGE_SIGNATURES["image/jpeg"]]
        self.status = 206
        await self.assert_unsafe_response(path, thumbnail=True)
        self.status = 200
        self.headers = {"Content-Type": "image/jpeg", "Content-Encoding": "gzip"}
        self.chunks = [gzip.compress(self.IMAGE_SIGNATURES["image/jpeg"])]
        await self.assert_unsafe_response(path, thumbnail=True)

    async def test_sources_reports_connectivity_without_playback_capabilities(self):
        @contextlib.asynccontextmanager
        async def upstream_get(url, *, headers, allow_redirects, timeout):
            self.assertEqual(url, URL("https://desktop.test/api/library"))
            self.assertTrue(headers.get("Authorization") == "Bearer " + self.fixture)
            self.assertFalse(allow_redirects)
            yield SimpleNamespace(status=self.status, content=SimpleNamespace(read=AsyncMock(return_value=b"{}")))

        self.app["desktop_http"].get = upstream_get
        for self.status, state in ((200, "available"), (401, "auth-failure"), (503, "unreachable")):
            async with self.client.get("/api/sources") as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(await response.json(), {"source": "desktop", "status": state})
                self.assert_security_headers(response)

    async def test_unprefixed_playback_still_uses_local_core_without_a_browser_session(self):
        calls = []

        @contextlib.asynccontextmanager
        async def local_request(method, url, *, headers, allow_redirects, **kwargs):
            calls.append((method, url))
            self.assertFalse(allow_redirects)
            self.assertNotIn("Authorization", headers)
            self.assertNotIn("Cookie", headers)
            self.assertIn("X-Muninn-Gateway-Auth", headers)

            async def iter_chunked(size):
                yield b"local"

            yield SimpleNamespace(status=200, headers=CIMultiDict(),
                                  content=SimpleNamespace(iter_chunked=iter_chunked))

        self.app["http"].request = local_request
        # Only the loopback Core receives internal gateway auth, even when
        # the video ID came from a desktop metadata response.
        paths = (("GET", "/api/watch/abcdefghijk"), ("POST", "/api/watch/abcdefghijk"),
                 ("GET", "/api/watch/abcdefghijk/playlist.m3u8"), ("GET", "/media/abcdefghijk.720"),
                 ("POST", "/api/ingest/playback"))
        with patch("gateway.authenticated", new_callable=AsyncMock) as session_check:
            for method, path in paths:
                async with self.client.request(method, path) as response:
                    self.assertEqual(response.status, 200)
                    self.assertEqual(await response.read(), b"local")
            session_check.assert_not_awaited()
        self.assertEqual(calls, [(method, "http://127.0.0.1:47872" + path) for method, path in paths])
        self.assertEqual(self.calls, [])

    async def test_deadline_before_headers_returns_504(self):
        self.read_gate = asyncio.Event()
        with patch("gateway.DESKTOP_JSON_DEADLINE", 0.05):
            async with asyncio.timeout(2), self.client.get("/desktop/api/library") as response:
                self.assertEqual(response.status, 504)
                self.assertEqual(await response.text(), "Desktop source timed out")
                self.assert_security_headers(response)

    async def test_thumbnail_deadline_returns_504_before_preparing_on_stalled_upstream_read(self):
        self.headers = {"Content-Type": "image/jpeg"}
        self.read_gate = asyncio.Event()
        transport = Mock()
        request = make_mocked_request("GET", "/desktop/thumb/abcdefghijk", app=self.app, transport=transport)
        request.read = AsyncMock(return_value=b"")
        response = Mock(prepared=True, prepare=AsyncMock(), write=AsyncMock(), write_eof=AsyncMock())
        with (patch("gateway.web.StreamResponse", return_value=response),
              patch("gateway.DESKTOP_THUMBNAIL_DEADLINE", 0.05)):
            with self.assertRaises(web.HTTPGatewayTimeout) as error:
                await asyncio.wait_for(proxy(request), 2)
        self.assertEqual(error.exception.text, "Desktop source timed out")
        response.prepare.assert_not_awaited()
        response.write.assert_not_awaited()
        response.write_eof.assert_not_awaited()
        transport.abort.assert_not_called()

    async def test_deadline_aborts_transport_on_stalled_downstream_writes(self):
        for thumbnail in (False, True):
            path = "/desktop/thumb/abcdefghijk" if thumbnail else "/desktop/api/library"
            self.headers = {"Content-Type": "image/jpeg" if thumbnail else "application/json"}
            self.chunks = [self.IMAGE_SIGNATURES["image/jpeg"] if thumbnail else b'{"ok":true}']
            transport = Mock()
            request = make_mocked_request("GET", path, app=self.app, transport=transport)

            async def stall(_chunk):
                await asyncio.Event().wait()

            response = Mock(prepared=False, prepare=AsyncMock(), write=AsyncMock(side_effect=stall),
                            write_eof=AsyncMock())
            request.read = AsyncMock(return_value=b"")
            with (patch("gateway.web.StreamResponse", return_value=response),
                  patch("gateway.DESKTOP_JSON_DEADLINE", 0.05),
                  patch("gateway.DESKTOP_THUMBNAIL_DEADLINE", 0.05)):
                result = await asyncio.wait_for(proxy(request), 2)
            self.assertIs(result, response)
            response.prepare.assert_awaited_once_with(request)
            response.write.assert_awaited_once_with(self.chunks[0])
            response.write_eof.assert_not_awaited()
            transport.abort.assert_called_once_with()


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
            auto_decompress = True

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

        app = web.Application()
        app.update(http=Http(), auth_mode="token", authority="preview.test",
                   client_proxy=True, core_revision=b"test", covers=OrderedDict())
        app.router.add_get("/{tail:.*}", proxy)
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

    async def test_local_html_and_worker_keep_main_headers_without_auto_decompression(self):
        upstream_text = {
            "/app/": "<html><head></head><body>Library</body></html>",
            "/app/index.html": "<html><head></head><body>Library</body></html>",
            "/app/sw.js": 'const CACHE = "muninn-pwa-shell-v2"; const SHELL = [];',
        }

        async def handler(request):
            text = upstream_text[request.path]
            upstream = SimpleNamespace(status=200, text=AsyncMock(return_value=text), headers=CIMultiDict({
                "Content-Length": str(len(text)), "Content-Encoding": "gzip",
                "Content-Type": "text/javascript" if request.path.endswith(".js") else "text/html",
                "X-Core-Test": "preserved",
            }))
            return await proxy_response(request, upstream)

        app = web.Application()
        app.update(http=SimpleNamespace(auto_decompress=False), core_revision=b"test", client_proxy=True)
        app.router.add_get("/app/{tail:.*}", handler)
        # The fake advertises encoding without compressing its text so this test
        # can compare the main-compatible headers independently of decoding.
        async with TestClient(TestServer(app), auto_decompress=False) as client:
            for path, text in upstream_text.items():
                async with client.get(path) as response:
                    self.assertEqual(response.status, 200)
                    self.assertEqual(response.headers["Content-Encoding"], "gzip")
                    self.assertEqual(response.headers["X-Core-Test"], "preserved")
                    body = await response.read()
                    self.assertNotEqual(body, text.encode())
                    self.assertIn(b"/app/discovery.js", body)
                    self.assertEqual(response.headers["Content-Length"], str(len(body)))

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
