#!/bin/bash
# Run the P5.5 reference and P5.6 candidate sequentially on macOS.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
unset RVE_TIMELINE_NATIVE RVE_DECODER
src=${1:?Expected the absolute reference clip path}
limit=${2:?Expected a native lane limit from 0 through 8}
[[ "$limit" =~ ^[0-8]$ ]] || { echo "Invalid native lane limit" >&2; exit 1; }
mkdir -p .local bench
tmp=$(mktemp -d .local/p56.XXXXXX)
out=$(mktemp -d bench/p56.XXXXXX)
echo "Benchmark directory $out"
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
    python3 scripts/p52_media.py "$src" "$media" "$tmp/before"
fi
cmp "$src" "$media/original.mp4"
caffeinate -di python3 scripts/p56_run.py "$out" "$media" "$tmp/before" before
caffeinate -di python3 scripts/p56_run.py "$out" "$media" "$tmp/after" probe
caffeinate -di python3 scripts/p56_run.py "$out" "$media" "$tmp/after" after \
    --native "$limit" --baseline "$tmp/before"
python3 scripts/p56_report.py "$out"
