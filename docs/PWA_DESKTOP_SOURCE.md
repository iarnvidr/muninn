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
6. The gateway plays requested videos itself; playback needs no desktop session.

## What must be enabled

This is a deployment prerequisite, not a phone/browser setting. It
requires the build containing PR #131; gateway configuration requires PR #130.
On the desktop, configure the app's launch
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
only affect an app launched from that shell. The bind IP must be the desktop's
Tailscale IP. Add a Tailscale ACL allowing only the gateway to reach port 47875.
Configure the gateway deployment with `MUNINN_DESKTOP_UPSTREAM`
set to `http://<desktop-tailnet-IP>:47875` and `MUNINN_DESKTOP_TOKEN_FILE` set to
the mounted secret file path. Keep the token file private and never share its
contents. The gateway variables are deployment configuration; do not put them
in the PWA.

If authenticated `/api/session` reports `snapshot_indexes: maintenance_required`
or a snapshot returns `503` with `snapshot index pending`, fully quit Muninn,
then relaunch with `MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE=1` in its launch
environment. Wait for maintenance to finish and unset the variable for normal
launches. Check authenticated `GET /api/session` for `snapshot_indexes` status;
there is no separate public status endpoint.

## What you see

- **“No Home capture is available. Open Muninn on your desktop to refresh Home.”**
  and **“No Subscriptions capture is available. Open Muninn on your desktop to
  refresh Subscriptions.”** mean no saved snapshot exists.
- **“No items in this capture. Open Muninn on your desktop to refresh Home.”** and
  **“No items in this capture. Open Muninn on your desktop to refresh Subscriptions.”**
  mean the snapshot exists but has no items.
- **“Muninn is unreachable. Connect to Muninn on your desktop to check the Home
  capture.”** or **“Muninn is unreachable. Connect to Muninn on your desktop to
  check the Subscriptions capture.”** means the PWA could not check that capture.
  Wake the desktop, check its network connection and listener, then retry.
- A displayed Home or Subscriptions feed is captured metadata, not a live
  browser session. Refresh by browsing the corresponding page on the desktop.

## Limits

A sleeping desktop or closed Muninn app cannot provide fresh snapshots. Captures
contain metadata; video playback is performed by the gateway and does not use
the desktop's YouTube session. A YouTube bot-check encountered by the server while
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
4. Search for a known title. Screenshot the query and matching result.
5. Tap a video and confirm it plays through the gateway. Screenshot the player
   playing, without exposing session or secret data.
6. Confirm that video appears in **Library**. Screenshot the Library entry and
   completion/status indicator.
