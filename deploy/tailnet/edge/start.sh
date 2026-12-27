#!/bin/sh
set -eu
umask 077
export PEER="$(getent hosts homeserver-traefik-1 | awk 'NR==1 {print $1}')"
case "$PEER" in ''|*[!0-9.]*) exit 1 ;; esac
case "$EDGE_HOST:$PRIVATE_HOST" in *[!a-z0-9.:-]*) exit 1 ;; esac
case "$EDGE_OWNER" in ''|*[!A-Za-z0-9_.@+-]*) exit 1 ;; esac
case "$TAILNET_LOGIN" in ''|*[!A-Za-z0-9_.@+-]*) exit 1 ;; esac
envsubst '$PEER $EDGE_HOST $EDGE_OWNER $TAILNET_LOGIN $PRIVATE_HOST' </edge/nginx.conf >/tmp/nginx.conf
exec nginx -c /tmp/nginx.conf -g 'daemon off;'
