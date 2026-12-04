# See your Mac's YouTube in the PWA

This guide describes the owner's desktop-source setup for
<https://muninn-preview.ginnungagaps.xyz/app/>. It is not a phone or browser
proxy setup. You sign in to Authelia once, then use the PWA.

## How it works (six lines)

1. Muninn on your Mac captures the YouTube pages you browse.
2. Capture uses an in-process proxy and a signed-in webview.
3. Your YouTube session stays on the Mac; it is not copied to the gateway.
4. The PWA reads the Mac's captured Home and Subscriptions snapshots.
5. It reaches the Mac through the OptiPlex gateway over the tailnet.
6. The OptiPlex plays requested videos itself; playback needs no Mac session.

## What must be enabled

This is an owner/deployment prerequisite, not a phone/browser setting. It
requires the build containing PR #131; gateway configuration requires PR #130.
On the Mac, configure the app's launch
environment (for example its launch agent) with the opt-in listener variables
below. Do not expose the listener to the public internet.

```sh
export MUNINN_DESKTOP_REMOTE=bridge
export MUNINN_DESKTOP_REMOTE_BIND="$(tailscale ip -4):47875"
export MUNINN_DESKTOP_REMOTE_HOST="$(tailscale ip -4):47875"
export MUNINN_DESKTOP_REMOTE_TOKEN_FILE="$HOME/.config/muninn/desktop-remote-token"
mkdir -p -m 700 "$HOME/.config/muninn"
openssl rand -hex 32 > "$HOME/.config/muninn/desktop-remote-token"
chmod 600 "$HOME/.config/muninn/desktop-remote-token"
```

Set these variables in the persistent app-launch configuration; shell exports
only affect an app launched from that shell. The bind IP must be the Mac's
Tailscale IP. Add a Tailscale ACL allowing only the OptiPlex gateway to reach
port 47875. Configure the gateway deployment with `MUNINN_DESKTOP_UPSTREAM`
set to `http://<Mac-Tailscale-IP>:47875` and `MUNINN_DESKTOP_TOKEN_FILE` set to
the mounted secret file path. Keep the token file private and never share its
contents. The gateway variables are deployment-owner configuration; do not
put them in the PWA.

If authenticated `/api/session` reports `snapshot_indexes: maintenance_required`
or a snapshot returns `503` with `snapshot index pending`, fully quit Muninn,
then relaunch with `MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE=1` in its launch
environment. Wait for maintenance to finish and unset the variable for normal
launches. Check authenticated `GET /api/session` for `snapshot_indexes` status;
there is no separate public status endpoint.

## What you see

- **“No Home capture is available. Open Muninn on your Mac to refresh Home.”**
  and **“No Subscriptions capture is available. Open Muninn on your Mac to
  refresh Subscriptions.”** mean no saved snapshot exists.
- **“No items in this capture. Open Muninn on your Mac to refresh Home.”** and
  **“No items in this capture. Open Muninn on your Mac to refresh Subscriptions.”**
  mean the snapshot exists but has no items.
- **“Muninn is unreachable. Connect to Muninn on your Mac to check the Home
  capture.”** or **“Muninn is unreachable. Connect to Muninn on your Mac to
  check the Subscriptions capture.”** means the PWA could not check that capture.
  Wake the Mac, check its tailnet connection and listener, then retry.
- A displayed Home or Subscriptions feed is captured metadata, not a live
  browser session. Refresh by browsing the corresponding page on the Mac.

## Limits

A sleeping Mac or closed Muninn app cannot provide fresh snapshots. Captures
contain metadata; video playback is performed by the OptiPlex and does not use
the Mac's YouTube session. A YouTube bot-check encountered by the server while
obtaining video is a separate server-side problem; refreshing the Mac capture
will not necessarily resolve it.

The older device-proxy instructions in `PWA_CLIENT_CAPTURE.md` are superseded
for this desktop-source flow. Do not install a CA or configure a proxy on the
phone/browser for this setup.

## Live acceptance checklist

Use the owner account and capture evidence for each step:

1. Open the PWA URL and authenticate once with Authelia. Screenshot the loaded
   PWA and its signed-in state (do not include credentials).
2. Open **Home**. Screenshot the feed and enough visible items to identify it.
3. Open **Subscriptions**. Screenshot the feed and its visible items.
4. Search for a known title. Screenshot the query and matching result.
5. Tap a video and confirm it plays through the OptiPlex. Screenshot the player
   playing, without exposing session or secret data.
6. Confirm that video appears in **Library**. Screenshot the Library entry and
   completion/status indicator.
