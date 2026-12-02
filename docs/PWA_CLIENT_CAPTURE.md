# Client-side Browse through the native capture proxy

This is the replacement path for the rejected remote-browser preview (#121).
The desktop app and server use the same Rust CONNECT/TLS capture proxy,
content parsers, cache and download workers. The user's own browser renders
provider pages and holds its own provider session. The PWA reads captured
feeds and transfers complete media into device storage before playing it.

## Current development transport

The server starts a separate provider-only CONNECT listener at container
loopback 127.0.0.1:47874. No Traefik route or Docker host port publishes it.
It rejects non-provider CONNECTs, non-443 ports and plain HTTP. The existing
Authelia boundary continues to protect the PWA, feeds, library and transfers.
The former remote-browser endpoints return 410 in client-proxy mode. The old
browser is retained behind the explicit legacy test mode during migration;
do not enable that mode in production.

A standalone PWA cannot configure a device proxy or install a CA. A first
private desktop transport is provided for testing with the owner's existing
SSH access to the OptiPlex Docker host. It does not configure the device
automatically. Use the existing verified SSH host key and account. Do not
disable host-key checks or publish the container listener.

1. With the new image running, retrieve the two **public** CA certificates
   using your existing authenticated SSH access. The files are
   /var/lib/muninn/ca/ca.pem and /var/lib/muninn/ca/tiktok/ca.pem inside
   muninn-preview. Never export ca-key.pem or browser credentials.
   Verify the certificate fingerprints using the trusted SSH session.
2. Run `python3 server-preview/client_proxy.py --listen YOUR_SSH_HOST`
   on the browsing device (macOS/Linux with Python and OpenSSH).
   The helper listens on loopback only and provides a provider-specific PAC
   at http://127.0.0.1:47875/proxy.pac. Configure the browser's proxy settings
   or a dedicated profile with that PAC. It never falls back to DIRECT for
   selected provider hosts if the capture proxy fails.
3. Trust the two verified name-constrained roots in the chosen client profile
   for TLS, explicitly and with user consent. Do not disable certificate checks.
   Remove that trust and proxy configuration when not using Muninn.
4. Open YouTube/TikTok through the normal browser. Google account sign-in
   traffic bypasses interception; provider video hosts are blocked as in
   Muninn's desktop proxy. Return to the PWA to inspect the captured feed,
   select a video, download and save a complete device copy.

The explicit PWA handoff route `/app/?open=<encoded-provider-video-url>`
validates the video ID and prefills the existing download form; it never
queues an operation merely because someone followed a link.

## Not yet accepted

The SSH helper is a private desktop integration, not the finished mobile
or standalone installed-PWA solution. iOS cannot run this local relay as a
PWA. A secure device-network proxy integration and browser-side selection
handoff are still required. Private provider download cookies need a scoped,
consented integration; never reuse stale remote-browser credentials or
silently export an entire cookie jar.

Before merging/deploying: verify provider-only proxy TLS captures for both
providers, client browser navigation, private authentication, PWA feed updates,
selection-to-cache and complete device playback; update infrastructure
verification to test the proxy path instead of launching Chromium, retaining
signature, health, authentication, rollback and data checks. Do not count
external provider links or a server health response as end-to-end acceptance.
