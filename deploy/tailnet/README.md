# Muninn on a private tailnet with optional Authelia access

This optional deployment runs the ordinary `muninn-service` binary from Muninn 0.2.39. It serves the desktop HTML, JavaScript and CSS at `/ui/`. A small adapter connects the desktop tab commands to the server and renders Browse with the original Muninn video cards. The Mac app and its release process are unchanged.

## How it works

- Tailscale Serve terminates HTTPS on a dedicated port and forwards requests to a private Unix socket. The adapter checks the exact Tailscale login, Host, and write Origin. The service token never goes to the PWA. The string `tailnet` in the UI is a fixed request marker.
- The Rust service listens on container loopback. Server-side Chromium uses the native capture proxy to fetch YouTube pages. Browse returns bounded video metadata from the matching feed, supplemented by public video links when needed. The client renders ordinary HTML with same-origin thumbnails. Search, pagination and navigation use named actions. Typing, scrolling and selection stay local. Opening a video hands it to the original Muninn player.
- Muninn handles search, feed parsing, cache rules, downloading, processing, comments, playback and byte ranges on the server. Online search in the desktop Search page uses its original server-side yt-dlp implementation. The YouTube tab and feed refresh use Chromium through the native proxy.
- A dedicated Docker volume holds the server profile, local CA, SQLite data and downloads. The PWA caches static assets only. It needs a connection for browsing and playback. No client certificate, device proxy, desktop listener or Mac session is required.

## Public access through Authelia

The optional `compose.public.yml` overlay runs a small gateway on the existing
`proxy-network`. Both URLs reach the same Muninn process, volume and browser
profiles. The desktop app and native share shortcuts keep using the private URL.

1. Install the exact-host Authelia policy first. Grant the owner one-factor
   access, then deny all other users. Verify the authentication portal and
   the `remote-authelia@file` ForwardAuth middleware on the homeserver Traefik.
2. Keep the existing private `PUBLIC_HOST` and `TAILNET_LOGIN` settings intact.
   Add `MUNINN_EDGE_HOST` (public DNS name without a scheme) and
   `MUNINN_EDGE_OWNER` (exact Authelia username) to the protected Compose
   environment. Set `COMPOSE_FILE=compose.yml:compose.public.yml` in that file
   for future Compose updates on Linux. Use the current project's directory.
3. Run `docker compose -f compose.yml -f compose.public.yml up -d --no-deps public`.
   The gateway trusts only the Docker address of `homeserver-traefik-1` resolved
   at startup. Restart the gateway if that address changes. Traefik discards
   client identity headers before ForwardAuth. The gateway checks the host,
   owner, scheme and origin, then supplies the configured local identity over
   the Unix socket. It does not forward the browser's Authelia cookies.
4. Route the hostname through the homeserver Cloudflare tunnel to
   `http://traefik:8082` and create the proxied CNAME. Do not configure a
   shared cache for this application. Use `/ui/` for the installed PWA.
5. Run `node edge/check-public.mjs` with `MUNINN_EDGE_HOST` and
   `AUTHELIA_HOST` in the environment. Every request must return to the
   correct public host via the authentication portal. The separate
   `edge/check-upstream.mjs` integration test checks the private gateway from
   its trusted proxy peer using `EDGE_IP`, `EDGE_HOST` and `EDGE_OWNER`.

To withdraw public access, remove that hostname from DNS and the tunnel,
then run `docker compose -f compose.yml -f compose.public.yml stop public`.
The private instance and library stay online.

## Deploy from a clean source archive

On the target Linux host with Docker Compose and Tailscale, choose a free HTTPS port in `tailscale serve status`. Use a new directory outside the unzipped source tree. Run from the repository root.

```sh
sh deploy/tailnet/stage.sh "$HOME/muninn-pwa-test"
cd "$HOME/muninn-pwa-test"
umask 077
printf 'PUBLIC_HOST=%s:8444\nTAILNET_LOGIN=%s\n' 'HOST.TAILNET.ts.net' 'OWNER_LOGIN' > .env
```

Replace the example host with the lowercase full MagicDNS name and set the exact owner login shown by Tailscale. Keep the parent directory private. Never publish a Docker port or use Funnel. Only Serve and the optional authenticated gateway below may use the private socket. Keep Chromium sandboxing and the supplied seccomp profile enabled.

```sh
docker compose build web analysis
docker compose run --rm --no-deps -T -v "$PWD/test_tailnet.py:/test_tailnet.py:ro" --entrypoint python3 web /test_tailnet.py
docker compose up -d --wait web
sudo tailscale serve --bg --https=8444 "unix:$PWD/state/socket/muninn.sock"
```

Open `https://HOST.TAILNET.ts.net:8444/ui/` on an owner device with Tailscale connected. Use the browser's Install option or Safari's Add to Home Screen. Enter a YouTube URL in Browse, or open Search and press Enter to search online. Check Feeds after browsing and Library after a download.

## Using Muninn on a phone

The PWA moves navigation to the bottom on phones and to the side in short landscape windows. Use the tab count to switch, add or close YouTube tabs. Tap the active section again to scroll to the top. Drag a sheet down by its title to dismiss it.

Browse accepts searches and YouTube links. The menu beside a result can open it in the background or request a protected 480p copy on the server. Tap the mini-player to return to playback. The magnifying glass searches the library as you type. Tap **YouTube** to search online. **More** includes the YouTube account, Rules and Settings.

## Connect YouTube

On desktop, use the **Muninn** and **YouTube** buttons beside the address bar to
switch between cards and the original site on Home, Subscriptions, search and
channel tabs. The preference persists across restarts. Both modes use the Mac's
local browser, proxy, player and downloads. The Browse start page setting still
controls whether the sidebar opens live tabs or the custom home layout.

The server reads Home and Subscriptions directly from its persistent YouTube
profile. It checks the session on startup and refreshes signed-in feeds every
30 minutes without a desktop client. Old desktop feed uploads are no longer
accepted or read. Existing files in `desktop-feeds` are left untouched.

Build the owner's Mac client with `MUNINN_SERVER_YOUTUBE=1` and the private
`MUNINN_SOCIAL_ORIGIN` described below. Select **Muninn** in Browse to use the
same Home and Subscriptions as the PWA. **Sign in on server** opens the same
server Chrome profile. The native YouTube view, searches, channels and comments
stay signed out. The first page of each personalized feed is reused for up to
90 seconds. For up to 30 minutes it can also appear immediately while the
server refreshes it in the background. Explicit refresh bypasses the cache
and account changes clear it.

Playback and manual downloads start anonymously. An explicit age, private video
or membership restriction permits one retry for that video in Muninn. The PWA
uses the dedicated server profile and the Mac uses its own Muninn WebKit login.
Use **Settings → Google sign-in → Manage playback login on this Mac** to manage
that local account. No login passes between devices. Background downloads,
rate limits, bot checks and regional blocks never trigger this retry.

1. Open Browse and choose **Sign in to YouTube**. The account control in Settings opens the same window. For the first sign-in, use a computer with a physical keyboard and allow the pop-up.
2. Complete Google's sign-in and any device confirmation in the temporary Chrome window. The account is shared by this owner's Muninn clients. Select **Done** once YouTube has opened.
3. Muninn closes the window, reopens the profile for capture, checks the signed-in state on YouTube Home, and requests Subscriptions. Browse updates its cards automatically. Choose **Manage account** to open the server session again, including to sign out in YouTube. Closing a window only ends the interactive connection.

The login window is a separate, temporary remote display on the server. It belongs exclusively to the server's Chrome process. Google sign-in traffic goes directly to Google outside the capture proxy. X11 and VNC have no published ports. The same owner and exact HTTPS Origin checks protect the WebSocket. The display is removed on disconnection or after 10 minutes. Clipboard forwarding is off. Ordinary Browse uses local HTML cards.

The server's Chrome profile lives at `/var/lib/muninn/tailnet-browser` inside the private library volume. Keep that volume and its backups private. Do not copy browser profiles or export cookies. Removing the volume removes the login as well as downloaded content. Google can expire or challenge a saved login. Sign in again in that case. Only the feed reader and restricted media retries use this login. YouTube still decides whether the account can access a video.

## Instagram and TikTok

Open **Social** from the desktop sidebar or the phone's bottom bar. The
**Instagram** and **TikTok** tabs have independent feeds and keep their positions
while you switch. **Library** shows both archives together. On phones, YouTube
**Feeds** is under **More**.
Swipe vertically or use the up and
down keys. Use **Save to library** to queue the selected post for download and
processing. Scrolling alone does not save posts. **Play library** and individual
tiles play the current filtered selection. Swipe across a carousel to change photos.
Open **Details** for tags, transcripts and OCR. The server keeps recent media
references in memory and closes an idle feed after about five minutes.

Select **Comments** in the feed, library player or post details to read comments and expand replies. Both clients use the YouTube comment renderer. Muninn requests the discussion on demand using the provider's server browser session. Instagram keeps one active discussion page per profile. Reopen Comments after switching devices or after the browser goes idle. Comments are read-only and are not archived with the media.

Open **Social → Library**. Paste an HTTPS post URL and select **Save link**. The server stores a searchable link immediately and queues a download. If the provider restricts a post, its link remains in the library. Sign in, open the post and choose **Download** to retry. The viewer supports images, carousels, video and editable tags. Search also includes any imported transcripts.

**Sign in** opens an isolated Chrome profile for that provider on the server. Finish the provider's authentication in that window and choose **Done**. Muninn checks saved and liked feeds and repeats sync every 12 hours after a successful connection. TikTok access depends on its profile layout and account permissions. Sync merges duplicates and retains previously archived posts when they leave a feed. Signing out leaves stored media intact. Each provider has one profile shared by this owner's clients. The server runs one download at a time. Monitor the library volume as the archive grows.

The same pages ship in the Mac app. Build the owner's desktop client with `MUNINN_SERVER_YOUTUBE=1 MUNINN_SOCIAL_ORIGIN=https://your-host.your-tailnet.ts.net:8444 MUNINN_PUBLIC_ORIGIN=https://your-public-host cargo build --release --locked -p muninn --features custom-protocol`. Use root origins with no trailing slash. The Rust service uses the private origin for the social library and keeps the desktop API token local. The public origin is only used for copied Muninn links. When omitted, links use the configured private origin.

**Library → All media** (`/ui/?library=all`) combines YouTube, Instagram and TikTok. Select any combination of sources to narrow the results. Saved, liked and manually added social posts remain outside YouTube playback cleanup. Links such as `/ui/?post=<id>` and `/ui/?video=<id>` open one player tab. Older library and feed bookmarks still work. **Social** contains the three independent scrolling feeds.

### Sharing to the library

The PWA accepts shared Instagram and TikTok URLs on platforms that support installed web share targets. The link opens in the combined library section for confirmation. Direct entry points are `/ui/?library=instagram` and `/ui/?library=tiktok`.

An iPhone Shortcut can use **Get Contents of URL** to POST to the private Muninn origin at `/api/ingest`. Supply the header `X-Muninn-Client` with value `shortcut` and a JSON request body with a single field `url` containing the shared URL. Use Tailscale on the owner device. A 202 response acknowledges the link and queues any missing media. The header marks a native client. The Tailscale owner check still applies. Remove the old inbox key and do not send it to Muninn.

### Transcription, OCR and categories

The analysis container runs offline. From your existing faster-whisper base snapshot, copy the actual files `model.bin`, `config.json`, `tokenizer.json` and `vocabulary.txt` into `models/whisper-base/` on the deployment host. Use readable files for UID 10001, with no dangling cache symlinks. Models, account data and user media are excluded from the source distribution. Start the web service first so the social volume subdirectory exists, then run `docker compose up -d analysis`. The shipped CPU settings were verified on the virtualized x86-64 host with a spoken test clip.

The worker processes new saves before the historical archive. It transcribes available speech with Whisper, reads every slide and samples up to three video frames with English and Danish Tesseract. In Library, open a post for **Transcript** and **Text on screen**, or use search and the category selector. A local classifier combines keyword scores and word frequencies from previously categorized posts. Uncertain predictions remain unclassified. Imported categories, existing transcripts and personal tags are preserved.

The worker stores results in the social catalog, checks file changes on restart and retries failed steps with backoff. `docker compose logs --tail 20 analysis` shows processing counts. To check completed and pending work without displaying content, run

```sh
docker compose exec -T analysis python3 -c 'import sqlite3; db=sqlite3.connect("/library/catalog.sqlite"); print(db.execute("SELECT count(*),sum(a.updated>0),sum(a.retry_after>0) FROM posts p LEFT JOIN analysis a ON p.id=a.post_id WHERE p.state=?",("ready",)).fetchone())'
```

### Optional import from Social Video Inbox

Run `python3 import_social.py --audit --source /pb/pb_data` on a read-only mount of the old PocketBase data **including storage**. This prints counts and sizes. The importer selects post and asset fields only. Its export stream can contain private media and text. Keep it on trusted machines and use an encrypted pipe for transfers.

For an approved migration, stop both Muninn services and pipe the source's `python3 import_social.py --export --source /pb/pb_data` into the following command from the staged Muninn deployment directory. Use `--metadata-only` on export to omit media.

```sh
docker compose run --rm --no-deps -T -v "$PWD/import_social.py:/import_social.py:ro" --entrypoint python3 web /import_social.py --import
```

Restart with `docker compose up -d web analysis`. The importer merges saved and liked labels by provider post ID, preserves existing downloads, imports available transcripts and categories, and ignores account tables. It checks SHA-256 digests for exported attachments, including slides and their MP3 or M4A audio. Import is a snapshot. Later changes on the old service do not automatically replicate to Muninn.

After an import, `cutover.py --export` produces a final inventory from a read-only PocketBase database. Pipe it privately to `cutover.py --verify --deep` in the Muninn web container to check source identities, labels, local file references and MP4 checksums. Run with `--apply` on the receiving side to reconcile Mealie draft or skip records and the original category dictionaries in one transaction. Reconcile from a frozen database at retirement. Do not copy login sessions, credentials or user tables.

## Operations

```sh
docker compose ps
docker compose exec -T web python3 /tailnet.py --check
sudo tailscale serve status
```

To stop only this deployment while retaining its library, run the following in the staged directory.

```sh
sudo tailscale serve --https=8444 off
docker compose down
```

The service uses a single shared owner session. Open tabs reset on restart. The server library and browser profile persist. The server starts signed out and declines optional YouTube cookies when offered in English or Danish. If signed-out Home has no recommendations, it shows a labeled recent capture. Native Mac updates and diagnostic export remain desktop-only. After upgrading from a previous build, reload the page or reopen the PWA.

### YouTube startup and helper updates

A new PWA watch tab includes its tab list in the open response. Explicit background opens queue the same preparation job as desktop. Watch status accepts `wait=1` during startup and waits up to 1.25 seconds for a notification that playback is ready or the job has finished. Cached files and ongoing playback keep the normal status path.

The persistent anonymous resolver checks one of yt-dlp's default clients first. If it cannot return playable tracks, Muninn runs the full anonymous lookup before considering an account retry. Signed-in playback retries, explicit request context settings and downloads keep their usual selection rules.

The server uses the yt-dlp package in its base image. The Mac ships a standalone helper and checks its private copy for updates daily. To opt in to faster starts on a Mac with Python and uv, create a private environment under Muninn's application data directory.

```sh
cd "$HOME/Library/Application Support/io.github.iarnvidr.muninn/bin"
uv venv --no-project --python 3.13 yt-dlp-runtime
uv pip install --only-binary=:all: --python yt-dlp-runtime/bin/python "yt-dlp[default]==$(./yt-dlp --version)"
ln -s "$(command -v uv)" yt-dlp-runtime/bin/uv
```

Restart Muninn after setup. The uv link opts into updating that environment after a successful managed helper update check. Version mismatches, missing packages or a broken environment fall back to the standalone helper. Removing the link disables synchronization. Move the environment out of the bin directory while the app is closed to revert to standalone playback.
