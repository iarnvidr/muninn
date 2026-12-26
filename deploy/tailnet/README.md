# Muninn on a private tailnet

This optional deployment runs the ordinary `muninn-service` binary from Muninn 0.2.39. It serves the desktop HTML, JavaScript and CSS at `/ui/`. A small adapter connects the desktop tab commands to the server and renders Browse with the original Muninn video cards. The Mac app and its release process are unchanged.

## How it works

- Tailscale Serve terminates HTTPS on a dedicated port and forwards requests to a private Unix socket. The adapter checks the exact Tailscale login, Host, and write Origin. The service token never goes to the PWA. The string `tailnet` in the UI is a fixed request marker.
- The Rust service listens on container loopback. Server-side Chromium uses the native capture proxy to fetch YouTube pages. Browse returns bounded video metadata from the matching feed, supplemented by public video links when needed. The client renders ordinary HTML with same-origin thumbnails. Search, pagination and navigation use named actions. Typing, scrolling and selection stay local. Opening a video hands it to the original Muninn player.
- Muninn handles search, feed parsing, cache rules, downloading, processing, comments, playback and byte ranges on the server. Online search in the desktop Search page uses its original server-side yt-dlp implementation. The YouTube tab and feed refresh use Chromium through the native proxy.
- A dedicated Docker volume holds the server profile, local CA, SQLite data and downloads. The PWA caches static assets only. It needs a connection for browsing and playback. No client certificate, device proxy, desktop listener or Mac session is required.

## Deploy from a clean source archive

On the target Linux host with Docker Compose and Tailscale, choose a free HTTPS port in `tailscale serve status`. Use a new directory outside the unzipped source tree. Run from the repository root.

```sh
sh deploy/tailnet/stage.sh "$HOME/muninn-pwa-test"
cd "$HOME/muninn-pwa-test"
umask 077
printf 'PUBLIC_HOST=%s:8444\nTAILNET_LOGIN=%s\n' 'HOST.TAILNET.ts.net' 'OWNER_LOGIN' > .env
```

Replace the example host with the lowercase full MagicDNS name and set the exact owner login shown by Tailscale. Keep the parent directory private. Never publish a Docker port, use Funnel or share the socket. The login header is trustworthy only on this private Tailscale Serve path. Keep Chromium sandboxing and the supplied seccomp profile enabled.

```sh
docker compose build web
docker compose run --rm --no-deps -T -v "$PWD/test_tailnet.py:/test_tailnet.py:ro" --entrypoint python3 web /test_tailnet.py
docker compose up -d --wait
sudo tailscale serve --bg --https=8444 "unix:$PWD/state/socket/muninn.sock"
```

Open `https://HOST.TAILNET.ts.net:8444/ui/` on an owner device with Tailscale connected. Use the browser's Install option or Safari's Add to Home Screen. Enter a YouTube URL in Browse, or open Search and press Enter to search online. Check Feeds after browsing and Library after a download.

## Using Muninn on a phone

The PWA moves navigation to the bottom on phones and to the side in short landscape windows. Use the tab count to switch, add or close YouTube tabs. Tap the active section again to scroll to the top. Drag a sheet down by its title to dismiss it.

Browse accepts searches and YouTube links. The menu beside a result can open it in the background or request a protected 480p copy on the server. Tap the mini-player to return to playback. The magnifying glass searches the library as you type. Tap **YouTube** to search online. **More** includes the YouTube account, Rules and Settings.

## Connect YouTube

1. Open Browse and choose **Sign in to YouTube**. The account control in Settings opens the same window. For the first sign-in, use a computer with a physical keyboard and allow the pop-up.
2. Complete Google's sign-in and any device confirmation in the temporary Chrome window. The account is shared by this owner's Muninn clients. Select **Done** once YouTube has opened.
3. Muninn closes the window, reopens the profile for capture, checks the signed-in state on YouTube Home, and requests Subscriptions. Browse updates its cards automatically. Choose **Manage account** to open the server session again, including to sign out in YouTube. Closing a window only ends the interactive connection.

The login window is a separate, temporary remote display on the server. It belongs exclusively to the server's Chrome process. Google sign-in traffic goes directly to Google outside the capture proxy. X11 and VNC have no published ports. The same owner and exact HTTPS Origin checks protect the WebSocket. The display is removed on disconnection or after 10 minutes. Clipboard forwarding is off. Ordinary Browse uses local HTML cards.

The server's Chrome profile lives at `/var/lib/muninn/tailnet-browser` inside the private library volume. Keep that volume and its backups private. Do not copy browser profiles or export cookies. Removing the volume removes the login as well as downloaded content. Google can expire or challenge a saved login. Sign in again in that case. The login is used for feed capture. It does not grant yt-dlp account-only downloads.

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
