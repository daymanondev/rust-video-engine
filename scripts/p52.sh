#!/bin/bash
# Run on one macOS desktop. Keep logs, projects and media local.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to a private 1080x1920 30 FPS sample with audio}"
test -f "$src"
export LC_ALL=C RVE_DECODER=cpu
mkdir -p .local bench
tmp=$(mktemp -d .local/p52.XXXXXX)
out=$(mktemp -d bench/p52.XXXXXX)
echo "Benchmark directory $out"
if [[ -n "${P52_BASE:-}" ]]; then
    cp "$P52_BASE" "$tmp/before"
else
    mkdir "$tmp/source"
    git archive 0f4c2872d67f3796ba27ecf09204fae98cca0053 | tar -x -C "$tmp/source"
    cargo build --release --locked --manifest-path "$tmp/source/Cargo.toml" --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/before"
fi
cargo build --release --locked
cp target/release/rust-video-engine "$tmp/after"
media=${P52_MEDIA:-"$tmp/media"}
if [[ -z "${P52_MEDIA:-}" ]]; then
    python3 scripts/p52_media.py "$src" "$media" "$tmp/before"
fi
cmp "$src" "$media/original.mp4"

trace() {
    local prefix="$out/$1-$2-$3-$4"
    echo "Trace $1 $2 $3 round $4"
    /usr/bin/time -l "$tmp/$1" timeline trace "$media/$2.rvt" "$3" "$5" >"$prefix.csv" 2>"$prefix.log"
}

for round in 1 2 3; do
    case "$round" in
        1) order=(2 4 8) ;;
        2) order=(4 8 2) ;;
        3) order=(8 2 4) ;;
    esac
    for n in "${order[@]}"; do
        for kind in ref hd30 hd60 uhd30 uhd60; do
            id="$kind-$n"
            if [[ $round != 1 && $kind != ref && $id != uhd60-8 ]]; then continue; fi
            case "$kind" in
                ref) end=150 ;;
                *60) end=180 ;;
                *) end=90 ;;
            esac
            versions=(before after)
            if [[ $round == 2 || ( $round == 1 && $kind == *60 ) ]]; then versions=(after before); fi
            if [[ $id == ref-8 && $round == 2 ]]; then trace after "$id" video "$round" "$end"; fi
            for version in "${versions[@]}"; do
                trace "$version" "$id" ui "$round" "$end"
            done
            if [[ ( $id == ref-8 && $round != 2 ) || ( $round == 1 && ( $id == hd30-8 || $id == uhd60-8 ) ) ]]; then
                trace after "$id" video "$round" "$end"
            fi
        done
    done
done
for id in ref-2 ref-4 ref-8 hd30-8 uhd60-8; do
    for version in before after; do
        echo "Stages $version $id"
        "$tmp/$version" timeline stages "$media/$id.rvt" >"$out/$version-$id-stages.csv" 2>"$out/$version-$id-stages.log"
    done
done
echo "Repeated playback and edits"
leaks --atExit -- "$tmp/after" timeline soak "$media/hd30-8.rvt" 40 >"$out/soak.log" 2>&1 || grep -Eq '[0-9]+ leaks for' "$out/soak.log"
grep -E '^(cycle,|[0-9]+,)' "$out/soak.log" >"$out/soak.csv"
for id in ref-8 hd30-8 uhd60-8; do
    for version in before after; do
        "$tmp/$version" timeline poster "$media/$id.rvt" 41 "$tmp/$version-$id.png"
    done
    cmp "$tmp/before-$id.png" "$tmp/after-$id.png"
done
python3 scripts/p52_report.py "$out"
cargo run --release --locked --example resume -- "$media/hd30-8.rvt" >"$out/resume.csv"
# Compare exact output on every workload after the timed measurements.
for kind in ref hd30 hd60 uhd30 uhd60; do
    for n in 2 4 8; do
        id="$kind-$n"
        for version in before after; do
            "$tmp/$version" timeline frame "$media/$id.rvt" 41 "$tmp/$version-$id-full.png"
            "$tmp/$version" timeline wav "$media/$id.rvt" "$tmp/$version-$id.wav"
        done
        cmp "$tmp/before-$id-full.png" "$tmp/after-$id-full.png"
        cmp "$tmp/before-$id.wav" "$tmp/after-$id.wav"
        echo "Matched full image and audio for $id"
    done
done
