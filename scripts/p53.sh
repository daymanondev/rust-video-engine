#!/bin/bash
# Paired local window tests. Only validated numeric data leaves bench/.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to the P5.2 reference clip}"
mode=${2:-full}
case "$mode" in full|initial|recovery) ;; *) echo "Use full, initial or recovery" >&2; exit 2 ;; esac
export LC_ALL=C RVE_DECODER=cpu
mkdir -p .local bench
tmp=$(mktemp -d .local/p53.XXXXXX)
out=$(mktemp -d bench/p53.XXXXXX)
echo "Benchmark directory $out"
if [[ -n "${P53_BASE:-}" ]]; then
    cp "$P53_BASE" "$tmp/before"
else
    mkdir "$tmp/source"
    git archive 51c69283488deddda5f8c61181d1ec82b4be2716 | tar -x -C "$tmp/source"
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/before"
fi
if [[ $mode == initial ]]; then
    mkdir "$tmp/initial"
    git archive 43e932682065b1d7023456622f3ee5066724c93c | tar -x -C "$tmp/initial"
    cargo build --release --locked --manifest-path "$tmp/initial/Cargo.toml" --target-dir "$tmp/initial-build"
    cp "$tmp/initial-build/release/rust-video-engine" "$tmp/after"
else
    cargo build --release --locked
    cp target/release/rust-video-engine "$tmp/after"
fi
media=${P53_MEDIA:-"$tmp/media"}
if [[ -z "${P53_MEDIA:-}" ]]; then
    python3 scripts/p52_media.py "$src" "$media" "$tmp/before"
fi
cmp "$src" "$media/original.mp4"

run() {
    local prefix="$out/$1-$2"
    echo "$1 $2"
    /usr/bin/time -l "$tmp/$1" timeline "${@:3}" >"$prefix.csv" 2>"$prefix.log"
}
for round in 1 2 3 4 5; do
    order=(before after)
    if (( round % 2 == 0 )); then order=(after before); fi
    for version in "${order[@]}"; do
        run "$version" "uhd-$round" trace "$media/uhd60-8.rvt" ui 360
    done
    if [[ $mode != recovery ]] && (( round <= 3 )); then
        for source in ref hd30; do
            for delay in 0 250; do
                for version in "${order[@]}"; do
                    run "$version" "$source-$delay-$round" resume "$media/$source-8.rvt" "$delay" 5
                done
            done
        done
    fi
done
if [[ $mode == recovery ]]; then
    cargo run --release --locked --example catch_up -- "$media/uhd60-8.rvt" >"$out/catch_up.csv" 2>"$out/catch_up.log"
    python3 scripts/p53_report.py "$out" --recovery
    exit
fi
for version in before after; do
    run "$version" edits soak "$media/hd30-8.rvt" 12
done
python3 scripts/p53_report.py "$out"
