#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass an absolute path to the 3305-frame sample}"
out=${2:-bench}
mkdir -p "$out" .local
cargo build --locked --release
bin=target/release/rust-video-engine
ffmpeg -v error -y -hwaccel videotoolbox -hwaccel_output_format videotoolbox_vld -i "$src" \
  -map 0:v:0 -c:v h264_videotoolbox -allow_sw 0 -vf scale_vt=w=540:h=960 \
  -b:v 1600k -g 15 -bf 0 -colorspace bt709 -color_range tv .local/proxy.mp4
for run in 1 2 3; do
  for name in source proxy; do
    input="$src"
    if [ "$name" = proxy ]; then input=.local/proxy.mp4; fi
    dest="$out/$name-$run"
    mkdir -p "$dest"
    echo "$dest"
    /usr/bin/time -l "$bin" bench "$input" "$dest" 2>"$dest/resource.log" || { cat "$dest/resource.log"; exit 1; }
  done
done
for name in source proxy; do
  input="$src"
  if [ "$name" = proxy ]; then input=.local/proxy.mp4; fi
  "$bin" verify "$input" ".local/$name" | tee "$out/$name-verify.txt"
done
