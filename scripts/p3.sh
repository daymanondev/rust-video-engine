#!/bin/bash
# Local macOS only. The baseline comes from the same repository's pre-P3 tree.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Absolute path to 3305-frame reference video}"
out="${2:-bench/p3-local}"
test -f "$src"
test ! -e "$out" || { echo "Choose a fresh output directory" >&2; exit 1; }
mkdir -p .local "$out"
work=$(mktemp -d .local/p3.XXXXXX)
echo "Keeping private fixtures and baseline in $work"
export RVE_DECODER=cpu
mkdir "$work/old"
git archive 309cf2d | tar -x -C "$work/old"
cargo build --release --locked
bin=target/release/rust-video-engine
cargo build --release --locked --manifest-path "$work/old/Cargo.toml" --target-dir "$work/old/target"
base="$work/old/target/release/rust-video-engine"
clip="$work/sample.mp4"
stress="$work/4k-hevc.mp4"
cp "$src" "$clip"
scripts/proxy.sh "$clip"
ffmpeg -v error -nostdin -i "$clip" -map 0:v:0 -frames:v 360 -an -vf scale=2160:3840 \
  -c:v hevc_videotoolbox -allow_sw 0 -g 60 -b:v 14M -tag:v hvc1 -colorspace bt709 -color_range tv "$stress"
for i in 1 2 3; do
  for mode in base vt cpu4k vt4k interaction; do
    dest="$out/$mode-$i"
    mkdir "$dest"
    tool=$bin input=$clip decoder=cpu cmd=bench
    case "$mode" in
      base) tool=$base ;;
      vt) decoder=vt ;;
      cpu4k) input=$stress ;;
      vt4k) input=$stress decoder=vt ;;
      interaction) cmd=interaction ;;
    esac
    echo "$dest"
    RVE_DECODER=$decoder /usr/bin/time -l "$tool" "$cmd" "$input" "$dest" 2>"$dest/resource.log" || {
      cat "$dest/resource.log" >&2; exit 1;
    }
  done
  "$bin" gpu "$clip" >"$out/gpu-$i.csv"
  "$bin" gpu "$stress" >"$out/gpu4k-$i.csv"
  /usr/bin/time -l "$base" smoke "$clip" >"$out/player-before-$i.txt" 2>&1
  /usr/bin/time -l "$bin" smoke "$clip" >"$out/player-after-$i.txt" 2>&1
done
python3 scripts/p3_report.py "$out"
