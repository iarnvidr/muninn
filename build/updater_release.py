#!/usr/bin/env python3
"""Validate and assemble Tauri v2 updater release metadata/artifacts."""
import argparse, json, os, re, sys
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlparse

SEMVER = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
MAX_NOTES_SIZE = 16 * 1024
RELEASE_URL = "https://github.com/iarnvidr/muninn/releases/tag/v{}"
RFC3339_UTC = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|\+00:00)$")

def stable(version):
    return bool(SEMVER.fullmatch(version))

def validate_feed(feed):
    if not isinstance(feed, dict) or not stable(str(feed.get("version", ""))):
        raise ValueError("feed version must be stable SemVer")
    if not isinstance(feed.get("notes"), str) or not feed["notes"]:
        raise ValueError("feed notes must be non-empty text")
    if len(feed["notes"].encode("utf-8")) > MAX_NOTES_SIZE:
        raise ValueError("feed notes exceed 16 KiB")
    if feed.get("pub_date") is not None and not isinstance(feed["pub_date"], str):
        raise ValueError("pub_date must be null or text")
    if feed.get("pub_date") is not None:
        try:
            datetime.fromisoformat(feed["pub_date"].replace("Z", "+00:00"))
        except ValueError as exc:
            raise ValueError("pub_date must be RFC 3339 text") from exc
        if not feed["pub_date"].endswith("Z"):
            raise ValueError("pub_date must be UTC RFC 3339 text")
    if not isinstance(feed.get("platforms"), dict) or set(feed["platforms"]) != {"darwin-aarch64"}:
        raise ValueError("feed must contain only darwin-aarch64")
    for platform, item in feed["platforms"].items():
        if not isinstance(platform, str) or not isinstance(item, dict): raise ValueError("invalid platform entry")
        url, sig = item.get("url"), item.get("signature")
        parsed = urlparse(url) if isinstance(url, str) else None
        if not parsed or parsed.scheme != "https" or not parsed.netloc or parsed.username or parsed.password:
            raise ValueError("platform requires an absolute HTTPS URL")
        if not parsed.path.endswith("/Muninn.app.tar.gz"):
            raise ValueError("platform URL must identify Muninn.app.tar.gz")
        if not isinstance(sig, str) or not sig.strip() or sig.strip().lower() in {"placeholder", "example", "signature"}:
            raise ValueError("platform requires a real detached signature")

def verify_source_version(bundle_version, requested_version):
    if not stable(requested_version) or bundle_version != requested_version:
        raise ValueError("actual app bundle version must equal requested stable version")

def release_notes(version, notes_dir=None):
    if not stable(version): raise ValueError("release version must be stable SemVer without preview/prerelease/build metadata")
    path = Path(notes_dir) / f"{version}.md" if notes_dir else Path(__file__).parent / "release-notes" / f"{version}.md"
    try:
        notes = path.read_text()
    except FileNotFoundError:
        notes = ""
    if not notes.strip():
        notes = f"Muninn {version}"
    if len(notes.encode("utf-8")) > MAX_NOTES_SIZE:
        suffix = f"\n\n[Full release notes]({RELEASE_URL.format(version)})"
        budget = MAX_NOTES_SIZE - len(suffix.encode("utf-8"))
        prefix = notes.encode("utf-8")[:budget].decode("utf-8", errors="ignore")
        last_newline = prefix.rfind("\n")
        if last_newline >= 0:
            prefix = prefix[:last_newline]
        notes = prefix + suffix
    return notes

def make_feed(version, url, signature, pub_date=None, notes_dir=None):
    if not stable(version): raise ValueError("release version must be stable SemVer without preview/prerelease/build metadata")
    if not isinstance(url, str) or not isinstance(signature, str): raise ValueError("HTTPS URL and signature required")
    if pub_date is not None:
        if not isinstance(pub_date, str) or not RFC3339_UTC.fullmatch(pub_date):
            raise ValueError("pub_date must be an RFC 3339 UTC timestamp")
        try:
            parsed = datetime.fromisoformat(pub_date.replace("Z", "+00:00"))
        except ValueError as exc:
            raise ValueError("pub_date must be an RFC 3339 UTC timestamp") from exc
        pub_date = parsed.astimezone(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    feed={"version":version,"notes":release_notes(version, notes_dir),"pub_date":pub_date,"platforms":{"darwin-aarch64":{"url":url,"signature":signature}}}
    validate_feed(feed); return feed

def main():
    p=argparse.ArgumentParser(); sub=p.add_subparsers(dest="cmd",required=True)
    v=sub.add_parser("validate"); v.add_argument("feed",type=Path)
    c=sub.add_parser("check-version"); c.add_argument("bundle_version"); c.add_argument("requested_version")
    g=sub.add_parser("generate"); g.add_argument("version"); g.add_argument("url"); g.add_argument("signature"); g.add_argument("output",type=Path)
    g.add_argument("--source-date", default=os.environ.get("SOURCE_DATE"))
    g.add_argument("--notes-dir", type=Path)
    a=p.parse_args()
    if a.cmd=="validate": validate_feed(json.loads(a.feed.read_text()))
    elif a.cmd=="check-version": verify_source_version(a.bundle_version, a.requested_version)
    else:
        feed=make_feed(a.version,a.url,a.signature,a.source_date,a.notes_dir)
        a.output.parent.mkdir(parents=True, exist_ok=True)
        a.output.write_text(json.dumps(feed,indent=2)+"\n")
if __name__=="__main__":
    try: main()
    except (ValueError, OSError, json.JSONDecodeError) as e: print(e,file=sys.stderr); sys.exit(1)
