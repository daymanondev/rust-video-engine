#!/bin/bash
# Local macOS release builds only. A full clone is required for the baseline.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass the absolute path to the reference clip}"
out="${2:-bench/p33-replay}"
test -f "$src"
test ! -e "$out" || { echo "Choose a fresh output directory" >&2; exit 1; }
mkdir -p .local "$out"
work=$(mktemp -d .local/p33.XXXXXX)
echo "Private fixtures and baseline are in $work"
mkdir "$work/old"
git archive cdda8f5 | tar -x -C "$work/old"
cargo build --release --locked --manifest-path "$work/old/Cargo.toml" --target-dir "$work/old/target"
cargo build --release --locked
cp "$work/old/target/release/rust-video-engine" "$work/p32"
cp target/release/rust-video-engine "$work/p33"
clip="$work/sample.mp4"
cp "$src" "$clip"
scripts/proxy.sh "$clip"
unset RVE_NATIVE RVE_FAST_SEEK RVE_EARLY_FRAME RVE_ADAPTIVE
export RVE_DECODER=cpu
for key in p32-1 p33-1 p33-2 p32-2 p32-3 p33-3; do
  dest="$out/$key"
  mkdir "$dest"
  echo "$dest"
  /usr/bin/time -l "$work/${key%-*}" regions "$clip" "$dest" adaptive >"$dest/summary.txt" 2>"$dest/resources.log"
done
for i in 1 2 3 4 5 6; do
  order=(p32 p33)
  if (( i % 2 == 0 )); then order=(p33 p32); fi
  for key in "${order[@]}"; do
    echo "Playback $key $i"
    /usr/bin/time -l "$work/$key" smoke "$clip" >"$out/$key-$i.txt" 2>&1
  done
done
for early in 0 1; do
  RVE_EARLY_FRAME=$early "$work/p33" pace "$clip" >"$out/pace-$early.csv"
done
python3 scripts/p33_report.py "$out"
