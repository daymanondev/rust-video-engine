#!/bin/bash
# Run the P5.5 reference and P5.6 candidate sequentially on macOS.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
unset RVE_TIMELINE_NATIVE RVE_DECODER
run_suite() {
    caffeinate -di python3 scripts/p56_run.py "$out" "$media" "$out/local/before" \
        "$out/local/after" "$limit" "$mode"
}
if [[ "${1:-}" == --resume ]]; then
    out=${2:?Expected the original benchmark directory}
    media=$(cat "$out/local/media-path")
    mode=$(cat "$out/local/mode")
    limit=$(cat "$out/local/limit")
    run_suite
    exit 0
fi
mode=${3:-full}
case "$mode" in
    full|quick|quick8) ;;
    *) echo "Expected full, quick or quick8" >&2; exit 1 ;;
esac
src=${1:?Expected the absolute reference clip path}
limit=${2:?Expected a native lane limit from 0 through 8}
[[ "$limit" =~ ^[0-8]$ ]] || { echo "Invalid native lane limit" >&2; exit 1; }
mkdir -p .local bench
out=$(mktemp -d bench/p56.XXXXXX)
echo "Benchmark directory $out"
tmp="$out/local"
mkdir "$tmp"
if [[ -n "${P56_BASE:-}" ]]; then
    cp "$P56_BASE" "$tmp/before"
else
    mkdir "$tmp/source"
    git archive 5b2e5b685b42ed678ca0318afc9f882ffb964a95 | tar -x -C "$tmp/source"
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" \
        --target-dir "$tmp/target"
    cp "$tmp/target/release/rust-video-engine" "$tmp/before"
fi
cargo build --release --locked
cp target/release/rust-video-engine "$tmp/after"
media=${P56_MEDIA:-"$tmp/media"}
if [[ -z "${P56_MEDIA:-}" ]]; then
    python3 scripts/p52_media.py "$src" "$media" "$tmp/before" --variant uhd60
fi
cmp "$src" "$media/original.mp4"
echo "$media" > "$tmp/media-path"
echo "$limit" > "$tmp/limit"
echo "$mode" > "$tmp/mode"
run_suite
