"""Anonymous, pipe-only YouTube resolver. Runs inside Muninn's yt-dlp Python environment."""
from contextlib import redirect_stdout
import json
import re
import sys

from yt_dlp import YoutubeDL, parse_options
from yt_dlp.utils import DownloadError
from yt_dlp.version import __version__


# Reserve stdout for the line protocol even if a plugin prints diagnostics.
replies = sys.stdout


def send(data):
    print(json.dumps(data, separators=(",", ":"), allow_nan=False), file=replies, flush=True)


def resolve(ydl, video_id):
    if not re.fullmatch(r"[a-zA-Z0-9_-]{11}", video_id):
        raise ValueError("Invalid id")
    data = ydl.extract_info("https://www.youtube.com/watch?v=" + video_id, download=False)
    if data.get("id") != video_id or data.get("_type", "video") != "video":
        raise ValueError("Unexpected video")
    fields = ("url", "format_id", "filesize", "http_headers", "vcodec", "acodec", "protocol")
    formats = data.get("requested_formats") or [data]
    return dict(id=video_id, duration=data.get("duration"), height=data.get("height"), is_live=data.get("is_live"),
                requested_formats=[{k: f.get(k) for k in fields} for f in formats])


def main():
    opts = parse_options(["--ignore-config", "--no-playlist", "--no-warnings", "--quiet",
                          "--simulate", *sys.argv[1:]]).ydl_opts
    with YoutubeDL(opts) as ydl:
        # Import the lazy extractor while idle. No video or account is touched.
        ydl.get_info_extractor("Youtube")
        send({"version": __version__})
        for line in sys.stdin:
            try:
                send(resolve(ydl, line.strip()))
            except DownloadError as error:
                send({"id": line.strip(), "error": str(error)[-2048:]})
            except Exception:
                # The CLI fallback classifies failures and handles account retries.
                send(None)


if __name__ == "__main__":
    with redirect_stdout(sys.stderr):
        main()
