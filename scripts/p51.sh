#!/bin/bash
# Paired macOS processes. No source paths or media in the generated report.
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Expected absolute path to a supported sample with audio}"
test -f "$src"
export LC_ALL=C RVE_DECODER=cpu
mkdir -p .local bench
tmp=$(mktemp -d .local/p51.XXXXXX)
out=$(mktemp -d bench/p51.XXXXXX)
echo "Benchmark directory $out"
mkdir "$out/P5" "$out/P5.1" "$tmp/base"
if [[ -n "${P5_BIN:-}" ]]; then
    cp "$P5_BIN" "$tmp/P5"
else
    git archive d961737dddb16063ee6df7ca9a5dd2d2a4694b08 | tar -x -C "$tmp/base"
    cargo build --manifest-path "$tmp/base/Cargo.toml" --release --locked --target-dir "$tmp/build"
    cp "$tmp/build/release/rust-video-engine" "$tmp/P5"
fi
cargo build --release --locked
cp target/release/rust-video-engine "$tmp/P5.1"
cp "$src" "$tmp/input.mp4"
for n in 2 4 8; do
    "$tmp/P5" timeline demo "$tmp/$n.rvt" "$tmp/input.mp4" "$n" stack
done
python3 - "$tmp/2.rvt" > "$out/fps.txt" <<'PY'
import sys, json
with open(sys.argv[1]) as f:
    num, den = json.load(f)["rate"]
print(num / den)
PY
for round in 1 2 3; do
    case "$round" in
        1) order=(2 4 8) ;;
        2) order=(4 8 2) ;;
        3) order=(8 2 4) ;;
    esac
    for n in "${order[@]}"; do
        versions=(P5 P5.1)
        if [[ "$round" == 2 ]]; then versions=(P5.1 P5); fi
        for v in "${versions[@]}"; do
            echo "Round $round, $n tracks, $v"
            prefix="$out/$v/$n-$round"
            /usr/bin/time -l "$tmp/$v" timeline bench "$tmp/$n.rvt" >"$prefix.csv" 2>"$prefix.log"
            /usr/bin/time -l "$tmp/$v" timeline smoke "$tmp/$n.rvt" >"$prefix-live.csv" 2>"$prefix-live.log"
        done
    done
done
for mode in source proxy; do
    if [[ "$mode" == proxy ]]; then
        /usr/bin/time -l scripts/proxy.sh "$tmp/input.mp4" 2>"$out/proxy.log"
        stat -f %z "$tmp/input.mp4.proxy.mp4" >"$out/proxy_bytes.txt"
    fi
    for n in 2 4 8; do
        echo "Scrub, $n tracks, $mode"
        /usr/bin/time -l "$tmp/P5.1" timeline scrub "$tmp/$n.rvt" >"$out/$mode-$n.csv" 2>"$out/$mode-$n.log"
    done
done
for n in 2 4 8; do
    for v in P5 P5.1; do
        "$tmp/$v" timeline wav "$tmp/$n.rvt" "$tmp/$v-$n.wav"
        for f in 0 41 127 233 299; do
            "$tmp/$v" timeline frame "$tmp/$n.rvt" "$f" "$tmp/$v-$n-$f.png" 2>>"$out/check.log"
        done
    done
    cmp "$tmp/P5-$n.wav" "$tmp/P5.1-$n.wav"
    for f in 0 41 127 233 299; do
        cmp "$tmp/P5-$n-$f.png" "$tmp/P5.1-$n-$f.png"
    done
    echo "Verified PNG and WAV equality for $n tracks"
done
if [[ "${P51_GRID:-0}" == 1 ]]; then
    scripts/timeline_bundle.sh "$tmp/input.mp4" "$tmp/grid"
    "$tmp/grid/Rust Timeline.app/Contents/MacOS/RustTimeline" timeline smoke "$tmp/grid/demo.rvt" >"$out/grid.csv" 2>"$out/grid.log"
fi
if [[ "${P51_VT_PILOT:-0}" == 1 ]]; then
    for n in 8 4 2; do
        RVE_DECODER=vt "$tmp/P5" timeline bench "$tmp/$n.rvt" >"$out/$n-vt.csv" 2>"$out/$n-vt.log"
    done
fi
python3 scripts/p51_report.py "$out"
