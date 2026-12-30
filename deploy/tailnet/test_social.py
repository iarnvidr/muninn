"""Network-free regressions for shared social library, using synthetic data."""
from contextlib import asynccontextmanager
import asyncio
import io
import json
from pathlib import Path
import sqlite3
import tarfile
import tempfile
import unittest
from unittest.mock import AsyncMock

from aiohttp import web
from aiohttp.test_utils import TestClient, TestServer
from social import Social, canonical, extract, media_url, key, instagram_liked_codes, comment_page
from import_social import receive, source
from cutover import reconcile


class Library(unittest.IsolatedAsyncioTestCase):
    async def test_warm_only_connected_accounts_and_join_inflight_open(self):
        from social import LiveFeed
        self.s.db.execute("UPDATE accounts SET connected=1 WHERE platform='instagram'")
        feed = LiveFeed("instagram", None)
        async def open_browser(platform):
            self.s.live[platform] = feed
            return feed
        self.s.live_feed = AsyncMock(side_effect=open_browser)
        gate = asyncio.Event()
        async def batch(reset):
            await gate.wait()
            feed.sources["a"*32] = {}
            return [{"id":"a"*32}]
        feed.next = AsyncMock(side_effect=batch)
        response = await self.client.post("/api/social/warm", json={})
        self.assertEqual(response.status, 200)
        self.s.warm_feeds()
        self.assertEqual(list(self.s.opening), ["instagram"])
        join = asyncio.create_task(self.s.open_recommendations("instagram"))
        await asyncio.sleep(0)
        gate.set()
        self.assertEqual((await join)[0]["id"], "a"*32)
        feed.next.assert_awaited_once_with(True)
        feed.first_batch = (feed.first_batch[0]-200, feed.first_batch[1])
        feed.served_at = None
        await self.s.open_recommendations("instagram")
        feed.next.assert_awaited_once_with(True)
        feed.served_at -= 31
        feed.started.add("a"*32)
        await self.s.open_recommendations("instagram")
        self.assertEqual(feed.next.await_count, 2)

    async def test_return_continues_unplayed_clips_and_reuses_first_range(self):
        from social import LiveFeed
        feed = self.s.live["instagram"] = LiveFeed("instagram", None)
        posts = [{"id":x*32} for x in "abc"]
        feed.sources = {p["id"]:{"0.mp4":"https://v.cdninstagram.com/"+p["id"]} for p in posts}
        feed.next = AsyncMock(return_value=posts)
        feed.chunk = AsyncMock(return_value=(b"abcd", 10, "video/mp4"))
        self.assertEqual(await self.s.open_recommendations("instagram"),posts)
        url = "/api/social/stream/"+posts[0]["id"]+"/0.mp4"
        for request_range, expected in [("0-1",b"ab"),("1-3",b"bcd")]:
            r = await self.client.get(url, headers={"Range":"bytes="+request_range})
            self.assertEqual(r.headers["Content-Range"],"bytes "+request_range+"/10")
            self.assertEqual(await r.read(),expected)
        self.assertEqual(feed.chunk.await_count,1)
        self.assertEqual(await self.s.open_recommendations("instagram"),posts)
        feed.served_at -= 31
        self.assertEqual(await self.s.open_recommendations("instagram"),posts[1:])
        feed.next.assert_awaited_once()
        feed.first_batch = (feed.first_batch[0]-301, posts)
        self.assertEqual(feed.available(feed.last), [])
        await self.s.end_feed("instagram")

    async def test_prepare_failure_retries_requested_range(self):
        from social import LiveFeed
        feed = LiveFeed("tiktok", None)
        feed.sources["a"] = {"0.mp4":"source"}
        feed.chunk = AsyncMock(side_effect=[ValueError(), (b"xy", 8, "video/mp4")])
        feed.prepare({"id":"a"})
        self.assertEqual(await feed.first_range("source", 2, 3), (b"xy", 8, "video/mp4"))
        feed.chunk.assert_awaited_with("source", 2, 3)

    async def test_reload_shares_opening_feed_and_reuses_only_live_sources(self):
        from social import LiveFeed
        path = "/api/social/instagram/feed"
        feed = self.s.live["instagram"] = LiveFeed("instagram", None)
        event = asyncio.Event()
        started = asyncio.Event()
        async def batch(reset):
            self.assertTrue(reset)
            started.set()
            await event.wait()
            feed.sources["a"*32] = {}
            return [{"id":"a"*32}]
        feed.next = AsyncMock(side_effect=batch)
        async def open_feed():
            return await self.client.post(path, json={"reset":True})
        first = asyncio.create_task(open_feed())
        await asyncio.wait_for(started.wait(), 2)
        second = asyncio.create_task(open_feed())
        await asyncio.sleep(.02)
        event.set()
        for result in await asyncio.gather(first, second, open_feed()):
            self.assertEqual(result.status, 200)
            self.assertEqual((await result.json())["posts"][0]["id"], "a"*32)
        feed.next.assert_awaited_once_with(True)
        feed.sources.clear()
        self.assertEqual((await open_feed()).status, 200)
        self.assertEqual(feed.next.await_count, 2)

    async def test_only_saved_feed_posts_get_archive_links(self):
        path = "/api/social/instagram"
        added = await (await self.client.post(path+"/add",json={"url":"https://instagram.com/p/Abc_123"})).json()
        self.s.recommendations = AsyncMock(return_value=[{"id":added["id"]},{"id":"0"*32}])
        posts = (await (await self.client.post(path+"/feed",json={})).json())["posts"]
        self.assertEqual([post["saved"] for post in posts], [True,False])

    async def test_post_deep_link_is_read_only_and_preserves_archive(self):
        source="/api/social/instagram"
        added=await (await self.client.post(source+"/add",json={"url":"https://instagram.com/p/Abc_123"})).json()
        before=await (await self.client.get(source)).json()
        post=await self.client.get("/api/social/post/"+added["id"])
        self.assertEqual(post.status,200)
        self.assertEqual(await post.json(),before["posts"][0])
        self.assertEqual((await self.client.get("/api/social/post/"+"0"*32)).status,404)
        self.assertEqual((await self.client.post("/api/social/post/"+added["id"],json={})).status,404)
        self.assertEqual((await (await self.client.get(source)).json())["revision"],before["revision"])

    async def test_keep_is_independent_of_archive_and_platform_labels(self):
        source="/api/social/instagram"
        added=await (await self.client.post(source+"/add",json={"url":"https://instagram.com/p/Abc_123"})).json()
        original=await (await self.client.get(source)).json()
        data={"id":added["id"],"kept":True}
        self.assertEqual((await self.client.post("/api/social/tiktok/keep",json=data)).status,400)
        self.assertEqual((await self.client.post(source+"/keep",json=dict(data,kept=1))).status,400)
        for kept in (True, True, False):
            self.assertEqual((await self.client.post(source+"/keep",json=dict(data,kept=kept))).status,200)
            post=await (await self.client.get("/api/social/post/"+added["id"])).json()
            self.assertEqual(post,dict(original["posts"][0],kept=kept))
            library=await (await self.client.get(source)).json()
            self.assertNotEqual(library["revision"],original["revision"])
            self.assertEqual(library["posts"],[post])

    async def test_reject_desktop_feed_upload(self):
        response = await self.client.post("/api/social/desktop/home",json={"items":[]})
        self.assertEqual(response.status,404)

    async def test_instagram_post_comments_and_replies(self):
        from social import InstagramDiscussion, connection
        edge = {"node":{"pk":"100","text":"Hello","child_comment_count":1}}
        first = {"edges":[edge],"page_info":{"has_next_page":True}}
        second = {"edges":[{"node":{"pk":"101","text":"World"}}],"page_info":{"has_next_page":False}}
        page = connection([{"data":{"comments_media":{"comments_connection":first}}}],"comments_connection")
        self.assertEqual(page,first)
        from unittest.mock import Mock
        reader = InstagramDiscussion(Mock(),"https://www.instagram.com/p/Abc_123/")
        reader.initial = AsyncMock(return_value=page)
        reader.more = AsyncMock(return_value=second)
        reader.replies = AsyncMock(return_value=second)
        self.assertEqual((await reader.read(None,None))["cursor"],"1")
        self.assertIsNone((await reader.read(None,"1"))["cursor"])
        self.assertEqual((await reader.read(None,"1"))["comments"][0]["id"],"101")
        reader.more.assert_awaited_once()
        with self.assertRaises(ValueError):
            await reader.read("200",None)
        self.assertEqual((await reader.read("100",None))["comments"][0]["text"],"World")
        reader.replies.assert_awaited_once_with("100")

    async def test_social_comments_only_for_known_posts(self):
        from social import LiveFeed
        url = "/api/social/tiktok/comments"
        feed = self.s.live["tiktok"] = LiveFeed("tiktok", None)
        post = feed.decode({"itemList":[{"id":"123456789012345", "author":{"uniqueId":"user"},
            "stats":{"commentCount":3}, "video":{"playAddr":"https://v.tiktokcdn.com/test.mp4"}}]})[0]
        self.assertEqual(post["comment_count"],3)
        query = {"id":post["id"]}
        for invalid in [{"parent":"../"}, {"cursor":"a&b"}, {"id":[]}, {"url":post["url"], "id":None}]:
            self.assertEqual((await self.client.post(url,json=query | invalid)).status,400)
        self.assertEqual((await self.client.post("/api/social/instagram/comments",json=query)).status,410)
        @asynccontextmanager
        async def browser(platform):
            yield None
        self.s.browser = browser
        feed.ctx = object()
        async def comments(ctx, *args):
            self.assertEqual(self.s.locks["tiktok"].locked(),ctx is None)
            self.assertTrue(self.s.comment_locks["tiktok"].locked())
            return dict(comments=[],total=0,cursor=None)
        self.s.tiktok_comments = AsyncMock(side_effect=comments)
        self.assertEqual((await self.client.post(url,json=query)).status,200)
        self.s.tiktok_comments.assert_awaited_once_with(feed.ctx,post["url"],None,None)
        self.s.live.clear()
        self.assertEqual((await self.client.post(url,json=query)).status,410)
        await self.client.post("/api/social/tiktok/add",json=dict(url=post["url"]))
        self.assertEqual((await self.client.post(url,json=query | {"parent":"123","cursor":"20"})).status,200)
        self.s.tiktok_comments.assert_awaited_with(None,post["url"],"123","20")

    def test_scoped_comment_data_and_pagination(self):
        ig = dict(pk=1234567891234567890,text="Hello",user=dict(username="name",private="hidden"),
                  child_comment_count=3,comment_like_count=0)
        page = comment_page("instagram",dict(comments=[ig],cursor=1,has_more=True),None,None)
        self.assertEqual(page["cursor"],"1")
        self.assertEqual(page["comments"][0]["id"],str(ig["pk"]))
        self.assertEqual(page["comments"][0]["replies"],3)
        self.assertNotIn("hidden",str(page))
        self.assertEqual(comment_page("instagram",dict(child_comments=[ig]),"1",None)["comments"][0]["likes"],"0")
        tt = dict(cid="123",text="Hello",user=dict(unique_id="name"),digg_count=7)
        packet = dict(comments=[tt],cursor=20,has_more=1,total=300)
        self.assertEqual(comment_page("tiktok",packet,None,None)["cursor"],"20")
        self.assertIsNone(comment_page("tiktok",packet,None,"20")["cursor"])
        with self.assertRaises(ValueError):
            comment_page("instagram",{},None,None)

    async def test_recommendations_private_ranges_and_expiry(self):
        from social import LiveFeed
        feed = self.s.live["instagram"] = LiveFeed("instagram", None)
        node = {"media":{"code":"Abc_123","video_versions":[{"url":"https://v.cdninstagram.com/movie.mp4"}]}}
        packet = {"data":{"xdt_api__v1__clips__home__connection_v2":{"edges":[{"node":node}]}}}
        posts = feed.decode(packet)
        self.assertEqual(feed.decode(packet),[])
        self.assertEqual(len(posts),1)
        self.assertNotIn("cdninstagram",str(posts))
        self.assertEqual(posts[0]["files"],["0.mp4"])
        url = "/api/social/stream/"+posts[0]["id"]+"/0.mp4"
        feed.chunk = AsyncMock(return_value=(b"abcd",10,"video/mp4"))
        r = await self.client.get(url,headers={"Range":"bytes=2-5"})
        self.assertEqual(r.status,206)
        self.assertEqual(r.headers["Content-Range"],"bytes 2-5/10")
        self.assertEqual(await r.read(),b"abcd")
        self.assertEqual((await self.client.get(url,headers={"Range":"bytes=8-5"})).status,416)
        self.s.live.clear()
        self.assertEqual((await self.client.get(url)).status,410)

    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.s = Social(self.root, None, None)
        app = web.Application()
        app["host"] = "test.ts.net"
        async def handler(request):
            return await self.s.handle(request,{})
        app.router.add_route("*","/{path:.*}",handler)
        self.client = TestClient(TestServer(app))
        await self.client.start_server()

    async def asyncTearDown(self):
        await self.client.close()
        self.s.db.close()
        self.tmp.cleanup()

    async def test_library_revision_skips_unchanged_rows(self):
        path = "/api/social/instagram"
        snapshot = await (await self.client.get(path)).json()
        self.assertIn("instagram", self.s.library_cache)
        again = await self.client.get(path)
        self.assertEqual(again.headers["Content-Encoding"], "gzip")
        self.assertEqual(await again.json(), snapshot)
        plain = await self.client.get(path, headers={"Accept-Encoding":"identity"})
        self.assertNotIn("Content-Encoding", plain.headers)
        self.assertEqual(await plain.json(), snapshot)
        poll = {"revision": snapshot["revision"]}
        same = await (await self.client.post(path+"/library",json=poll)).json()
        self.assertNotIn("posts", same)
        self.assertEqual(same["revision"], poll["revision"])
        await self.client.post(path+"/add",json={"url":"https://instagram.com/p/Abc_123"})
        changed = await (await self.client.post(path+"/library",json=poll)).json()
        self.assertEqual(len(changed["posts"]), 1)
        self.assertNotEqual(changed["revision"], poll["revision"])

    async def test_links_and_tags_survive_restart(self):
        url = "https://www.instagram.com/reel/Abc_123/?share=xxx"
        for link in (url, "https://instagram.com/p/Abc_123"):
            response = await self.client.post("/api/social/instagram/add",json={"url":link})
            self.assertEqual(response.status,202)
        ident = (await response.json())["id"]
        await self.client.post("/api/social/instagram/edit",json={"id":ident,"tags":"dance"})
        self.s.db.close()
        self.s = Social(self.root,None,None)
        posts = (await (await self.client.get("/api/social/instagram")).json())["posts"]
        self.assertEqual(len(posts),1)
        self.assertEqual(posts[0]["tags"],"dance")
        self.assertNotIn("share",posts[0]["url"])
        self.assertEqual((await self.client.post("/api/social/tiktok/edit",json={"id":ident,"tags":"no"})).status,400)
        self.assertEqual((await self.client.post("/api/social/tiktok/sync",json={})).status,409)

    async def test_url_boundaries(self):
        for url in ("http://instagram.com/p/Abcdef","https://instagram.com@localhost/p/Abcdef",
                    "https://instagram.com.fake/p/Abcdef","https://instagram.com/../../api",
                    "https://instagram.com/p/abc%2F123"):
            with self.assertRaises(ValueError):
                canonical("instagram",url)
        self.assertFalse(media_url("instagram","https://example.com/abc.jpg"))
        self.assertFalse(media_url("instagram","https://cdninstagram.com.localhost/x"))
        self.assertTrue(media_url("instagram","https://scontent.cdninstagram.com/x"))
        self.assertEqual((await self.client.get("/api/social/file/browser-instagram/0.jpg")).status,404)

    async def test_signed_in_sync_both_platforms(self):
        @asynccontextmanager
        async def browser(platform):
            yield object()
        self.s.browser = browser
        async def ig(ctx,label):
            yield [{"media":{"code":"post_123","user":{"username":"alice"},
                "carousel_media":[{"video_versions":[{"url":"movie"}]},
                    {"image_versions2":{"candidates":[{"url":"image"}]}}]}}]
        async def tt(ctx,label):
            yield [{"id":"123456789012345","author":{"uniqueId":"bob"},
                    "imagePost":{"images":[{"imageURL":{"urlList":["slide"]}}]}}]
        self.s.instagram_feed, self.s.tiktok_feed = ig,tt
        for platform,expected in [("instagram",["movie","image"]),("tiktok",["slide"])]:
            await self.s.sync(platform,True)
            data = await (await self.client.get("/api/social/"+platform)).json()
            self.assertTrue(data["connected"])
            self.assertEqual(len(data["posts"]),1)
            item = data["posts"][0]
            self.assertEqual(item["labels"],["saved","liked"])
            self.assertEqual(self.s.sources[item["id"]],expected)
            self.assertNotIn("sources",item)

    async def test_legacy_share_body(self):
        for platform,url in (("instagram","https://instagram.com/p/ABC123/"),
                             ("tiktok","https://www.tiktok.com/@author/video/123456789012345")):
            response = await self.client.post("/api/ingest",json={"url":url})
            self.assertEqual(response.status,202)
            self.assertEqual((await response.json())["platform"],platform)
        for url in ("https://instagram.com.fake/p/ABC123/","http://localhost","file:///etc/hosts"):
            self.assertEqual((await self.client.post("/api/ingest",json={"url":url})).status,400)

    async def test_missing_ig_feed(self):
        self.s.ig = AsyncMock(side_effect=FileNotFoundError())
        async def page(ctx,label):
            self.assertEqual(label,"saved")
            yield [{"code":"ABC123"}]
        self.s.instagram_page = page
        self.assertEqual([x async for x in self.s.instagram_feed(None,"saved")],[[{"code":"ABC123"}]])

    def test_instagram_likes_layout(self):
        layout = ('(list, "media_id", "media_code", "media_product_type", "media_type", '
                  '"media_image_url", "location_name"), (row, "123456789012345_123", '
                  '"AbCd_12-3", "clips", (type, 2))')
        body = "for (;;);" + json.dumps({"payload":[{"layout":json.dumps(layout)}]})
        self.assertEqual(list(instagram_liked_codes(body)),["AbCd_12-3"])
        self.assertEqual(list(instagram_liked_codes(body.replace('AbCd_12-3','../outside'))),[])
        self.assertEqual(list(instagram_liked_codes('{"code":"not_a_grid"}')),[])

    async def test_instagram_html_fallback(self):
        self.s.ig = AsyncMock(side_effect=json.JSONDecodeError("HTML", "<", 0))
        async def page(ctx,label):
            yield [{"code":"post_1234"}]
        self.s.instagram_page = page
        self.assertEqual([x async for x in self.s.instagram_feed(None,"liked")],[[{"code":"post_1234"}]])

    async def test_pagination(self):
        self.s.ig = AsyncMock(side_effect=[{"items":[1],"next_max_id":"more"},{"items":[2]}])
        self.assertEqual([x async for x in self.s.instagram_feed(None,"liked")],[[1],[2]])
        self.s.ig.assert_awaited_with(None,"feed/liked/",{"max_id":"more"})

    async def test_failed_login(self):
        @asynccontextmanager
        async def browser(platform):
            yield object()
        self.s.browser = browser
        self.s.ig = AsyncMock(side_effect=PermissionError())
        await self.s.sync("instagram",True)
        self.assertFalse(self.s.account("instagram")["connected"])

    async def test_old_inbox_roundtrip(self):
        db = sqlite3.connect(self.root/"data.db")
        db.executescript("""
        CREATE TABLE _collections(name,id);
        INSERT INTO _collections VALUES('tiktok_videos','v'),('tiktok_video_assets','a');
        CREATE TABLE tiktok_videos(id,url,author,caption,platform,category,first_synced_at,
            content_category,content_subcategory,transcript,thumbnail,asset_id);
        CREATE TABLE tiktok_video_assets(id,transcript,video_file,slide_files);
        INSERT INTO tiktok_video_assets VALUES('asset','Hello','','["first.jpg"]');
        INSERT INTO tiktok_videos VALUES('item','https://instagram.com/p/Abcdef','Author','Text',
            'instagram','favorites','2025-01-02T00:00:00Z','Recipe','Bread','','','asset');
        CREATE TABLE instagram_account(secret);
        INSERT INTO instagram_account VALUES('do-not-copy');
        """)
        db.close()
        folder = self.root/"storage/a/asset"
        folder.mkdir(parents=True)
        (folder/"first.jpg").write_bytes(b"\xff\xd8\xff" + b"x"*40)
        blob = io.BytesIO()
        with tarfile.open(fileobj=blob,mode="w|") as archive:
            source(self.root,archive)
        self.assertNotIn(b"do-not-copy",blob.getvalue())
        for _ in range(2):
            blob.seek(0)
            with tarfile.open(fileobj=blob,mode="r|") as archive:
                receive(self.root,archive)
        rows = self.s.db.execute("SELECT * FROM posts").fetchall()
        self.assertEqual(len(rows),1)
        row = rows[0]
        self.assertEqual(row["transcript"],"Hello")
        self.assertEqual(row["tags"],"Recipe, Bread")
        final = dict(rows=[dict(id="item",platform="instagram",url="https://instagram.com/p/Abcdef",
                               video_id="v",category="favorites",digest="")],
                     exports=[dict(id="e",video_id="v",consumer="mealie",status="drafted",
                                   external_url="https://recipes.ginnungagaps.xyz/g/home/r/bread",recipe_name="Bread")],
                     categories=[],subcategories=[])
        self.assertFalse(reconcile(final,self.root,False,True)["applied"])
        for _ in range(2):
            self.assertEqual(reconcile(final,self.root,True,True)["exports"],1)
        posts = (await (await self.client.get("/api/social/instagram")).json())["posts"]
        self.assertEqual(posts[0]["mealie"]["status"],"drafted")
        final["rows"][0]["category"]="liked"
        with self.assertRaises(ValueError):
            reconcile(final,self.root,True,True)
        response = await self.client.get("/api/social/file/"+row["id"]+"/0.jpg", headers={"Range":"bytes=0-9"})
        self.assertEqual(response.status,206)
        self.assertEqual(len(await response.read()),10)


if __name__ == "__main__":
    unittest.main()
