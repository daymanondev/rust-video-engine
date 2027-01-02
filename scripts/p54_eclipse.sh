#!/bin/bash
# Use the original 2160p60 NASA SVS download linked in docs/p54.md.
set -euo pipefail
cd "$(dirname "$0")/.."
export RVE_DECODER=cpu LC_ALL=C
src="${1:?Expected NASA SVS 5093 total eclipse MP4}"
mkdir -p bench .local
out=$(mktemp -d bench/eclipse.XXXXXX)
tmp=$(mktemp -d .local/eclipse.XXXXXX)
echo "Benchmark directory $out"
if [[ -n "${P54_BASE:-}" ]]; then
    cp "$P54_BASE" "$tmp/before"
else
    mkdir "$tmp/source"
    git archive 2a887081008c832d3788c4aabaf08361a80afe29 | tar -x -C "$tmp/source"
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/before"
fi
cargo build --release --locked
cp target/release/rust-video-engine "$tmp/after"
scripts/eclipse_media.sh "$src" "$tmp" "$tmp/before"
for pair in 1 2 3; do
    order=(before after)
    if [[ $pair == 2 ]]; then order=(after before); fi
    for v in "${order[@]}"; do
        echo "$v eclipse-$pair"
        /usr/bin/time -l "$tmp/$v" timeline trace "$tmp/eclipse.rvt" ui 360 \
            >"$out/$v-uhd-$pair.csv" 2>"$out/$v-uhd-$pair.log"
    done
done
python3 scripts/p54_report.py "$out" --eclipse
