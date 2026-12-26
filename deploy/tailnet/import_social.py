"""Read the old Social Video Inbox without opening its account tables.

On the source, run with --audit (counts only) or --export (binary stdout).
On Muninn pipe the stream to --import. Run as the service user, with the
web worker stopped. Reruns merge labels and skip already downloaded assets.
"""
import argparse
import datetime
import json
from pathlib import Path
import re
import shutil
import sqlite3
import sys
import tarfile
import tempfile
from io import BytesIO

SAFE = re.compile(r"[A-Za-z0-9_.-]{1,250}")
LIMIT = 384 * 1024 * 1024


def source(root, stream, metadata=False):
    db = sqlite3.connect((root/"data.db").resolve().as_uri()+"?mode=ro", uri=True)
    db.row_factory = sqlite3.Row
    ids = dict(db.execute("SELECT name,id FROM _collections WHERE name IN ('tiktok_videos','tiktok_video_assets')"))
    rows = db.execute("""SELECT v.id,v.url,v.author,v.caption,v.platform,v.category,v.first_synced_at,
        v.content_category,v.content_subcategory,coalesce(nullif(v.transcript,''),a.transcript) transcript,
        v.thumbnail, a.id asset_id,a.video_file,a.slide_files
        FROM tiktok_videos v LEFT JOIN tiktok_video_assets a ON a.id=v.asset_id
        ORDER BY v.first_synced_at DESC""").fetchall()
    db.close()
    totals = {"instagram":0, "tiktok":0, "files":0, "bytes":0}
    seen = set()
    for r in rows:
        platform = r["platform"] or "tiktok"
        if platform not in ("instagram","tiktok"):
            continue
        totals[platform] += 1
        data = {k:r[k] or "" for k in ("url","author","caption","category","first_synced_at",
                "content_category","content_subcategory","transcript")}
        data["platform"] = platform
        files = []
        def add(collection, ident, name, label):
            if not name or not ident or not all(SAFE.fullmatch(s) and not s.startswith(".")
                    for s in (ident,ids[collection],name)):
                return
            file = root/"storage"/ids[collection]/ident/name
            if file.is_file() and not file.is_symlink() and file.stat().st_size <= LIMIT:
                files.append((label,file))
        if not metadata and r["asset_id"] not in seen:
            slides = json.loads(r["slide_files"] or "[]")
            for n,name in enumerate(slides[:40]):
                add("tiktok_video_assets", r["asset_id"], name,str(n))
            if not slides and (r["video_file"] or "").endswith(".mp4"):
                add("tiktok_video_assets", r["asset_id"], r["video_file"],"0")
            add("tiktok_videos", r["id"], r["thumbnail"],"999")
            seen.add(r["asset_id"])
        data["attachments"] = len(files)
        if stream:
            raw = json.dumps(data,ensure_ascii=False).encode()
            info = tarfile.TarInfo("post.json")
            info.size = len(raw)
            stream.addfile(info,BytesIO(raw))
        for name,file in files:
            totals["files"] += 1
            totals["bytes"] += file.stat().st_size
            if stream:
                info = tarfile.TarInfo(name)
                info.size = file.stat().st_size
                with file.open("rb") as f:
                    stream.addfile(info,f)
    print(totals,file=sys.stderr)


def receive(root,stream):
    from social import create_db, remember, extension
    db = create_db(root)
    rows = skipped = 0
    while (header := stream.next()) is not None:
        if header.name!="post.json" or not header.isfile() or not 0<header.size<=2000000:
            raise ValueError("Invalid metadata")
        post = json.load(stream.extractfile(header))
        label = {"favorites":"saved","liked":"liked"}.get(post["category"],"links")
        tags = ", ".join(filter(None,[post["content_category"],post["content_subcategory"]]))
        date = datetime.datetime.fromisoformat(post["first_synced_at"].replace("Z","+00:00")).timestamp()
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            files, poster = [], ""
            if not 0<=post["attachments"]<=41:
                raise ValueError()
            for _ in range(post["attachments"]):
                part = stream.next()
                if not part or not part.isfile() or not re.fullmatch(r"\d{1,3}",part.name) or not 0<part.size<=LIMIT:
                    raise ValueError("Invalid attachment")
                with stream.extractfile(part) as f:
                    head = f.read(16)
                    try:
                        ext = extension(head)
                    except ValueError:
                        continue
                    name = part.name+"."+ext
                    with (Path(tmp)/name).open("wb") as out:
                        out.write(head)
                        shutil.copyfileobj(f,out)
                    if part.name=="999":
                        poster = name
                    else:
                        files.append(name)
            with db:
                try:
                    ident = remember(db,post["platform"],post["url"],label,
                                     post["author"],post["caption"],date)
                except ValueError:
                    skipped += 1
                    continue
                rows += 1
                db.execute("""UPDATE posts SET transcript=coalesce(nullif(transcript,''),?),
                    tags=coalesce(nullif(tags,''),?) WHERE id=?""",(post["transcript"][:80000],tags[:250],ident))
                if not files and not poster:
                    continue
                if db.execute("SELECT files FROM posts WHERE id=?",(ident,)).fetchone()[0]!="[]":
                    continue
                target = root/ident
                target.mkdir(exist_ok=True)
                for file in Path(tmp).iterdir():
                    file.replace(target/file.name)
                db.execute("UPDATE posts SET files=?,poster=?,state=?,error='' WHERE id=?",
                    (json.dumps(files),poster,"ready" if files else "link",ident))
    print("Imported",rows,"rows,",skipped,"unsupported,",db.execute("SELECT count(*) FROM posts").fetchone()[0],"unique posts")
    db.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--audit",action="store_true")
    mode.add_argument("--export",action="store_true")
    mode.add_argument("--import",dest="receive",action="store_true")
    parser.add_argument("--metadata-only",action="store_true")
    parser.add_argument("--source",type=Path,default=Path("/pb/pb_data"))
    parser.add_argument("--target",type=Path,default=Path.home()/"social")
    args = parser.parse_args()
    if args.receive:
        with tarfile.open(fileobj=sys.stdin.buffer,mode="r|") as archive:
            receive(args.target,archive)
    elif args.export:
        with tarfile.open(fileobj=sys.stdout.buffer,mode="w|") as archive:
            source(args.source,archive,args.metadata_only)
    else:
        source(args.source,None)
