#!/bin/bash
# Compare three quick8 pairs with identical native lane limits.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
unset RVE_TIMELINE_NATIVE RVE_DECODER
suite=p57
base=${P57_BASE:-}
media=${P57_MEDIA:-}
revision=c6a1673ecb1dce557f001ca0e654589f0738e3bf
if [[ "${1:-}" == --p58 ]]; then
    shift
    suite=p58
    base=${P58_BASE:-}
    media=${P58_MEDIA:-}
    revision=284bf4e6de65da0b0e45b09e6cea1ec0aafde103
fi
mkdir -p bench
if [[ "${1:-}" == --resume ]]; then
    out=${2:?Expected a quick8 benchmark directory}
else
    src=${1:?Expected the absolute reference clip path}
    out=$(mktemp -d "bench/$suite.XXXXXX")
    echo "Benchmark directory $out"
    tmp="$out/local"
    mkdir "$tmp"
    echo "$suite" > "$tmp/suite"
    if [[ -n "$base" ]]; then
        cp "$base" "$tmp/before"
    else
        mkdir "$tmp/source"
        git archive "$revision" | tar -x -C "$tmp/source"
        cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" \
            --target-dir "$tmp/target"
        cp "$tmp/target/release/rust-video-engine" "$tmp/before"
    fi
    cargo build --release --locked
    cp target/release/rust-video-engine "$tmp/after"
    if [[ -z "$media" ]]; then
        media="$tmp/media"
        python3 scripts/p52_media.py "$src" "$media" "$tmp/before" --variant uhd60
    fi
    cmp "$src" "$media/original.mp4"
    echo "$media" > "$tmp/media-path"
fi
tmp="$out/local"
saved=p57
if [[ -f "$tmp/suite" ]]; then saved=$(cat "$tmp/suite"); fi
[[ "$suite" == "$saved" ]] || { echo "Wrong benchmark suite" >&2; exit 1; }
media=$(cat "$tmp/media-path")
for i in 1 2 3; do
    set -- --mixed-reference
    if [[ "$i" == 2 ]]; then set -- "$@" --candidate-first; fi
    caffeinate -di python3 scripts/p56_run.py "$out/pair-$i" "$media" \
        "$tmp/before" "$tmp/after" 4 quick8 "$@"
done
python3 "scripts/${suite}_report.py" "$out"
