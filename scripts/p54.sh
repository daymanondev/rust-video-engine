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
mode=${2:-full}
if [[ "$mode" == surface ]]; then
    # Compare P5.4 against the same revision with only surface copy flags removed.
    mkdir "$tmp/source"
    git archive b07b0faa6ebd5a1c905ea9af9053340d0b181056 | tar -x -C "$tmp/source"
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/before"
    python3 - "$tmp/source/src/editor/mod.rs" <<'PYTHON'
from pathlib import Path
import sys

path = Path(sys.argv[1])
code = path.read_text()
start = code.index("        if surface\n")
end = code.index("        config.present_mode", start)
assert "config.usage |= replay::COPIES" in code[start:end]
path.write_text(code[:start] + code[end:])
PYTHON
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/after"
    if cmp -s "$tmp/before" "$tmp/after"; then exit 1; fi
elif [[ -n "${P54_BASE:-}" ]]; then
    cp "$P54_BASE" "$tmp/before"
else
    mkdir "$tmp/source"
    git archive 2a887081008c832d3788c4aabaf08361a80afe29 | tar -x -C "$tmp/source"
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/before"
fi
if [[ "$mode" != surface ]]; then
    cargo build --release --locked
    cp target/release/rust-video-engine "$tmp/after"
fi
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
if [[ $mode == control || $mode == surface ]]; then
    for pair in 1 2 3; do
        order=(after before)
        if [[ $pair == 2 ]]; then order=(before after); fi
        for v in "${order[@]}"; do
            run "$v" "uhd-$pair" trace "$media/uhd60-8.rvt" ui 360
        done
    done
    python3 scripts/p54_report.py "$out" "--$mode"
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
