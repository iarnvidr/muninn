# Use your desktop's YouTube captures in the PWA

This guide describes a desktop-source setup for
<https://<your-preview-host>/app/>. It is not a phone or browser
proxy setup. Sign in to <your-sso-provider> once, then use the PWA.

## How it works (six lines)

1. Muninn on your desktop captures the YouTube pages you browse.
2. Capture uses an in-process proxy and a signed-in webview.
3. Your YouTube session stays on the desktop; it is not copied to the gateway.
4. The PWA reads the desktop's captured Home and Subscriptions snapshots.
5. It reaches the desktop through the gateway over your private network.
6. The gateway proxies desktop metadata and thumbnails only; video playback uses the gateway’s server-side YouTube path, not the desktop listener or its session.

## What must be enabled

This deployment requires the desktop build containing PR #131 (listener) and
the gateway build containing PR #130. Do not expose the listener to the public
internet.

1. Create the shared bearer token on the desktop before configuring either
   service:

   ```sh
   mkdir -p "$HOME/Library/Application Support/Muninn" && umask 077 && openssl rand -hex 32 > "$HOME/Library/Application Support/Muninn/desktop-remote-token"
   ```

2. Set the desktop app's launch environment in Terminal. Substitute the
current Tailscale IPv4 address for `<desktop-tailnet-IP>`; the listener requires
a nonzero port and a Tailscale bind address. Port 47875 is an example fixed
port. Quote the token path, replacing `<you>` with your macOS username.
Replace each whole quoted address placeholder, including quotes, with your real
address (for example `launchctl setenv NAME '100.64.0.1:47875'`):

   ```sh
   launchctl setenv MUNINN_DESKTOP_REMOTE bridge
   launchctl setenv MUNINN_DESKTOP_REMOTE_BIND '<desktop-tailnet-IP>:47875'
   launchctl setenv MUNINN_DESKTOP_REMOTE_HOST '<desktop-tailnet-IP>:47875'
   launchctl setenv MUNINN_DESKTOP_REMOTE_TOKEN_FILE "/Users/<you>/Library/Application Support/Muninn/desktop-remote-token"
   ```

   These settings last until logout or reboot. To persist them across logins,
   use this LaunchAgent option instead; it runs the same commands at each login
   (`RunAtLoad`). Save as `~/Library/LaunchAgents/io.muninn.desktop-remote-env.plist`.
   Replace the address and username placeholders with your values; these settings
   contain no secrets.

   ```xml
   <?xml version="1.0" encoding="UTF-8"?>
   <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
   <plist version="1.0">
   <dict>
     <key>Label</key><string>io.muninn.desktop-remote-env</string>
     <key>ProgramArguments</key>
     <array>
       <string>/bin/sh</string><string>-c</string>
       <string>/bin/launchctl setenv MUNINN_DESKTOP_REMOTE bridge &amp;&amp; /bin/launchctl setenv MUNINN_DESKTOP_REMOTE_BIND '&lt;desktop-tailnet-IP&gt;:47875' &amp;&amp; /bin/launchctl setenv MUNINN_DESKTOP_REMOTE_HOST '&lt;desktop-tailnet-IP&gt;:47875' &amp;&amp; /bin/launchctl setenv MUNINN_DESKTOP_REMOTE_TOKEN_FILE '/Users/&lt;you&gt;/Library/Application Support/Muninn/desktop-remote-token'</string>
     </array>
     <key>RunAtLoad</key><true/>
   </dict>
   </plist>
   ```

   Load it with `launchctl load ~/Library/LaunchAgents/io.muninn.desktop-remote-env.plist`.
   Verify each setting with `launchctl getenv NAME`, substituting each variable
   name. Quit Muninn completely, then reopen it from Finder or the Dock.

3. Configure the gateway deployment with:

   | Variable | Value | Meaning |
   |---|---|---|
   | `MUNINN_DESKTOP_URL` | `http://<desktop-tailnet-IP>:47875` | Desktop listener upstream URL |
   | `MUNINN_DESKTOP_TOKEN_FILE` | Path to mounted token file | File containing the same bearer, kept private |

4. Add a tailnet ACL permitting only the gateway host/device to connect to the
desktop's listener address and port. Do not use Serve or Funnel. Keep the token
private and never put gateway settings in the PWA.

A snapshot request can return `503` in either of two distinct index states:

- `snapshot index pending` means the index is still building. This is transient;
  wait briefly and retry the snapshot request.
- `snapshot index pending: run the desktop maintenance action` means index
  building was interrupted and maintenance is required. Fully quit Muninn, then
  relaunch it once with `MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE=1` in its launch
  environment. Wait for maintenance to finish, then unset the variable for
  normal launches.

Authenticated `GET /desktop/api/session` reports `snapshot_indexes` as
`pending` (indexes are still building), `ready` (indexes are available), or
`maintenance_required` (index building was interrupted; run maintenance). The
PWA gateway does not expose this session route. Query it directly from a
terminal on a tailnet device using the bearer in the token file (replace the
quoted host placeholder with the desktop tailnet host and port):

```sh
curl -H "Authorization: Bearer $(cat "$HOME/Library/Application Support/Muninn/desktop-remote-token")" \
  'http://<desktop-tailnet-host>:47875/desktop/api/session'
```

For a one-time maintenance launch, set the desktop user's launch environment,
fully quit and reopen Muninn, and wait for maintenance to finish:

```sh
launchctl setenv MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE 1
```

Then remove the setting, fully quit Muninn, and reopen it for normal operation:

```sh
launchctl unsetenv MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE
```

## What you see

- If no Home snapshot exists, the PWA displays exactly: “No Home capture is
  available. Open Muninn on your Mac to refresh Home.”
- If no Subscriptions snapshot exists, the PWA displays exactly: “No
  Subscriptions capture is available. Open Muninn on your Mac to refresh
  Subscriptions.”
- If a snapshot exists but contains no items, it displays exactly: “No items in
  this capture. Open Muninn on your Mac to refresh <Home|Subscriptions>.” This
  empty-capture message is distinct from the missing-snapshot message.
- If the PWA cannot reach Muninn while offline, it reports that Muninn is
  unreachable and asks you to connect to Muninn on your Mac to check the
  relevant capture. Wake the desktop, check its network connection and listener,
  then retry.
- A displayed Home or Subscriptions feed is captured metadata, not a live
  browser session. Refresh by browsing the corresponding page on the desktop.

## Limits

A sleeping desktop or closed Muninn app cannot provide fresh snapshots. Captures
contain metadata; the gateway proxies desktop metadata and thumbnails only.
Video playback uses the gateway's server-side YouTube path, not the desktop
listener or its session. A YouTube bot-check encountered by the server while
obtaining video is a separate server-side problem; refreshing the desktop capture
will not necessarily resolve it.

The older device-proxy instructions in `PWA_CLIENT_CAPTURE.md` are superseded
for this desktop-source flow. Do not install a CA or configure a proxy on the
phone/browser for this setup.

## Live acceptance checklist

Use an authorized account and capture evidence for each step:

1. Open the PWA URL and authenticate once with <your-sso-provider>. Screenshot the loaded
   PWA and its signed-in state (do not include credentials).
2. Open **Home**. Screenshot the feed and enough visible items to identify it.
3. Open **Subscriptions**. Screenshot the feed and its visible items.
4. In the sidebar discovery search labeled **Search videos and creators**, type
   a known title and press **YouTube**. This is live provider search, not a
   captured-feed search or the server search. Screenshot the query and results.
   Check search wiring in `server-preview/gateway.py` and `ui/pwa/app.js`: if
   search through the desktop source is supported, say so; otherwise this is
   the server-side search.
5. To add a video to **Library**, use the **Add a video** form: paste its URL
   into **YouTube or TikTok URL** (placeholder: “Paste a YouTube or TikTok video
   URL”), choose a quality (360p, 720p, 1080p, or Audio), and press **Download**.
   Wait for completion, then use **Search Muninn** and its **Search** button to
   find it via the server’s `/api/search`; finally open **Library**. Playing a
   video from Home or Subscriptions alone does not add it to Library.
6. Open **Library** and confirm the video appears with its completion/status
   indicator. Screenshot the Library entry.
