#!/bin/bash
# Local release builds from two Git revisions. Never modify the working tree.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass the absolute path to the local reference video}"
test -f "$src"
mkdir -p .local bench
work=$(mktemp -d .local/p42.XXXXXX)
out=$(mktemp -d bench/p42.XXXXXX)
echo "Private files: $work"
echo "Measurements: $out"
unset RVE_NATIVE RVE_FAST_SEEK RVE_EARLY_FRAME RVE_ADAPTIVE RVE_AUDIO
export RVE_DECODER=cpu LC_ALL=C
for version in p41 p42; do
  rev=d7c8761
  if [[ $version == p42 ]]; then rev=${2:-a776a41}; fi
  root="$work/$version-src"
  mkdir "$root"
  git archive "$rev" | tar -x -C "$root"
  cargo build --release --locked --manifest-path "$root/Cargo.toml" --target-dir "$root/target"
  cp "$root/target/release/rust-video-engine" "$work/$version"
  # Build distinct diagnostic binaries after copying the unmodified player.
  python3 scripts/p42_probes.py "$root"
  cargo build --release --locked --bins --manifest-path "$root/Cargo.toml" --target-dir "$root/target"
  cp "$root/target/release/rust-video-engine" "$work/$version-stall"
  cp "$root/target/release/audio_probe" "$work/$version-probe"
done
clip="$work/sample.mp4"
cp "$src" "$clip"
scripts/proxy.sh "$clip"
ffmpeg -v error -nostdin -i "$clip" -map 0:a:0 -ss 20 -t 12 -ar 48000 -ac 2 -c:a pcm_s16le "$work/bed.wav"
for i in 1 2 3 4 5 6; do
  order=(p41 p42)
  if (( i % 2 == 0 )); then order=(p42 p41); fi
  for version in "${order[@]}"; do
    echo "Playback $i $version"
    /usr/bin/time -l "$work/$version" smoke "$clip" >"$out/$version-$i.log" 2>&1
  done
  for version in "${order[@]}"; do
    echo "Audio $i $version"
    /usr/bin/time -l "$work/$version-probe" "$clip" >"$out/$version-probe-$i.log" 2>&1
    /usr/bin/time -l "$work/$version" extract "$clip" "$work/$version-$i.wav" >"$out/$version-extract-$i.log" 2>&1
    /usr/bin/time -l "$work/$version" mix "$clip" "$work/bed.wav" "$work/$version-mix-$i.wav" 0.6 0.2 >"$out/$version-export-$i.log" 2>&1
  done
  cmp "$work/p41-$i.wav" "$work/p42-$i.wav"
  cmp "$work/p41-mix-$i.wav" "$work/p42-mix-$i.wav"
done
for key in p41-source p42-source p42-mix p41-mix p41-stall p42-stall; do
  echo "Playing seeks $key"
  player="$work/${key%-*}"
  args=("$clip")
  if [[ $key == *-mix ]]; then args+=("$work/bed.wav"); fi
  if [[ $key == *-stall ]]; then player="$work/$key"; fi
  /usr/bin/time -l "$player" avsync "${args[@]}" >"$out/$key.csv" 2>"$out/$key.log"
done
python3 scripts/p42_report.py "$out"
