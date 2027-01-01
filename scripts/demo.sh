#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
src="${1:?Pass the absolute path to the 30 fps 1080x1920 sample}"
bin=target/release/rust-video-engine
# Rust and Metal render the frames. FFmpeg fits each orientation into a
# common square canvas and encodes the resulting silent preview.
segment() {
  "$bin" stream "$src" "$1" 90 "$2" |
    ffmpeg -v error -f rawvideo -pixel_format rgba -video_size "$3" -framerate 30 -i - \
      -vf "scale=$4:out_color_matrix=bt709,pad=1024:1024:(ow-iw)/2:(oh-ih)/2,format=yuv420p" \
      -f rawvideo -
}
{
  segment 41 0 1080x1920 576:1024
  segment 41 1 1920x1080 1024:576
  segment 1985 0 1080x1920 576:1024
} | ffmpeg -v error -y -f rawvideo -pixel_format yuv420p -video_size 1024x1024 -framerate 30 -i - \
    -c:v h264_videotoolbox -b:v 5500k -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
    -movflags +faststart bench/demo.mp4
ffprobe -v error -show_entries stream=nb_frames,width,height,duration bench/demo.mp4
