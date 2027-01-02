#!/bin/bash
# Prepare the same silent, tagged NASA control for all paired studies.
set -euo pipefail
src=${1:?Expected NASA SVS 5093 total eclipse MP4}
tmp=${2:?Expected a fresh project directory}
engine=${3:?Expected a release executable}
test "$(shasum -a 256 "$src" | cut -d' ' -f1)" = 1fe361de0fc45995f040a685b87ce8456b05946a6016161ada0d1dd82a42fecd
# The file lacks matrix and range tags. No video transcoding or resampling.
# Both trace builds require an audio clock, even with silent output.
ffmpeg -v error -nostdin -n -i "$src" -f lavfi -i anullsrc=r=48000:cl=stereo \
    -map 0:v:0 -map 1:a:0 -t 53.55 -c:v copy -c:a aac \
    -bsf:v h264_metadata=matrix_coefficients=1:video_full_range_flag=0 "$tmp/tagged.mp4"
for v in source tagged; do
    input=$src
    if [[ $v == tagged ]]; then input="$tmp/tagged.mp4"; fi
    ffmpeg -v error -i "$input" -map 0:v:0 -c copy -bsf:v filter_units=pass_types=1-5 \
        -f hash -hash sha256 - >"$tmp/$v.slices"
    for offset in 0 20 40; do
        ffmpeg -v error -ss "$offset" -i "$input" -map 0:v:0 -frames:v 60 \
            -f framemd5 - >>"$tmp/$v.checks"
    done
done
cmp "$tmp/source.slices" "$tmp/tagged.slices"
cmp "$tmp/source.checks" "$tmp/tagged.checks"
"$engine" timeline demo "$tmp/eclipse.rvt" "$tmp/tagged.mp4" 8 stack
python3 - "$tmp/eclipse.rvt" <<'PY'
import json
from pathlib import Path
import sys

path = Path(sys.argv[1])
project = json.loads(path.read_text())
if project["size"] != [3840, 2160] or project["rate"] != [60, 1]:
    raise ValueError("Expected a 3840 by 2160, 60 FPS source")
for i, lane in enumerate(project["tracks"]):
    lane[0].update(source=i * (3213 - 420) // 7, length=420, muted=False)
path.write_text(json.dumps(project))
PY
