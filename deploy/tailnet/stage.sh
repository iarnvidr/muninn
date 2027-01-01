#!/bin/sh
# Stage a new deployment outside the checkout. Never copy a .git directory,
# credentials, local caches, or service data into the Docker build context.
set -eu
[ "$#" -eq 1 ] || { echo "Usage: sh deploy/tailnet/stage.sh NEW_DIRECTORY" >&2; exit 2; }
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
umask 077
mkdir "$1"
out=$(CDPATH= cd -- "$1" && pwd)
case "$out/" in "$root/"*) echo 'Choose a directory outside the source tree' >&2; exit 2;; esac
mkdir "$out/state"
sudo install -d -m 700 -o 10001 -g 10001 "$out/state/socket"
umask 022
cd "$root"
cp deploy/tailnet/Dockerfile deploy/tailnet/.dockerignore deploy/tailnet/compose.yml \
   deploy/tailnet/tailnet.py deploy/tailnet/tabs.py deploy/tailnet/signin.py deploy/tailnet/test_tailnet.py "$out/"
cp server-preview/chromium-seccomp.json "$out/"
cp deploy/tailnet/social.py deploy/tailnet/test_social.py deploy/tailnet/import_social.py "$out/"
cp deploy/tailnet/worker.py deploy/tailnet/Dockerfile.analysis deploy/tailnet/test_worker.py "$out/"
cp deploy/tailnet/cutover.py "$out/"
cp -R deploy/tailnet/static "$out/"
cp src-tauri/youtube-consent.js "$out/static/"
cp deploy/tailnet/compose.public.yml "$out/"
cp -R deploy/tailnet/edge "$out/"
mkdir "$out/src"
cp -R Cargo.toml Cargo.lock rust-toolchain.toml crates core ui src-tauri shell LICENSE THIRD_PARTY_NOTICES.md app-icon.svg "$out/src/"
echo "Staged Muninn at $out. Configure .env before starting Compose."
