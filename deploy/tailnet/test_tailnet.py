"""Run in the deployed image with the same browser policy as the server."""
from types import SimpleNamespace
import unittest
import time
from unittest.mock import AsyncMock, patch

from aiohttp import web
from multidict import CIMultiDict

from tailnet import API, HLS, asset_response, authorize
from signin import check_origin
from tabs import Tabs, HOME, feed_request, destination, matches, videos


class AccessTests(unittest.TestCase):
    host = "example.owner.ts.net:8444"
    owner = "owner@example.test"

    def check(self, headers, method="GET", path="/ui/"):
        request = SimpleNamespace(headers=CIMultiDict(headers), method=method, raw_path=path, path=path)
        authorize(request, self.host, self.owner)

    def test_static_compression(self):
        for method, accept, compressed in [
                ("GET", "br, gzip, deflate", True), ("GET", "GZip", True),
                ("GET", "gzip;q=0, identity", False), ("GET", "", False),
                ("HEAD", "gzip", False)]:
            req = SimpleNamespace(method=method, headers={"Accept-Encoding": accept})
            response = asset_response(req, b"test", {"Cache-Control": "private, no-store"})
            self.assertEqual(response.compression, compressed)
            self.assertEqual(response.headers["Vary"], "Accept-Encoding")
            self.assertEqual(response.headers["Cache-Control"], "private, no-store")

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

    def test_native_ingest_only(self):
        h = [("Host", self.host), ("Tailscale-User-Login", self.owner),
             ("X-Muninn-Client","shortcut"),("Content-Type","application/json")]
        self.check(h,"POST","/api/ingest")
        for bad in (h[:2],h[1:],h[:3],h+[("Sec-Fetch-Site","cross-site")],
                    h+[("Origin","https://other.invalid")]):
            with self.assertRaises(web.HTTPForbidden):
                self.check(bad,"POST","/api/ingest")
        with self.assertRaises(web.HTTPForbidden):
            self.check(h,"POST","/api/social/instagram/sync")

    def test_routes(self):
        for url in ("/api/import/media", "/api/ingest/tab", "/s/private/1/1", "/api/open"):
            self.assertFalse(API.fullmatch(url))
        self.assertTrue(API.fullmatch("/api/watch/jNQXAC9IVRw"))
        self.assertTrue(HLS.fullmatch("/h/tailnet/jNQXAC9IVRw.720/seg_00001.m4s"))
        self.assertFalse(HLS.fullmatch("/h/private/jNQXAC9IVRw.720/index.m3u8"))

    def test_signin_socket_requires_one_same_origin(self):
        req = SimpleNamespace(app={"host": self.host}, headers=CIMultiDict())
        with self.assertRaises(web.HTTPForbidden):
            check_origin(req)
        req.headers.add("Origin", "https://" + self.host)
        check_origin(req)
        req.headers.add("Origin", "https://example.test")
        with self.assertRaises(web.HTTPForbidden):
            check_origin(req)
        req.headers = CIMultiDict({"Origin":"https://" + self.host, "Sec-Fetch-Site":"cross-site"})
        with self.assertRaises(web.HTTPForbidden):
            check_origin(req)


class TabTests(unittest.TestCase):
    def test_dom_can_fill_a_missing_publication_age(self):
        first = {"video_id":"jNQXAC9IVRw","title":"First"}
        fallback = {**first,"title":"Other","published_text":"2 uger siden",
                    "channel":"Birds","creator_handle":"@birds"}
        items = videos([first,{"video_id":"aaaaaaaaaaa"},fallback],1)
        self.assertEqual(len(items),1)
        self.assertEqual(items[0]["published_text"],"2 uger siden")
        self.assertEqual(items[0]["title"],"First")
        self.assertEqual(items[0]["channel"],"Birds")
        self.assertEqual(items[0]["creator_handle"],"@birds")

    def test_scoped_capture_and_card_projection(self):
        tab = {"kind": "search", "query": "birds"}
        self.assertTrue(matches({"kind": "search", "query": "birds"}, tab))
        self.assertFalse(matches({"kind": "search", "query": "birds of prey"}, tab))
        self.assertFalse(matches({"kind": "related", "query": "birds"}, tab))
        item = {"video_id": "jNQXAC9IVRw", "title": "Title", "thumbnail": "https://example.test/a.jpg",
                "thumb_url": "https://example.test/b.jpg", "html": "<script>", "cookie": "private"}
        result = videos([item, item, {"video_id": "../bad"}])
        self.assertEqual(len(result), 1)
        self.assertEqual(result[0]["thumb_url"], "/thumb/jNQXAC9IVRw")
        self.assertNotIn("thumbnail", result[0])
        self.assertNotIn("html", result[0])
        self.assertNotIn("cookie", result[0])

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
        t.record(1, "https://www.youtube.com/@NASA/videos")
        self.assertEqual(t.tabs[1]["title"], "@NASA")


class BrowseTests(unittest.IsolatedAsyncioTestCase):
    async def test_localized_recommendations_require_matching_owner_duration_and_cover(self):
        t = Tabs()
        t.http = object()
        row = dict(video_id="aaaaaaaaaaa", title="144 mennesker", channel_id="local",
                   creator_handle="@Example_da", published_text="1 hour ago")
        original = dict(id="bbbbbbbbbbb", uploader_id="@Example", channel_id="original",
                        title="144 people", duration=1235, channel="Example")
        details = dict(id=row["video_id"], title=row["title"], uploader_id=row["creator_handle"],
                       channel_id="local", duration=1235, description="https://youtube.com/@Example")
        cover = bytes(range(192))*9
        for change in (dict(duration=1234),dict(uploader_id="@Example2"),{}):
            t.originals.clear()
            with patch("tabs.public_metadata", AsyncMock(side_effect=[[details],[dict(original,**change)]])), \
                    patch("tabs.cover_sample", AsyncMock(side_effect=[cover,cover[::-1]])):
                self.assertEqual((await t.prefer_originals([row]))[0]["video_id"],row["video_id"])
        t.originals.clear()
        with patch("tabs.public_metadata", AsyncMock(side_effect=[[details],[original]])) as lookup, \
                patch("tabs.cover_sample", AsyncMock(return_value=cover)):
            result = await t.prefer_originals([row,dict(video_id=original["id"])])
            self.assertEqual(len(result),1)
            self.assertEqual(result[0]["title"],"144 people")
            self.assertEqual(result[0]["thumb_url"],"/thumb/bbbbbbbbbbb")
            self.assertIsNone(result[0]["published_text"])
            await t.prefer_originals([row,dict(video_id="ccccccccccc",creator_handle="@Danish")])
            self.assertEqual(lookup.await_count,2)

    async def test_open_with_state_returns_playable_tab_in_one_call(self):
        t = Tabs()
        t.core = AsyncMock(return_value=[])
        home = await t.command("tab_new", {"url": HOME})
        self.assertIsInstance(home, int)
        r = await t.command("tab_new", {"url": HOME + "watch?v=jNQXAC9IVRw", "include_state": True})
        self.assertEqual(r["id"], r["state"]["active"])
        self.assertEqual(r["state"]["tabs"][-1]["face"], "watch")
        self.assertEqual(r["state"]["tabs"][-1]["video_id"], "jNQXAC9IVRw")

        self.assertTrue(all(call.args[0] == "/api/ingest/tab" for call in t.core.await_args_list))
        t.core.reset_mock()
        t.core.return_value = {"media": {"jNQXAC9IVRw": {"state": "queued"}}, "titles": {"jNQXAC9IVRw": "Title"}}
        state = await t.command("tabs_state", {})
        t.core.assert_awaited_once_with("/api/ingest/tab-media", ["jNQXAC9IVRw"])
        self.assertEqual(state["tabs"][-1]["media_cache"]["state"], "queued")
        self.assertEqual(state["tabs"][-1]["title"], "Title")
        t.next_badges = 0
        t.core.side_effect = TimeoutError
        self.assertEqual((await t.command("tabs_state", {}))["active"], r["id"])

    async def test_only_new_background_videos_prepare_once(self):
        t = Tabs()
        t.core = AsyncMock()
        home = await t.new(HOME)
        args = dict(id=home, video_id="jNQXAC9IVRw", background=True)
        video = await t.command("tab_open_video", args)
        self.assertNotEqual(video, home)
        self.assertEqual(await t.command("tab_open_video", args), video)
        self.assertEqual(t.active, home)
        t.core.assert_awaited_once_with("/api/ingest/prepare-watch", {"video_id": args["video_id"]})
        t.core.side_effect = TimeoutError
        another = await t.command("tab_open_video", dict(args, video_id="aaaaaaaaaaa"))
        self.assertEqual(t.tabs[another]["video_id"], "aaaaaaaaaaa")
        self.assertEqual(t.active, home)


    async def test_only_canonical_account_feeds_reuse_the_login(self):
        t = Tabs()
        t.context = AsyncMock()
        t.port = 1234
        for kind, path in (("home", ""), ("subscriptions", "feed/subscriptions")):
            self.assertIs(await t.source_page(kind, HOME + path), t.context.new_page.return_value)
            with self.assertRaises(ValueError):
                await t.source_page(kind, HOME + "watch?v=jNQXAC9IVRw")
        for kind in ("search", "channel", "channels", "other"):
            page = await t.source_page(kind, HOME + "results?search_query=demo")
            self.assertIs(page, t.context.browser.new_page.return_value)
        self.assertEqual(t.context.new_page.await_count, 2)
        self.assertEqual(t.context.browser.new_page.await_count, 4)
        t.context.new_page.return_value.add_init_script.assert_not_awaited()
        self.assertEqual(page.add_init_script.await_count, 4)
        page.add_init_script.assert_awaited_with(path="/static/youtube-consent.js")
        t.context.browser.new_page.side_effect = RuntimeError("anonymous context failed")
        with self.assertRaises(RuntimeError):
            await t.source_page("channel", HOME + "@test")
        self.assertEqual(t.context.new_page.await_count, 2)

    def test_feed_profile_rejects_player_search_and_history(self):
        self.assertTrue(feed_request(HOME, "document", True))
        self.assertTrue(feed_request(HOME+"?hl=en", "document", True))
        self.assertFalse(feed_request(HOME+"?hl=en&v=jNQXAC9IVRw", "document", True))
        self.assertTrue(feed_request(HOME + "feed/subscriptions", "document", True))
        self.assertTrue(feed_request(HOME + "youtubei/v1/browse?prettyPrint=false", "fetch", False))
        for path in ("watch?v=jNQXAC9IVRw", "feed/history", "@channel", "results?search_query=x",
                     "youtubei/v1/player", "youtubei/v1/next", "youtubei/v1/search", "api/stats/watchtime"):
            self.assertFalse(feed_request(HOME + path, "document", True))
            self.assertFalse(feed_request(HOME + path, "fetch", False))

    async def test_anonymous_activity_cannot_change_feed_status(self):
        t = Tabs()
        t.session = "present"
        t.source_page = AsyncMock()
        t.load_source = AsyncMock()
        t.observe_session = AsyncMock()
        t.core = AsyncMock(return_value=[])
        t.source_page.return_value.evaluate.return_value = []
        await t.refresh_source("channels")
        await t.capture(dict(kind="search", url=HOME + "results?search_query=x"), 0)
        t.observe_session.assert_not_awaited()
        self.assertEqual(t.session, "present")

    async def test_connected_mac_uses_server_without_switching_pwa_tab(self):
        t = Tabs()
        t.context = AsyncMock()
        t.session = "present"
        active = await t.new(destination("cats"))
        t.capture = AsyncMock(return_value={"items":[{"video_id":"jNQXAC9IVRw"}]})
        data = await t.personal_feed("subscriptions", 2)
        t.capture.assert_awaited_once_with(dict(kind="subscriptions",
            url="https://www.youtube.com/feed/subscriptions"),2)
        self.assertEqual(t.active,active)
        self.assertEqual(data["youtube"]["state"],"present")
        self.assertEqual(data["depth"],2)
        for kind,depth in (("other",0),("home",True),("home",-1),("subscriptions",4)):
            with self.assertRaises(ValueError):
                await t.personal_feed(kind,depth)
        t.signing_in = True
        with self.assertRaises(RuntimeError):
            await t.personal_feed("home",0)

    async def test_shared_first_page_is_bounded_and_refreshable(self):
        t = Tabs()
        t.session = "present"
        t.context = AsyncMock()
        t.capture = AsyncMock(return_value=dict(items=[{"video_id":"jNQXAC9IVRw"}],more=True))
        tab = dict(kind="home", url=HOME)
        await t.cards(tab, 0)
        data = await t.personal_feed("home", 0)
        self.assertEqual(len(data["items"]), 1)
        self.assertEqual(t.capture.await_count, 1)
        await t.personal_feed("home", 0, force=True)
        self.assertEqual(t.capture.await_count, 2)
        await t.personal_feed("home", 1)
        self.assertEqual(t.capture.await_count, 3)
        t.feed_cache["home"] = (time.monotonic()-1900, t.feed_cache["home"][1])
        await t.cards(tab, 0)
        self.assertEqual(t.capture.await_count, 4)
        t.signing_in = True
        with self.assertRaises(RuntimeError):
            await t.personal_feed("home",0)
        t.signing_in = False
        t.session = "absent"
        t.capture.return_value = dict(items=[], failed=True)
        await t.cards(tab, 0)
        self.assertFalse(t.feed_cache)

    async def test_old_feed_returns_immediately_and_refreshes_once(self):
        t = Tabs()
        t.session = "present"
        t.context = AsyncMock()
        t.capture = AsyncMock(return_value=dict(items=["new"]))
        t.feed_cache["home"] = (time.monotonic()-100, dict(items=["old"]))
        async with t.browse_lock:
            for _ in range(2):
                reply = await t.personal_feed("home", 0)
                self.assertEqual(reply["items"], ["old"])
                self.assertTrue(reply["cached"])
            task = t.updating["home"]
        await task
        t.capture.assert_awaited_once()
        self.assertEqual((await t.personal_feed("home", 0))["items"], ["new"])
        self.assertFalse(t.updating)

    async def test_background_refresh_does_not_need_a_mac(self):
        t = Tabs()
        t.context = AsyncMock()
        t.check_session = AsyncMock()
        t.refresh_source = AsyncMock()
        await t.refresh_account()
        t.check_session.assert_awaited_once()
        t.refresh_source.assert_not_awaited()
        t.session = "present"
        await t.refresh_account()
        self.assertEqual([x.args[0] for x in t.refresh_source.await_args_list],
                         ["home","subscriptions"])

    async def test_home_never_reads_an_old_mirror(self):
        import tempfile
        from pathlib import Path
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as folder, patch.object(Path, "home", return_value=Path(folder)):
            old = Path(folder)/"desktop-feeds"
            old.mkdir()
            (old/"home.json").write_text('{"desktop":1,"items":[{"title":"stale"}]}')
            t = Tabs()
            ident = await t.new(destination(""))
            t.capture = AsyncMock(return_value={"items":[], "failed":False,"more":False})
            data = await t.browse(dict(id=ident,navigation=t.tabs[ident]["navigation"]))
            self.assertEqual(data["items"],[])
            t.capture.assert_awaited_once()

    async def test_return_from_login_reloads_both_feeds(self):
        t = Tabs()
        home = await t.new(destination(""))
        await t.new(destination("https://www.youtube.com/feed/subscriptions"))
        t.snapshots[home] = {"items": ["old"]}
        old_context = t.context = AsyncMock()
        before = t.rev
        t.open_worker = AsyncMock()
        t.refresh_source = AsyncMock()

        async def verify():
            t.session = "present"

        t.check_session = verify
        async with t.login_profile():
            self.assertIsNone(t.context)
            old_context.close.assert_awaited_once()
        t.open_worker.assert_awaited_once()
        t.refresh_source.assert_awaited_once_with("subscriptions")
        self.assertEqual(t.session_status(), {"state":"present", "epoch":1, "active":False})
        self.assertFalse(t.snapshots)
        self.assertTrue(all(tab["navigation"] > before for tab in t.tabs.values()))

    async def test_cancelled_window_restores_capture(self):
        t = Tabs()
        t.context = AsyncMock()
        t.open_worker = AsyncMock()
        t.check_session = AsyncMock(side_effect=TimeoutError)
        t.refresh_source = AsyncMock()
        with self.assertRaises(ConnectionError):
            async with t.login_profile():
                raise ConnectionError
        t.open_worker.assert_awaited_once()
        t.refresh_source.assert_not_awaited()
        self.assertEqual(t.session, "unknown")

    async def test_native_data_actions(self):
        t = Tabs()
        ident = await t.new(destination("birds"))
        args = {"id": ident, "navigation": t.tabs[ident]["navigation"]}

        async def capture(tab, depth):
            return {"items": [{"video_id": "jNQXAC9IVRw"}], "more": True}

        t.capture = capture
        data = await t.command("browse", args)
        self.assertEqual(data["items"][0]["video_id"], "jNQXAC9IVRw")
        with self.assertRaises(ValueError):
            await t.command("input", {"id": ident, "kind": "click"})
        await t.go(ident, "another search")
        with self.assertRaises(ValueError):
            await t.command("browse", args)


if __name__ == "__main__":
    unittest.main()
