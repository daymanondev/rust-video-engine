#!/bin/bash
# Paired macOS desktop processes. Reuse one private encode set for both builds.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to the P5.3 reference clip}"
export LC_ALL=C RVE_DECODER=cpu
mkdir -p .local bench
tmp=$(mktemp -d .local/p54.XXXXXX)
out=$(mktemp -d bench/p54.XXXXXX)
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
media=${P54_MEDIA:-"$tmp/media"}
if [[ -z "${P54_MEDIA:-}" ]]; then
    python3 scripts/p52_media.py "$src" "$media" "$tmp/before"
fi
cmp "$src" "$media/original.mp4"
run() {
    local prefix="$out/$1-$2"
    echo "$1 $2"
    /usr/bin/time -l "$tmp/$1" timeline "${@:3}" >"$prefix.csv" 2>"$prefix.log"
}
# Repeat just the UHD control in a separate directory to retain both series.
if [[ ${2:-} == control ]]; then
    for pair in 1 2 3; do
        order=(after before)
        if [[ $pair == 2 ]]; then order=(before after); fi
        for v in "${order[@]}"; do
            run "$v" "uhd-$pair" trace "$media/uhd60-8.rvt" ui 360
        done
    done
    python3 scripts/p54_report.py "$out" --control
    exit 0
fi
for pair in 1 2 3; do
    order=(before after)
    if [[ $pair == 2 ]]; then order=(after before); fi
    for source in ref hd30; do
        for delay in 0 250; do
            for v in "${order[@]}"; do
                run "$v" "$source-$delay-$pair" resume "$media/$source-8.rvt" "$delay" 5
            done
        done
    done
    for v in "${order[@]}"; do
        run "$v" "uhd-$pair" trace "$media/uhd60-8.rvt" ui 360
    done
done
for v in before after; do
    run "$v" edits soak "$media/hd30-8.rvt" 12
done
for source in ref hd30 uhd60; do
    for v in before after; do
        "$tmp/$v" timeline frame "$media/$source-8.rvt" 185 "$tmp/$v-$source.png"
        "$tmp/$v" timeline wav "$media/$source-8.rvt" "$tmp/$v-$source.wav"
    done
    cmp "$tmp/before-$source.png" "$tmp/after-$source.png"
    cmp "$tmp/before-$source.wav" "$tmp/after-$source.wav"
    echo "Matched full image and audio for $source"
done
python3 scripts/p54_report.py "$out"
