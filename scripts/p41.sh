#!/bin/bash
# Run from a full clone on macOS. Media and process logs stay local.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass an absolute path to the reference clip}"
test -f "$src"
mkdir -p .local bench
work=$(mktemp -d .local/p41.XXXXXX)
out=$(mktemp -d bench/p41.XXXXXX)
echo "Private files: $work"
echo "Measurements: $out"
mkdir "$work/old"
git archive 91afcda | tar -x -C "$work/old"
cargo build --release --locked --manifest-path "$work/old/Cargo.toml" --target-dir "$work/old/target"
cargo build --release --locked
cp "$work/old/target/release/rust-video-engine" "$work/p4"
cp target/release/rust-video-engine "$work/p41"
clip="$work/sample.mp4"
cp "$src" "$clip"
scripts/proxy.sh "$clip"
ffmpeg -v error -nostdin -i "$clip" -map 0:a:0 -ss 20 -t 12 -ar 48000 -ac 2 -c:a pcm_s16le "$work/bed.wav"
unset RVE_NATIVE RVE_FAST_SEEK RVE_EARLY_FRAME RVE_ADAPTIVE RVE_AUDIO
export RVE_DECODER=cpu LC_ALL=C
for i in 1 2 3 4 5 6; do
  order=(p4 p41)
  if (( i % 2 == 0 )); then order=(p41 p4); fi
  for version in "${order[@]}"; do
    echo "Playback $i $version"
    /usr/bin/time -l "$work/$version" smoke "$clip" >"$out/$version-$i.log" 2>&1
  done
done
for key in p4-source p41-source p41-mix p4-mix; do
  echo "Playing seeks $key"
  args=("$clip")
  if [[ $key == *-mix ]]; then args+=("$work/bed.wav"); fi
  /usr/bin/time -l "$work/${key%-*}" avsync "${args[@]}" >"$out/$key.csv" 2>"$out/$key.log"
done
for version in p4 p41; do
  "$work/$version" extract "$clip" "$work/$version.wav"
  "$work/$version" mix "$clip" "$work/bed.wav" "$work/$version-mix.wav" 0.6 0.2
done
cmp "$work/p4.wav" "$work/p41.wav"
cmp "$work/p4-mix.wav" "$work/p41-mix.wav"
# Two additional source-only pairs check the variability of playing seeks.
for key in p41-source-2 p4-source-2 p4-source-3 p41-source-3; do
  echo "Repeat playing seeks $key"
  /usr/bin/time -l "$work/${key%%-*}" avsync "$clip" >"$out/$key.csv" 2>"$out/$key.log"
done
python3 scripts/p41_report.py "$out"
