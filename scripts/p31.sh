#!/bin/bash
# Run locally on macOS with a private reference input. A full checkout is
# needed to build the P3 baseline. Keep generated media outside source control.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass an absolute path to the 3305-frame reference clip}"
out="${2:-bench/p31-replay}"
test -f "$src"
test ! -e "$out" || { echo "Choose a fresh output directory" >&2; exit 1; }
mkdir -p .local "$out"
work=$(mktemp -d .local/p31.XXXXXX)
echo "Keeping private media in $work"
unset RVE_NATIVE
export RVE_DECODER=cpu
mkdir -p "$work"/{old,compact,prepared}
git archive b6605c1 | tar -x -C "$work/old"
cargo build --release --locked --manifest-path "$work/old/Cargo.toml" --target-dir "$work/old/target"
base="$work/old/target/release/rust-video-engine"
cargo build --release --locked
bin=target/release/rust-video-engine
clip="$work/sample.mp4"
small="$work/compact/sample.mp4"
full="$work/prepared/sample.mp4"
stress="$work/4k-hevc.mp4"
cp "$src" "$clip"
scripts/proxy.sh "$clip"
for path in "$small" "$full"; do
  cp -p "$clip" "$path"
  cp -p "$clip.proxy.mp4" "$path.proxy.mp4"
done
ffmpeg -v error -nostdin -i "$clip" -map 0:v:0 -frames:v 360 -an -vf scale=2160:3840 \
  -c:v hevc_videotoolbox -allow_sw 0 -g 60 -b:v 14M -tag:v hvc1 -colorspace bt709 -color_range tv "$stress"
/usr/bin/time -l "$bin" prepare-compact "$small" >"$out/prepare.txt" 2>&1
/usr/bin/time -l "$bin" prepare "$full" >"$out/intra.txt" 2>&1
for mode in before after final plain; do
  case "$mode" in
    before) tool=$base input=$clip ;;
    plain) tool=$bin input=$clip ;;
    after) tool=$bin input=$small ;;
    final) tool=$bin input=$full ;;
  esac
  for i in 1 2 3; do
    dest="$out/$mode-$i"
    mkdir "$dest"
    echo "$dest"
    /usr/bin/time -l "$tool" interaction "$input" "$dest" 2>"$dest/resource.log"
    /usr/bin/time -l "$tool" smoke "$input" >"$dest/window.txt" 2>&1
    if [ "$mode" = final ]; then
      "$bin" surfaces "$clip" "$out/h264-$i" >"$dest/h264.txt"
      "$bin" surfaces "$stress" "$out/hevc-$i" >"$dest/hevc.txt"
    fi
  done
done
python3 scripts/p31_report.py "$out"
