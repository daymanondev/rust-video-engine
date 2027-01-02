#!/bin/bash
# Compare three quick8 pairs with identical native lane limits.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
unset RVE_TIMELINE_NATIVE RVE_DECODER
mkdir -p bench
if [[ "${1:-}" == --resume ]]; then
    out=${2:?Expected a P5.7 benchmark directory}
else
    src=${1:?Expected the absolute reference clip path}
    out=$(mktemp -d bench/p57.XXXXXX)
    echo "Benchmark directory $out"
    tmp="$out/local"
    mkdir "$tmp"
    if [[ -n "${P57_BASE:-}" ]]; then
        cp "$P57_BASE" "$tmp/before"
    else
        mkdir "$tmp/source"
        git archive c6a1673ecb1dce557f001ca0e654589f0738e3bf | tar -x -C "$tmp/source"
        cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" \
            --target-dir "$tmp/target"
        cp "$tmp/target/release/rust-video-engine" "$tmp/before"
    fi
    cargo build --release --locked
    cp target/release/rust-video-engine "$tmp/after"
    media=${P57_MEDIA:-"$tmp/media"}
    if [[ -z "${P57_MEDIA:-}" ]]; then
        python3 scripts/p52_media.py "$src" "$media" "$tmp/before" --variant uhd60
    fi
    cmp "$src" "$media/original.mp4"
    echo "$media" > "$tmp/media-path"
fi
tmp="$out/local"
media=$(cat "$tmp/media-path")
for i in 1 2 3; do
    set -- --mixed-reference
    if [[ "$i" == 2 ]]; then set -- "$@" --candidate-first; fi
    caffeinate -di python3 scripts/p56_run.py "$out/pair-$i" "$media" \
        "$tmp/before" "$tmp/after" 4 quick8 "$@"
done
python3 scripts/p57_report.py "$out"
