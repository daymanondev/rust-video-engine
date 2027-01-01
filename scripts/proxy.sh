#!/bin/bash
# Build a sibling file atomically. Existing sidecars are left untouched.
set -euo pipefail
src="${1:?Expected a local video path}"
test -f "$src"
out="$src.proxy.mp4"
if [ -e "$out" ]; then
  echo "Existing proxy left untouched: $out" >&2
  exit 1
fi
tmp=$(mktemp "${out}.XXXXXX")
trap 'rm -- "$tmp"' EXIT
ffmpeg -v error -nostdin -y -i "$src" -map 0:v:0 -an -vf "scale=trunc(iw/4)*2:trunc(ih/4)*2" \
  -fps_mode passthrough -c:v h264_videotoolbox -b:v 1600k -g 15 -bf 0 \
  -colorspace bt709 -color_range tv -f mp4 "$tmp"
ln "$tmp" "$out"
