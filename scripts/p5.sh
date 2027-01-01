#!/bin/bash
# Local macOS benchmark. Keep media, projects and diagnostic output private.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to a local clip with audio}"
test -f "$src"
mkdir -p .local bench
work=$(mktemp -d .local/p5.XXXXXX)
out=$(mktemp -d bench/p5.XXXXXX)
echo "Benchmark directory $out"
export LC_ALL=C RVE_DECODER=cpu
cargo build --release --locked
bin=target/release/rust-video-engine
cp "$src" "$work/sample.mp4"
for n in 2 4 8; do
    "$bin" timeline demo "$work/$n.rvt" "$work/sample.mp4" "$n" stack
done
for round in 1 2 3; do
    case "$round" in
        1) order=(2 4 8) ;;
        2) order=(4 8 2) ;;
        3) order=(8 2 4) ;;
    esac
    for n in "${order[@]}"; do
        echo "Round $round, $n tracks"
        prefix="$out/$n-$round"
        /usr/bin/time -l "$bin" timeline bench "$work/$n.rvt" >"$prefix.csv" 2>"$prefix.log"
        /usr/bin/time -l "$bin" timeline smoke "$work/$n.rvt" >"$prefix-live.csv" 2>"$prefix-live.log"
    done
done
python3 - "$work/2.rvt" >"$out/fps.txt" <<'PYTHON'
import json
import sys
with open(sys.argv[1]) as project:
    numerator, denominator = json.load(project)["rate"]
print(numerator / denominator)
PYTHON
python3 scripts/p5_report.py "$out"
