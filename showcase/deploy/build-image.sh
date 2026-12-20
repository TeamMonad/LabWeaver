#!/usr/bin/env bash
# Build the immutable showcase image from whitelisted finished files only.
# Usage: build-image.sh [SRC_DIR] [--push]
#   SRC_DIR defaults to /var/tmp/lw-film/public (already-published whitelist).
# Only regular files at depth <= 2 matching the allowlist are copied;
# symlinks, dotfiles and everything else are rejected/ignored.
set -euo pipefail

SRC=${1:-/var/tmp/lw-film/public}
PUSH=0
[ "${2:-}" = "--push" ] && PUSH=1
HERE=$(cd "$(dirname "$0")" && pwd)

[ -d "$SRC" ] || { echo "missing source dir: $SRC" >&2; exit 1; }
if [ -n "$(find "$SRC" -maxdepth 3 -type l -print -quit)" ]; then
    echo "source contains symlinks; refusing to build" >&2
    exit 1
fi
[ -f "$SRC/index.html" ] || { echo "missing $SRC/index.html" >&2; exit 1; }
find "$SRC" -maxdepth 3 -type f \( -name '*.mp4' -o -name '*.webm' \) | grep -q . \
    || { echo "no mp4/webm found in $SRC" >&2; exit 1; }

CTX=$(mktemp -d "${TMPDIR:-/var/tmp}/lw-showcase-build.XXXXXX")
trap 'rm -rf "$CTX"' EXIT
mkdir -p "$CTX/content"

# Whitelisted finished products only. Nothing else from SRC enters the image.
find "$SRC" -maxdepth 3 -type f \
    \( -name 'index.html' -o -name '*.html' -o -name '*.mp4' -o -name '*.webm' \
       -o -name '*.vtt' -o -name '*.pptx' -o -name '*.zip' \
       -o -name '*.png' -o -name '*.jpg' -o -name '*.jpeg' -o -name '*.svg' \
       -o -name '*.webp' -o -name '*.gif' -o -name '*.css' -o -name '*.js' \
       -o -name '*.woff2' -o -name '*.txt' -o -name '*.ico' \) \
    ! -name '.*' -print |
while IFS= read -r f; do
    rel=${f#"$SRC"/}
    mkdir -p "$CTX/content/$(dirname "$rel")"
    cp "$f" "$CTX/content/$rel"
done

cp "$HERE/nginx.conf" "$HERE/run.sh" "$CTX/"
cp "$HERE/Containerfile.showcase" "$CTX/Dockerfile"

STAMP=$(date -u +%Y%m%d%H%M%S)
SHORT=$(git -C "$HERE/../.." rev-parse --short HEAD 2>/dev/null || echo nogit)
TAG="harbor.labweaver.2018wzh.top/labweaver/showcase:${STAMP}-${SHORT}"

if [ -n "${LABWEAVER_BUILDX_BUILDER:-}" ]; then
    docker buildx build --builder "$LABWEAVER_BUILDX_BUILDER" \
        --load -t "$TAG" "$CTX"
else
    docker build -t "$TAG" "$CTX"
fi

if [ "$PUSH" = 1 ]; then
    docker push "$TAG"
    docker inspect --format='IMAGE={{index .RepoDigests 0}}' "$TAG"
else
    echo "built (not pushed): $TAG"
    echo "next: $0 $SRC --push, then showcase.py apply --image <tag>@sha256:<digest>"
fi
