#!/usr/bin/env python3
"""Refresh the fixed updater endpoint after publishing a product prerelease."""
import argparse
import json
from pathlib import Path
import subprocess

from updater_release import stable

REPOSITORY = "iarnvidr/muninn"
FEED_TAG = "updater-feed"


def refresh(manifest, target, run=subprocess.run):
    def gh(*args, capture=False):
        return run(["gh", "release", *args, "--repo", REPOSITORY],
                   check=True, capture_output=capture, text=True).stdout

    def version(payload):
        value = json.loads(payload).get("version")
        if not isinstance(value, str) or not value.isascii() or not stable(value):
            raise ValueError("latest.json must identify a numeric SemVer version")
        return value

    candidate = version(Path(manifest).read_text(encoding="utf-8"))
    if target != f"v{candidate}":
        raise ValueError("product tag must match the manifest version")
    product = json.loads(gh("view", target, "--json", "tagName,isDraft,isPrerelease", capture=True))
    if product["tagName"] != target:
        raise ValueError("product release tag does not match target")
    if product["isDraft"] or not product["isPrerelease"]:
        return False

    feed = json.loads(gh("view", FEED_TAG, "--json", "tagName,isDraft,isPrerelease,assets", capture=True))
    if feed["tagName"] != FEED_TAG or feed["isDraft"] or feed["isPrerelease"]:
        raise ValueError("updater-feed must be an existing published non-prerelease")
    if any(asset["name"] == "latest.json" for asset in feed["assets"]):
        current = version(gh("download", FEED_TAG, "--pattern", "latest.json", "--output", "-", capture=True))
        if tuple(map(int, current.split("."))) > tuple(map(int, candidate.split("."))):
            print(f"Leaving newer updater feed {current} in place (candidate {candidate})")
            return False

    gh("upload", FEED_TAG, str(manifest), "--clobber")
    gh("edit", FEED_TAG, "--latest")
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--target", required=True)
    args = parser.parse_args()
    refresh(args.manifest, args.target)


if __name__ == "__main__":
    main()
