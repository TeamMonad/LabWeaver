#!/bin/sh
# Seed the native pi provider/model defaults into the Agent's private config
# volume on first start. The whole models.json is copied only when absent, so
# the user's own edits (including a literal API key) always win.
set -eu
agent_dir=${PI_CODING_AGENT_DIR:-/var/lib/labweaver/pi-config}
mkdir -p "$agent_dir"
for name in models.json settings.json; do
    if [ ! -e "$agent_dir/$name" ]; then
        cp "/opt/labweaver/pi-defaults/$name" "$agent_dir/$name"
    fi
done
chown -R 1000:1000 "$agent_dir"
exec lw-runtime serve
