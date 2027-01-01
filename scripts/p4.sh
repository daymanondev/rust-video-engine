#!/bin/bash
# Run on macOS from a full clone. Keep all media and resource logs private.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass an absolute path to the reference clip}"
test -f "$src"
mkdir -p .local bench
work=$(mktemp -d .local/p4.XXXXXX)
out=$(mktemp -d bench/p4.XXXXXX)
echo "Private fixtures: $work"
echo "Measurements: $out"
mkdir "$work/old"
git archive 50e5f30 | tar -x -C "$work/old"
cargo build --release --locked --manifest-path "$work/old/Cargo.toml" --target-dir "$work/old/target"
cargo build --release --locked
cp "$work/old/target/release/rust-video-engine" "$work/p33"
cp target/release/rust-video-engine "$work/p4"
clip="$work/sample.mp4"
cp "$src" "$clip"
scripts/proxy.sh "$clip"
ffmpeg -v error -nostdin -i "$clip" -map 0:a:0 -ar 48000 -ac 2 -f f32le "$work/source.pcm"
ffmpeg -v error -nostdin -i "$clip" -map 0:a:0 -ss 20 -t 12 -ar 48000 -ac 2 -c:a pcm_s16le "$work/bed.wav"
unset RVE_NATIVE RVE_FAST_SEEK RVE_EARLY_FRAME RVE_ADAPTIVE RVE_AUDIO
export RVE_DECODER=cpu LC_ALL=C
for i in 1 2 3; do
  versions=(p33 p4)
  modes=(source mix)
  if (( i % 2 == 0 )); then versions=(p4 p33); modes=(mix source); fi
  for version in "${versions[@]}"; do
    echo "Playback $i $version"
    /usr/bin/time -l "$work/$version" smoke "$clip" >"$out/$version-$i.log" 2>&1
  done
  for mode in "${modes[@]}"; do
    echo "A/V sync $i $mode"
    args=("$clip")
    if [[ $mode == mix ]]; then args+=("$work/bed.wav"); fi
    /usr/bin/time -l "$work/p4" avsync "${args[@]}" >"$out/$mode-$i.csv" 2>"$out/$mode-$i.log"
  done
  /usr/bin/time -l "$work/p4" extract "$clip" "$work/extract-$i.wav" >"$out/extract-$i.log" 2>&1
  /usr/bin/time -l "$work/p4" mix "$clip" "$work/bed.wav" "$work/mix-$i.wav" 0.6 0.2 >"$out/export-$i.log" 2>&1
done
python3 scripts/p4_report.py "$out" "$work"
