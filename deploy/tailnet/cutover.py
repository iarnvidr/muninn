"""Read-only final inventory for the old inbox and atomic reconciliation with Muninn.

Run --export inside the source, then pipe directly over SSH to --verify or
--apply in the web service. Only --apply writes, and only to Muninn.
"""
import argparse
import hashlib
import json
from pathlib import Path
import sqlite3
import sys


def inventory(path):
    with sqlite3.connect(path.resolve().as_uri()+"?mode=ro", uri=True) as db:
        db.execute("BEGIN")
        db.row_factory = sqlite3.Row
        if db.execute("PRAGMA quick_check").fetchone()[0] != "ok":
            raise ValueError("Source database integrity check failed")
        if db.execute("SELECT COUNT(*) FROM sync_runs WHERE status IN ('pending','running')").fetchone()[0]:
            raise ValueError("Source sync still active")
        def rows(query):
            return [dict(row) for row in db.execute(query)]
        return {
            "rows":rows("""SELECT v.id,v.video_id,v.platform,v.url,v.category,
                CASE WHEN a.video_file LIKE '%.mp4' THEN a.sha256 ELSE '' END AS digest
                FROM tiktok_videos v LEFT JOIN tiktok_video_assets a ON a.id=v.asset_id"""),
            "exports":rows("""SELECT id,consumer,video_id,status,drafted_at,external_id,external_url,
                notes,recipe_name FROM video_exports"""),
            "categories":rows("SELECT id,key,label,active,source,usage_count,last_used_at FROM tiktok_content_categories"),
            "subcategories":rows("SELECT id,category,name,active,source,usage_count,last_used_at FROM tiktok_content_subcategories"),
        }


def reconcile(data, root, apply, deep):
    from social import canonical, key
    with sqlite3.connect((root/"catalog.sqlite").resolve().as_uri()+("?mode=rw" if apply else "?mode=ro"),
                         uri=True, timeout=30) as db:
        db.row_factory = sqlite3.Row
        if db.execute("PRAGMA integrity_check").fetchone()[0]!="ok":
            raise ValueError("Destination integrity check failed")
        current = {row["source_id"]:row for row in db.execute("""SELECT i.source_id,i.label,p.*
            FROM inbox_import i JOIN posts p ON p.id=i.post_id""")}
        mapped, checked, files = {}, set(), set()
        for row in data["rows"]:
            post = current.get(row["id"])
            platform = row["platform"] or "tiktok"
            ident = key(platform,canonical(platform,row["url"]))
            flag = {"favorites":"saved","liked":"liked"}.get(row["category"],"links")
            if not post or post["id"]!=ident or post["label"]!=flag or not post[flag]:
                raise ValueError("Unmigrated post or label. Import the delta before retiring the source.")
            if mapped.setdefault(row["video_id"],ident)!=ident:
                raise ValueError("Ambiguous post mapping")
            media = json.loads(post["files"])
            if not media:
                raise ValueError("Post without media")
            for name in media+([post["poster"]] if post["poster"] else []):
                path = root/ident/name
                if Path(name).name!=name or path.resolve()!=path or not path.is_file() or not path.stat().st_size:
                    raise ValueError("Missing or invalid media")
                files.add(path)
            if deep and row["digest"] and ident not in checked:
                with (root/ident/media[0]).open("rb") as f:
                    if hashlib.file_digest(f,"sha256").hexdigest()!=row["digest"]:
                        raise ValueError("Video checksum mismatch")
                checked.add(ident)
        if not mapped:
            raise ValueError("Empty inventory")
        records = []
        for r in data["exports"]:
            records.append((r["id"], mapped[r["video_id"]], r["consumer"], r["status"],
                r["external_url"] or "",r["recipe_name"] or "",json.dumps(r,ensure_ascii=False)))
        taxonomy = [(kind,r["id"],json.dumps(r,ensure_ascii=False))
                    for kind in ("categories","subcategories") for r in data[kind]]
        if apply:
            db.execute("BEGIN IMMEDIATE")
            db.execute("""CREATE TABLE IF NOT EXISTS inbox_exports(
                id TEXT PRIMARY KEY,post_id TEXT,consumer TEXT,status TEXT,url TEXT,name TEXT,source_json TEXT)""")
            db.execute("CREATE INDEX IF NOT EXISTS inbox_export_post ON inbox_exports(post_id)")
            db.execute("""CREATE TABLE IF NOT EXISTS inbox_taxonomy(
                kind TEXT,id TEXT,source_json TEXT,PRIMARY KEY(kind,id))""")
            db.executemany("INSERT OR REPLACE INTO inbox_exports VALUES(?,?,?,?,?,?,?)",records)
            db.executemany("INSERT OR REPLACE INTO inbox_taxonomy VALUES(?,?,?)",taxonomy)
            if db.execute("SELECT count(*) FROM inbox_exports WHERE post_id NOT IN (SELECT id FROM posts)").fetchone()[0]:
                raise ValueError("Unmapped export")
        return {"source_rows":len(data["rows"]),"unique":len(mapped),"media_and_posters":len(files),
                "verified_mp4":len(checked),"exports":len(records),"taxonomy":len(taxonomy),"applied":apply}


if __name__=="__main__":
    p = argparse.ArgumentParser(description=__doc__)
    mode = p.add_mutually_exclusive_group(required=True)
    for name in ("export","verify","apply"):
        mode.add_argument("--"+name,action="store_true")
    p.add_argument("--deep",action="store_true")
    p.add_argument("--source",type=Path,default=Path("/pb/pb_data/data.db"))
    p.add_argument("--target",type=Path,default=Path.home()/"social")
    args = p.parse_args()
    if args.export:
        json.dump(inventory(args.source),sys.stdout)
    else:
        print(reconcile(json.load(sys.stdin),args.target,args.apply,args.deep))
