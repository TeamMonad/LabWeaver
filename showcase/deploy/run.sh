#!/bin/sh
# cert-manager rotates the Secret in place; reload nginx on change so a
# renewed certificate takes effect without restarting the Pod.
set -eu

CFG=/etc/nginx/nginx.conf
CERT=/etc/tls/tls.crt
sum=$(sha256sum "$CERT" | awk '{print $1}')

(
    while true; do
        sleep 30
        cur=$(sha256sum "$CERT" 2>/dev/null | awk '{print $1}') || cur=""
        if [ -n "$cur" ] && [ "$cur" != "$sum" ]; then
            sum=$cur
            nginx -c "$CFG" -s reload 2>/dev/null || true
        fi
    done
) &

exec nginx -c "$CFG" -g 'daemon off;'
