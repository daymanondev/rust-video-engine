"""Prepare independent, local test streams from a single private 30 FPS clip."""

import argparse
import json
import shutil
import subprocess
from pathlib import Path

SIZES = {"hd30": (1080, 30), "hd60": (1080, 60),
         "uhd30": (2160, 30), "uhd60": (2160, 60)}
TRACKS = (2, 4, 8)


def prepare(source, folder, engine, variants=SIZES):
    folder.mkdir(parents=True)
    original = folder / "original.mp4"
    shutil.copyfile(source, original)
    for n in TRACKS:
        subprocess.run([engine, "timeline", "demo", folder / f"ref-{n}.rvt",
                        original, str(n), "stack"], check=True)
    template = json.loads((folder / "ref-8.rvt").read_text())
    for name in variants:
        width, fps = SIZES[name]
        height = width * 16 // 9
        print(f"Preparing {name}", flush=True)
        for i in range(8):
            dest = folder / f"{name}-{i}.mp4"
            subprocess.run([
                "ffmpeg", "-nostdin", "-v", "error", "-n", "-ss", str(13 * i),
                "-i", original, "-t", "12", "-map", "0:v:0", "-map", "0:a:0",
                "-vf", f"fps={fps},scale={width}:{height}:flags=bicubic,format=yuv420p",
                "-colorspace", "bt709", "-color_range", "tv",
                "-c:v", "h264_videotoolbox", "-b:v", "16M" if width == 2160 else "5M",
                "-g", str(2 * fps), "-bf", "0", "-c:a", "aac", "-ar", "48000",
                "-ac", "2", "-b:a", "160k", dest], check=True)
            meta = json.loads(subprocess.check_output([
                "ffprobe", "-v", "error", "-of", "json", "-show_streams", dest]))
            video, audio = meta["streams"]
            if (video["codec_name"] != "h264" or video["width"] != width or
                    video["height"] != height or video["r_frame_rate"] != f"{fps}/1" or
                    int(video["nb_frames"]) != 12 * fps or audio["codec_name"] != "aac" or
                    audio["channels"] != 2 or float(audio["duration"]) < 11.9):
                raise ValueError(f"Unexpected media in {name} lane {i + 1}")
        for n in TRACKS:
            tracks = []
            for i in range(n):
                clip = dict(template["tracks"][i][0], path=f"{name}-{i}.mp4", source=0,
                            length=12 * fps, gain=1 / n, opacity=1 / (i + 1))
                tracks.append([clip])
            project = dict(template, tracks=tracks, size=[width, height], rate=[fps, 1])
            (folder / f"{name}-{n}.rvt").write_text(json.dumps(project, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("folder", type=Path)
    parser.add_argument("engine")
    parser.add_argument("--variant", choices=SIZES, action="append")
    args = parser.parse_args()
    prepare(args.source, args.folder, args.engine, args.variant or SIZES)
