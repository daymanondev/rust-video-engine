#!/bin/bash
# Compare three modes on the same source and a verified all-intra sidecar.
set -euo pipefail
cd "$(dirname "$0")/.."
clip="${1:?Pass a reference clip with a prepared all-intra sidecar}"
out="${2:-bench/p32-replay}"
test -f "$clip.rve/edit.mp4"
test ! -e "$out" || { echo "Choose a fresh output directory" >&2; exit 1; }
mkdir -p "$out"
export RVE_DECODER=cpu
cargo build --release --locked
bin=target/release/rust-video-engine
stat -f %z "$clip.rve/edit.mp4" >"$out/prepared-bytes.txt"
modes=(original adaptive prepared)
for i in 1 2 3; do
  for j in 0 1 2; do
    mode=${modes[$(((i - 1 + j) % 3))]}
    dest="$out/$mode-$i"
    echo "$dest"
    mkdir "$dest"
    /usr/bin/time -l "$bin" regions "$clip" "$dest" "$mode" 2>"$dest/resources.log" | tee "$dest/summary.txt"
  done
done
python3 scripts/p32_report.py "$out"
