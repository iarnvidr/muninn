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

These are owner/deployment settings, not settings on your phone or browser. The
remote listener is opt-in. Confirm the exact tailnet bind-address/port and
configuration names with the deployment's desktop-remote setup; the details
land after PR #131 merges. Do not expose the listener to the public internet.

1. On the Mac, enable the desktop remote listener using its tailnet address
   and port. Set its bearer secret **file path** in the listener configuration;
   create a private secret file with `openssl rand -hex 32 > file; chmod 600`
   (replace `file` with the configured path). Never put the secret in a URL or
   share it.
2. If a snapshot returns `503` with `index pending`, enable the covering-index
   maintenance flag `MUNINN_DESKTOP_REMOTE_INDEX_MAINTENANCE=1` and allow the
   index maintenance to complete. Turn it off again when no longer needed.
3. Add a Tailscale ACL permitting only the OptiPlex gateway to reach the Mac's
   listener port. Do not grant general tailnet access to the listener.
4. In the OptiPlex infrastructure deployment, set `MUNINN_DESKTOP_UPSTREAM`
   to the Mac listener address and `MUNINN_DESKTOP_TOKEN_FILE` to the mounted
   bearer-secret file path. Set these through the infra deploy, not in the PWA.

## What you see

- **“No Home capture is available. Open Muninn on your Mac to refresh Home.”**
  There is no usable captured Home snapshot yet. Open Muninn on the Mac and
  browse Home to refresh it, then reload the PWA.
- **“Desktop offline: ...”** (when shown) means the gateway could not reach the
  Mac source. Wake the Mac, open Muninn, check its tailnet connection and
  listener, then retry. The precise reason follows the label.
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
