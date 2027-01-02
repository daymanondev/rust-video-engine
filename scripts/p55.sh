#!/bin/bash
# Pair fresh processes and retain all measurements in a new local directory.
set -euo pipefail
cd "$(dirname "$0")/.."
export RVE_DECODER=cpu LC_ALL=C
src=${1:?Expected the absolute reference clip path}
nasa=${2:?Expected the NASA eclipse MP4}
mkdir -p .local bench
tmp=$(mktemp -d .local/p55.XXXXXX)
out=$(mktemp -d bench/p55.XXXXXX)
echo "Benchmark directory $out"
build_snapshot() {
    local rev=$1 name=$2
    mkdir "$tmp/$name-source"
    git archive "$rev" | tar -x -C "$tmp/$name-source"
    cargo build --release --locked --manifest-path "$tmp/$name-source/Cargo.toml" \
        --target-dir "$tmp/$name-target"
    cp "$tmp/$name-target/release/rust-video-engine" "$tmp/$name"
}
if [[ -n "${P55_BASE:-}" ]]; then
    cp "$P55_BASE" "$tmp/before"
else
    build_snapshot caecd3125cdb3db5cee418423c8ee8855f1a1e7d before
fi
case "${3:-transfer}" in
    prepack)
        build_snapshot a9436fd364ae065096b7d5f55c9784459f36bff4 after
        touch "$out/prepack"
        ;;
    transfer)
        cargo build --release --locked
        cp target/release/rust-video-engine "$tmp/after"
        ;;
    *)
        echo "Expected transfer or prepack" >&2
        exit 1
        ;;
esac
media=${P55_MEDIA:-"$tmp/media"}
if [[ -z "${P55_MEDIA:-}" ]]; then
    python3 scripts/p52_media.py "$src" "$media" "$tmp/before"
fi
cmp "$src" "$media/original.mp4"
scripts/eclipse_media.sh "$nasa" "$tmp" "$tmp/before"
python3 - "$tmp" "$media" <<'PY'
import json
from pathlib import Path
import sys

folder, media = map(Path, sys.argv[1:])
derived = json.loads((media / "uhd60-8.rvt").read_text())
for lane in derived["tracks"]:
    clip, = lane
    assert clip["length"] == 720
    clip["path"] = str((media / clip["path"]).resolve())
    lane[:] = [dict(clip, at=i * 720) for i in range(3)]
(folder / "loop.rvt").write_text(json.dumps(derived))
eclipse = json.loads((folder / "eclipse.rvt").read_text())
for i, lane in enumerate(eclipse["tracks"]):
    lane[0].update(length=1920, source=i * (3213 - 1920) // 7)
(folder / "continuous.rvt").write_text(json.dumps(eclipse))
PY

run() {
    local stem="$out/$1-$2"
    echo "$1 $2"
    /usr/bin/time -l "$tmp/$1" timeline "${@:3}" >"$stem.csv" 2>"$stem.log"
}
for pair in 1 2 3; do
    order=(before after)
    if [[ $pair == 2 ]]; then order=(after before); fi
    for v in "${order[@]}"; do run "$v" "derived-$pair" trace "$media/uhd60-8.rvt" ui 660; done
    for v in "${order[@]}"; do run "$v" "eclipse-$pair" trace "$tmp/eclipse.rvt" ui 360; done
    for v in "${order[@]}"; do run "$v" "ref-0-$pair" resume "$media/ref-8.rvt" 0 5; done
done
for v in after before; do run "$v" loop-1 trace "$tmp/loop.rvt" ui 1800; done
for v in before after; do run "$v" continuous-1 trace "$tmp/continuous.rvt" ui 1800; done
for case in derived eclipse; do
    project="$media/uhd60-8.rvt"
    clip="$media/uhd60-0.mp4"
    if [[ $case == eclipse ]]; then
        project="$tmp/eclipse.rvt"
        clip="$tmp/tagged.mp4"
    fi
    RVE_DECODER=vt run after "vt-$case" trace "$project" ui 360
    "$tmp/after" surfaces "$clip" "$out/$case" >"$out/$case.log" 2>&1
done
python3 scripts/p55_report.py "$out"
