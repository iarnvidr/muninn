# Muninn server + PWA (additive edition, YouTube and TikTok)

This is **another entry point**, not a replacement for the macOS app. `muninn-web`
uses the existing Rust `Core`, download workers, stores and HTTP media implementation.
It serves a separate installable client at `/app/`. Tauri, `/ui/`, `Service::start`,
`muninn-service`, desktop playback, native tabs, and the desktop release channel
are unchanged. There is no migration or automatic cutover.

## Included

- Single-owner server login with an access-token file exchanged for a revocable,
  24-hour HTTP-only session cookie; no token in URLs or browser storage.
- Server library, YouTube and TikTok video-URL download requests, queue status,
  retry/cancel, provider-specific captured feeds and the existing cache rules.
- Dedicated Patchright/Chromium source browser for YouTube and TikTok. The private
  capture bridge passes bounded JSON/HTML and tab encounters to the same Rust
  Core used by the macOS app. Both providers' media downloads occur in the
  native yt-dlp worker, **not** in the remote browser canvas.
- TikTok IDs use `tt_<numeric ID>`; old 11-character YouTube IDs are unchanged.
  A TikTok `@_` URL is a supported yt-dlp fallback when the creator handle was
  unavailable. Browser cookies are provider-scoped private files; Google
  cookies are never sent to TikTok or vice versa.
- Explicit **Save to device** transfers for completed server files. The metadata
  and full media Blob are committed atomically in IndexedDB. **Play local copy**
  uses only that persisted Blob, never an upstream or server streaming fallback.
- Installable, responsive shell sharing the native desktop navigation, stylesheet and library-card structure; offline device library, local playback position,
  copy-URL buttons and visible feed filters (no kind dropdown).
- Per-file device-copy limit of 512 MiB, cancellation, size validation, quota
  checks and user-requested persistent storage. Server downloads are not limited
  by this browser-copy limit.
- Docker/Compose example and tests in the existing Dagger `serverTests` and
  `javascript` checks. Source assets live in `ui/pwa/`, already included in
  source-scoped Dagger inputs and retained crate fingerprints.

## Local first run

From the repository checkout:

```sh
cargo build --locked -p muninn-server --bin muninn-web
mkdir -p "$HOME/.config/muninn-server"
target/debug/muninn-web --init-token "$HOME/.config/muninn-server/access-token"
target/debug/muninn-web \
  --token-file "$HOME/.config/muninn-server/access-token" \
  --data-dir "$HOME/.local/share/muninn-server" \
  --bind 127.0.0.1:47872
```

Open `http://127.0.0.1:47872/app/`. Enter the token stored in the file (use a local
editor to read it). The token generator creates a new file with Unix mode `0600`
and refuses to overwrite an existing file; the server never logs its value.
The core discovers/bootstrap-installs yt-dlp and related tools using its existing
logic. Initial requests can target public YouTube or TikTok videos; authenticated
desktop sessions are **not** copied to this server. Server Chromium maintains
its own optional YouTube and TikTok login state.

Use a **separate data directory**. Never run the desktop and server against the
same SQLite stores or actively written cache files. This initial version does
not synchronize a running macOS library, device metadata, credentials or tabs.

## Remote access and installation

Use an HTTPS reverse proxy or a private HTTPS network endpoint. Set the exact
public origin explicitly, for example:

```sh
muninn-web --bind 127.0.0.1:47872 \
  --origin https://muninn.example \
  --token-file /etc/muninn/access-token \
  --data-dir /var/lib/muninn
```

The proxy must preserve `Host: muninn.example`, terminate TLS and keep the backend
port private. Forwarded headers are not trusted. Mount at the origin root, **not**
a subpath: the client uses `/app/`, `/api/` and `/media/`. Only loopback development
origins allow HTTP; non-loopback listeners require a configured HTTPS origin.
The server is HTTP behind that trusted proxy; declaring an HTTPS origin does not
itself encrypt the backend socket.

Install from the browser's app/install menu. On iPhone, open the HTTPS URL in
Safari and use Share → Add to Home Screen. The shell service worker controls only
`/app/`; it cannot take control of the desktop's `/ui/` pages.

Browser storage is not a backup. The browser/OS can remove device copies or deny
persistent storage. Large transfers require free memory as well as storage in
this first implementation. Device transfers are **foreground-only**, have no
resume across page closure, and do not pretend to be reliable iOS background jobs.
A transfer is not playable until its complete file is durably stored. Unsupported
codecs produce an explicit error; no live stream is substituted.

## Container example

```sh
mkdir -m 700 -p deploy/secrets
(umask 077; openssl rand -hex 32 > deploy/secrets/muninn_web_token)
# The 0700 directory protects the host path; the read-only secret mount must
# be readable by the non-root container user, UID 10001.
chmod 0444 deploy/secrets/muninn_web_token
export MUNINN_WEB_ORIGIN=https://muninn.example
docker compose -f deploy/compose.server.yml up --build -d
```

Compose publishes only `127.0.0.1:47872`. Put your HTTPS reverse proxy on that host
in front of it. The named volume is initialized for UID 10001 and survives restarts.
Use a secured secret provider instead of a file for a production deployment.
The optional deployment lives in a separate private infrastructure repository
behind an identity perimeter; it requires both that login and Muninn's own
pairing token. The container image is built and checked by Dagger, with private
Patchright Chromium sandboxed as a non-root service, and should be pinned to a
verified immutable digest for rollout.

## Access boundary

The browser-facing adapter exposes only library/feed reads, cache requests,
retry/cancel/keep, authenticated video detail and Watch, playback reports, range
reads of completed files, and thumbnails. Requests use the shared Core
**in-process after authentication**, without opening an internal TCP server or
capture proxy. The core's original Host/token checks are left intact. The gateway
exposes same-origin Watch playlists and segments, not the native stream/HLS
routes, local-path imports, settings mutation, tool installation, native open
hooks, captured browser cookies, or proxy/CA state.

The PWA response contract does not forward upstream URL fields or emit
upstream links. Media and thumbnail links point to this server. Video detail
omits descriptions and raw comment documents. Cached top-level comments include
only author, publication text, body text, and like count; comment IDs and reply
metadata are not sent. Projected JSON replaces display
values containing explicit network URLs (including `//` and `www.` forms),
including titles, channel names and feed queries. This is not a filter for
obfuscated text or arbitrary domain names written as plain text.

Cached playback requires a successful sample decode and positive declared
local duration. The duration is not proof of the playable tail: reports that
could trigger cleanup also require a short decode around the reported position.
Unverified reports make no progress or cleanup changes and can be retried
(`503` with `Retry-After`); browser-supplied duration never sets the saved bound.

Login attempts and session counts are bounded. Exact Host and Origin checks plus
`X-Muninn-Client: pwa` protect mutations, including login/logout. No wildcard CORS.
Production cookies use `__Host-`, `Secure`, `HttpOnly` and `SameSite=Strict`.
Restarting the server invalidates sessions; replacing the access-token file and
restarting rotates credentials. Sign out clears both the current server session
and this browser's device copies. Cached shell assets contain no user data; API,
media, thumbnails and session responses are never put in the shell cache.

Offline device copies intentionally remain accessible on the device even when a
server session expires. Secure the device itself. Sign out while online to revoke
the session and erase local copies. This initial single-owner adapter has no
accounts, roles, sharing permissions, per-device quotas or multi-user isolation.

## Tests

```sh
cargo test --locked -p muninn-server --bin muninn-web
node --test ui/test/pwa.test.js
```

The existing Dagger checks automatically run both (server package tests include
its binaries; JavaScript tests include `ui/test/*.test.js`). Security tests cover
Host/Origin/CSRF, public shell vs private API, cookie revocation, login throttling,
URL-token rejection, route isolation and incomplete-media refusal. Client tests
cover safe URLs, manifest/scope, bounded complete copies and service-worker cache
exclusions. Native iPhone installation and Safari codec compatibility still need
hardware acceptance before treating this as a production release.

### Provider limitations and acceptance

The TikTok parser recognizes item-list responses and the site's HTML hydration
scripts. Provider layouts and anti-bot handling change independently of Muninn;
synthetic capture tests cannot guarantee that a live authenticated TikTok feed
will load from the production host. A manual acceptance pass must sign into
the private browser, capture a TikTok feed, queue a video, verify a completed
MP4, transfer it to iPhone/PWA, play offline, and confirm that upstream video
traffic is blocked in the browsing canvas. Login and region-restricted media
may require an active server-side account. The TikTok feed thumbnail URL is
recorded but not automatically fetched from an untrusted, redirecting CDN.

Still deferred: full desktop feature/graph parity, automatic desktop-server
synchronization, resumable transfers, device-independent playback history and
background notifications. The native macOS app continues to work independently;
its TikTok interception uses a **separate name-constrained CA** so existing
YouTube trust does not need to be replaced.

## Optional macOS desktop bridge

The standalone server's browser login is not used for desktop access. Set
`MUNINN_DESKTOP_REMOTE=bridge` in the Mac app's environment to allow the trusted
OptiPlex gateway to reach the running desktop Core. The bridge has no browser
shell or login, and does not accept cookies, URL credentials, or identity headers.

- Set `MUNINN_DESKTOP_REMOTE_BIND` to the Mac's Tailscale IP (from `tailscale ip`)
  and a fixed port. The address must be assigned to an active `utun` interface.
  The bridge pins the socket to that interface index before binding, using
  Darwin's `IP_BOUND_IF` (IPv4) or `IPV6_BOUND_IF` (IPv6). macOS does not tell
  Muninn which VPN owns the tunnel: the operator must verify it is Tailscale,
  not another VPN. Restrict the port to the gateway in tailnet policy; do not
  expose it through Tailscale Serve or Funnel.
- Set `MUNINN_DESKTOP_REMOTE_HOST` to the exact Host the gateway sends (including
  a port when present). Set `MUNINN_DESKTOP_REMOTE_TOKEN_FILE` to a regular,
  owner-only `0600` file without an extended ACL, in a directory controlled by
  the desktop user. The random bearer must be distinct from the Core token.
- Keep browser authentication and CSRF checks at the gateway. Send the desktop
  credential only as `Authorization: Bearer …`; do not forward browser cookies,
  credentials, or Origin. Replace or delete the file to revoke authorization
  for new requests within two seconds; already authorized streams may finish.

Initial credential validation runs off the desktop setup thread. If validation
fails or times out, or the interface/socket cannot be bound, the bridge stays
inactive; the loopback API, `service.json`, Core token and capture proxy are
unchanged. The bridge reports cached tool status, omits raw downloader
diagnostics, builds links only from public IDs or fixed provider pages, and
redacts either credential if it appears in exported text.

Bridge reads of `/api/entries`, `/api/library`, `/api/jobs`, `/api/feeds` and
individual feed snapshots accept `limit` (default 200, maximum 500) and `offset`
(default 0, maximum 1,000,000). Snapshot pagination applies to `items`.
Responses keep their list shape and include `X-Page-Limit`, `X-Page-Offset`, and
`X-Next-Offset` when another page is available. The bridge runs JSON API work
outside the shared HTTP workers, with four in flight; a two-second queue wait
returns `503` with `Retry-After`. JSON responses are limited to 16 MiB. Local
API response bodies and query handling are unchanged.

Live snapshot index builds have a 250 ms SQLite progress deadline. If the
build is interrupted, the bridge stops trying and snapshot endpoints return
`503` with `snapshot index pending: run the desktop maintenance action`. The
authenticated bridge `/api/session` reports `snapshot_indexes` as `pending`,
`ready`, or `maintenance_required`. Other routes remain available.

To run maintenance, fully quit Muninn (Cmd+Q; closing the window isn't enough)
and relaunch the macOS app with its usual bridge configuration plus
`MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE=1`. This opt-in launch may take up to
30 seconds of index work before the capture proxy, worker threads, or HTTP
listeners start. Check the bridge session status after launch. Unset the
maintenance variable for normal launches. The indexes do not change the
content database's schema version.

For desktop bridge media requests, the `range` log field records parsed
byte-range values (or `null`), never the raw `Range` header. Local media and
HLS diagnostics retain their existing raw `range` field.
