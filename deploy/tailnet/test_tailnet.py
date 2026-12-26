"""Run in the deployed image with the same browser policy as the server."""
from types import SimpleNamespace
import unittest

from aiohttp import web
from multidict import CIMultiDict

from tailnet import API, HLS, authorize
from tabs import Tabs, destination


class AccessTests(unittest.TestCase):
    host = "example.owner.ts.net:8444"
    owner = "owner@example.test"

    def check(self, headers, method="GET", path="/ui/"):
        request = SimpleNamespace(headers=CIMultiDict(headers), method=method, raw_path=path, path=path)
        authorize(request, self.host, self.owner)

    def test_owner(self):
        headers = [("Host", "localhost"), ("Tailscale-User-Login", self.owner)]
        self.check(headers)
        for invalid in [headers[:1], headers + [headers[1]], [("Host", "wrong"), headers[1]],
                        [headers[0], ("Tailscale-User-Login", "someone@example.test")],
                        [headers[0], ("Remote-User", "esben")]]:
            with self.assertRaises(web.HTTPForbidden):
                self.check(invalid)

    def test_writes(self):
        h = [("Host", self.host), ("Tailscale-User-Login", self.owner),
             ("Origin", "https://" + self.host), ("Authorization", "Bearer tailnet")]
        self.check(h, "POST")
        for bad in [h[:3], h[:2]+h[3:], h+[h[2]], h+[("Sec-Fetch-Site", "cross-site")]]:
            with self.assertRaises(web.HTTPForbidden):
                self.check(bad, "POST")
        with self.assertRaises(web.HTTPBadRequest):
            self.check(h, path="/api/settings/../import/media")

    def test_routes(self):
        for url in ("/api/import/media", "/api/ingest/tab", "/s/private/1/1", "/api/open"):
            self.assertFalse(API.fullmatch(url))
        self.assertTrue(API.fullmatch("/api/watch/jNQXAC9IVRw"))
        self.assertTrue(HLS.fullmatch("/h/tailnet/jNQXAC9IVRw.720/seg_00001.m4s"))
        self.assertFalse(HLS.fullmatch("/h/private/jNQXAC9IVRw.720/index.m3u8"))


class TabTests(unittest.TestCase):
    def test_urls(self):
        for invalid in ("http://example.test", "https://127.0.0.1/",
                        "https://www.youtube.com.example.test/", "file:///home"):
            with self.assertRaises(ValueError):
                destination(invalid)
        self.assertEqual(destination("cat & dog"), "https://www.youtube.com/results?search_query=cat+%26+dog")

    def test_navigation(self):
        t = Tabs()
        t.tabs[1] = {"id": 1}
        t.history[1] = ([], -1)
        t.record(1, "https://www.youtube.com/")
        t.record(1, "https://www.youtube.com/watch?v=jNQXAC9IVRw&foo=private")
        self.assertTrue(t.tabs[1]["can_back"])
        self.assertEqual(t.tabs[1]["face"], "watch")
        self.assertNotIn("private", t.tabs[1]["url"])


if __name__ == "__main__":
    unittest.main()
