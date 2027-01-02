# Rust Video Engine · macOS prototype

A macOS video playback and multi-track editing prototype by [Dung Pham](https://github.com/daymanondev). It uses FFmpeg directly for decoding and resampling, wgpu on Metal for drawing and CPAL on Core Audio for sound. The library and the player share the same renderer.

[Timeline editor](docs/timeline.md) · [P8.4 phone media & streamcopy export](docs/p84.md) · [P8.3 caption & silence cutting](docs/p83.md) · [P8.2 dialogue isolation](docs/p82.md) · [P8.1 automatic captions](docs/p81.md) · [P5.8 everyday playback and eight-track stalls](docs/p58.md) · [P5.7 eight-track frame pacing](docs/p57.md) · [P5.6 five-minute playback](docs/p56.md) · [P5.5 eight-track 4K60](docs/p55.md) · [P5.4 replay memory and 4K60](docs/p54.md) · [P5.3 replay and UHD60](docs/p53.md) · [P5.2 playback and memory](docs/p52.md) · [P5.1 seek and preview comparison](docs/p51.md) · [P5 multi-track benchmarks](docs/p5.md) · [Library example](src/lib.rs) · [Decoder](src/decode.rs) · [Color and rotation shader](src/video.wgsl) · [P4.2 audio performance](docs/p42.md) · [P4.1 startup and memory](docs/p41.md) · [P4 audio and A/V sync](docs/p4.md) · [P3.3 seeking and playback](docs/p33.md) · [P3.2 adaptive cache](docs/p32.md) · [P3.1 benchmarks and raw data](docs/p31.md) · [P3 measurements](docs/p3.md) · [Initial methodology](#measurement-boundaries) · [MIT](LICENSE)

## Try a local clip

Use an Apple Silicon Mac with Xcode command line tools, Rust, pkg-config and FFmpeg 8.1 development libraries. Open 8-bit SDR H.264 or HEVC (`hvc1` / `hev1`) MP4/MOV clips — including portrait/rotated phone recordings (`DISPLAYMATRIX`), full-range `yuvj420p` / BT.601, variable-frame-rate (VFR) streams, non-zero `start_time` offsets and fragmented MP4s without `nb_frames`. 10-bit and HDR clips fail explicitly with an SDR conversion message. See [P8.4 benchmarks and design notes](docs/p84.md).

```sh
cargo run --release --locked -- play /path/to/input.mp4
```

Click the video or press Space to play/pause. Drag the waveform to seek. Left/Right step one frame, Home/End jump to the beginning/end, R rotates clockwise and Escape exits. During a drag, a compatible proxy supplies previews. Releasing the pointer requests the exact source frame. Playback and frame stepping use the original unless you explicitly prepare lossless edit media. The raw stream always reads the original.

## Edit multiple tracks

[Open the timeline guide](docs/timeline.md) for drag-and-drop editing, keyboard controls, relative-path projects and MP4, PNG or WAV export. Each clip shows its [audio waveform](docs/timeline.md#audio-waveforms) decoded in the background. Use the [clip inspector](docs/timeline.md#rotate-detach-audio-and-level-sliders) to rotate clips 90 degrees, detach audio onto its own track, isolate spoken dialogue locally with [Keep Voice and a 10-second live A/B preview](docs/p82.md) (**V** / **A**), automatically [duck background music](docs/timeline.md#background-music-and-speech-ducking) during speech, or drag live volume and opacity sliders. Unsaved edits trigger [autosave and crash recovery](docs/timeline.md#autosave-crash-recovery-and-missing-media), missing clips are flagged for relinking, and scrubbing automatically builds cached half-size proxies. Press **C** or click **CC** to open the [captions sidebar](docs/timeline.md#captions-and-srt-burn-in), generate [local automatic captions with `whisper.cpp`](docs/p81.md) (**T** or **Auto Captions**), import or export SRT files, edit Unicode subtitles in place and burn them identically into preview and MP4 export. Use [Cut Preview for captions and silent pauses](docs/p83.md) (**U** / **L** or **Cut** / **Cut Silence**) to audition and ripple-cut dead air or unwanted lines across video, dialogue, and captions in one undo step while keeping background music continuous. External tools and AI agents can inspect revisions, preview edits with thumbnails and listening WAV samples, and apply revision-checked batch patches via [CLI or local MCP over stdio](docs/timeline.md#agent-patches-and-local-mcp-server). Drag a clip edge to trim it or choose [Ripple](docs/timeline.md#trim-and-ripple-delete) to remove a clip and close its gap. [Zoom, scroll and snap](docs/timeline.md#zoom-scroll-and-snap) help line up cuts at frame precision. Use [Undo and Redo](docs/timeline.md#undo-and-redo) with **Command+Z** and **Command+Shift+Z**. Click **Export** or press **E** to [save the current edit as MP4](docs/timeline.md#export-an-mp4).

```sh
cargo build --release --locked
engine=target/release/rust-video-engine
"$engine" timeline demo grid.rvt input.mp4 8 grid
"$engine" timeline preview grid.rvt
```

The grid uses eight different sections of a single input with at least 307 frames. Drag the **SEEK** ruler to preview a position and release for the exact source frame. Run `scripts/proxy.sh input.mp4` to enable half-size drag previews. The [P5.1 comparison](docs/p51.md) measures full-resolution startup, exact jumps, repeated jumps and window playback against P5. It reports proxy results separately. The [P5.2 study](docs/p52.md) traces frame gaps, tests separate HD and UHD files at 30 and 60 FPS and samples memory during repeated edits. The [P5.3 report](docs/p53.md) measures how quickly motion resumes after a seek and what that costs in memory. [P5.4](docs/p54.md) reduces peak resident memory from 707 to 474 MiB on the eight-track reference replay while keeping median time to motion near 57 ms. It also tests a 2160p60 NASA animation. [P5.5](docs/p55.md) measures GPU buffer reuse across eight 4K60 tracks, including 30-second runs, HD replay and separate VideoToolbox tests. [P5.6](docs/p56.md) compares CPU, peak memory and frame pacing over five minutes on 1, 2, 4 and 8 tracks. It adds opt-in VideoToolbox layers that feed Metal directly. [P5.7](docs/p57.md) measures startup and synchronized cuts on eight tracks with the same decoder split on both builds. [P5.8](docs/p58.md) checks ordinary one- and two-track HD playback separately from delays between cuts on eight UHD60 tracks.

## Audio preview and WAV export

Playback starts with sound on a supported stereo output. Press **M** or click the speaker to mute. **Up/Down** adjust the original audio in five percentage point steps. Drop a local audio file onto the window to add or replace one background track. This pauses playback while the player loads the mix. Press **Space** to resume, **[** or **]** to adjust the background level and **Backspace** to remove the background track.

The gold waveform shows the original. Teal shows the background. Drag either matching slider for finer control. The waveforms show peak levels before gain. Loading a new mix resets gains to 80% original and 20% background. The original plays at 100% by itself. Session controls do not modify the input file or carry over to the command line.

```sh
cargo build --release --locked
engine=target/release/rust-video-engine
"$engine" play input.mp4 background.wav
"$engine" extract input.mp4 original.wav
"$engine" mix input.mp4 background.wav mix.wav 0.8 0.2
```

Both export commands write a new stereo 48 kHz PCM16 WAV matching the video length. Short tracks end in silence and long ones are trimmed. The two optional linear gains range from 0 to 1 and default to 0.8 and 0.2. The mixer clamps peaks, so reduce levels if the sum clips. Exports refuse to overwrite existing files.

The CLI and [audio::export_wav](src/audio/wav.rs) process 8,192 stereo frames per block. They write one project-length WAV and refuse projects beyond the classic RIFF size limit (about 6 hours 13 minutes at 48 kHz). The older `Mix::open` library API still holds the entire mix in memory and is limited to about 11 minutes 39 seconds at 48 kHz.

### Preview memory and startup

The [P4.1 benchmark](docs/p41.md) compares launch time and peak resident memory with P4. Preview starts after the first 8,192 stereo frames per track are ready. The waveform appears when background decoding finishes. Seeking beyond the decoded region can delay audio while the worker catches up.

Each track keeps eight pages of stereo float audio in RAM (512 KiB of PCM), worker buffers and a page index. For exact seeks, the worker stores decoded audio in a private temporary file. Blocks of 128 frames with identical left and right values store one channel. All-zero blocks need no sample data. Other blocks retain both channels. Closing the track releases the file.

The scratch file can use up to 22 MiB per minute at 48 kHz. The preview limit is 268,435,456 stereo frames, about 93 minutes at 48 kHz, and up to 2 GiB of scratch space per track. Allow enough free space for both tracks. See [P4.2 measurements and limitations](docs/p42.md) for CPU time, temporary storage and WAV export memory.

Set `RVE_AUDIO=0` to play video only. The player can fall back to video alone if the default output is unavailable or the original track cannot load. Explicit background loading reports errors. See [P4 audio measurements](docs/p4.md) for the original mixer and sync methodology.

## Seeking and playback on the original

The [P3.3 comparison](docs/p33.md) measured first-visit p95 of **75.37 ms** on an Apple M4 Pro, down from 165.06 ms in a fresh P3.2 run. The seek benchmark used 57.45 MiB more peak resident memory. See the [individual runs and timing data](docs/p33/measurements.md) for the playback results and outliers.

The software player scales H.264 decoder threads from 4 to 12 for sources up to 2,073,600 pixels. Nearby forward H.264 requests can reuse decoder state. Set `RVE_FAST_SEEK=0` for the old four-thread seek policy. Playback prepares one frame ahead and waits for its deadline. When audio is ahead by less than three frames and less than 100 ms, the player requests consecutive pictures to recover. Longer stalls can still cause frame skips to preserve sync. Set `RVE_EARLY_FRAME=0` to request the next frame at the deadline. Run `target/release/rust-video-engine pace /path/to/input.mp4` to record 900 video-only presentation intervals as CSV on a clip with at least 901 frames.

## Adaptive caching for repeated edits

The default software player keeps recently edited regions available for the current session. No preparation command is needed. When marked frames leave RAM, the player can use up to 128 MiB of temporary file space per source. The file closes with the decoder. Set `RVE_ADAPTIVE=0` for RAM-only playback.

In the [P3.2 six-region benchmark](docs/p32.md), return p95 fell from 172.77 ms to 4.83 ms. First visits still took 166.81 ms at p95. See the [per-run results](docs/p32/measurements.md) and [request trace](docs/p32/requests.csv) for the full comparison.

## Optional preparation for faster first visits

[Measured on an Apple M4 Pro](docs/p31.md), full-resolution release p95 was **16.52 ms** with prepared all-intra media, 186.55 ms on the original alone and 171.47 ms on the P3 baseline. Preparation took 15.89 seconds and opening the prepared input took 3.30 seconds. See [per-run results](docs/p31/measurements.md) for playback memory and GPU timings.

Use a local copy of a trusted clip. The commands below create a small preview and a **large** lossless edit file alongside it. They require an FFmpeg build with libx264 and the VideoToolbox encoder.

```sh
cargo build --release --locked
clip=/absolute/path/to/input.mp4
scripts/proxy.sh "$clip"
target/release/rust-video-engine prepare "$clip"
target/release/rust-video-engine play "$clip"
```

- `prepare` encodes every frame independently. The 28 MB reference input required another 1.74 GB for the edit copy. Use `prepare-compact` instead for an eight-frame GOP, or skip preparation to keep using the original.
- Preparation compares all visible YUV bytes against the original and checks frame timing before publishing the local `.rve` directory. The player checks both file hashes on open. Missing or stale edit media falls back to the source. Keep files unchanged during playback and only use trusted sidecars. Move the generated directory away to disable or regenerate it.
- `RVE_NATIVE=1 target/release/rust-video-engine play "$clip"` selects the experimental VideoToolbox surface path for the original. This bypasses prepared media, source caching and CPU plane uploads. A proxy can still handle scrubbing. The native renderer requires IOSurface-backed NV12 video-range frames and waits for Metal completion before releasing each frame. This setting applies to the player and smoke tests.
- Run `target/release/rust-video-engine surfaces "$clip" bench/surfaces` to compare mapped and native rendering with the same VideoToolbox decoder settings.

## Data flow

1. Rust uses ffmpeg-sys-next directly with libavformat and libavcodec. One worker owns the active decoders. Sequential reads drain the decoder. A distant seek starts at a keyframe, flushes stale data and decodes to the exact target timestamp. At most one pending target waits behind the active operation.
2. Each plane is uploaded with its source stride to reusable R8 textures. The WGSL shader converts limited-range or full-range BT.709/BT.601 YUV420 to RGB, accounts for left chroma siting and composes intrinsic container orientation (`DISPLAYMATRIX`) with user quarter-turns in one pass. wgpu uses Metal. The player also draws a transport strip.
3. The library can draw to an offscreen target or to a window. Use readback only for validation and offline output. The window avoids CPU readback. The optional native path shares VideoToolbox `420v` and `420f` surfaces with Metal directly.

Tested on Apple M4 Pro, macOS 27.2, Rust 1.91.1, FFmpeg 8.1.1 and wgpu 26.0.1. Supports 8-bit SDR H.264 and HEVC clips with even dimensions, fixed coded format, container rotation metadata, full-range/BT.601 color, VFR timestamps, non-zero `start_time`, fragmented containers without `nb_frames` and mixed-FPS timelines. Zero-based CFR streams keep an index-free fast path. 10-bit/HDR, Windows and non-orthogonal/mirrored rotation matrices are not supported yet. When video pixels are unmodified, MP4 export uses FFmpeg video `streamcopy` (`-c:v copy`) while re-encoding only the mixed 48 kHz AAC audio; otherwise it renders through the GPU compositor and VideoToolbox H.264 encoder.

## Initial measurements

Median of three local runs on an Apple M4 Pro. The source was a 30 fps, 1080 × 1920 H.264 clip with 3,305 frames. The 540 × 960 proxy uses a shorter keyframe interval, different bitrate and no audio.

| Operation | Source p50 | Source p95 | Proxy p50 | Proxy p95 |
| --- | ---: | ---: | ---: | ---: |
| Sequential read and draw | 1.67 ms | 3.99 ms | 1.45 ms | 4.01 ms |
| Read and rotate 90° | 1.69 ms | 4.43 ms | 1.44 ms | 3.96 ms |
| Seek and draw | 82.21 ms | 173.22 ms | 5.45 ms | 8.37 ms |

The largest difference was in seeking. The proxy also changes the encoding, so the difference cannot be attributed to resolution alone. The 105 seek targets in each run matched timestamp and sampled pixel checks. No media, application bundle or generated reports are included in this repository.

## Local checks

The scripts below use a private reference clip. To repeat the workflow with your own input, use a 3,305-frame clip matching the description above. The demo script assumes 1080 × 1920 at 30 fps. Results depend on the content. The report requires Python 3. The bundle script copies your input into an ad hoc signed app for this Mac, linked against local FFmpeg libraries.

```sh
SRC="/absolute/path/to/your-reference-clip.mp4"
test -f "$SRC" || exit 1
cargo fmt --check
cargo clippy --release --locked --all-targets -- -D warnings
VIDEO_SAMPLE="$SRC" cargo test --release --locked -- --include-ignored
scripts/bundle.sh "$SRC"
open "Rust Video Engine.app"
```

For a new timed run, close other workloads and use a fresh output directory. The following commands regenerate the reference results in bench and replace the generated local proxy, demo and report.

```sh
set -o pipefail
scripts/measure.sh "$SRC"
"Rust Video Engine.app/Contents/MacOS/RustVideoEngine" smoke-bundle 2>&1 | tee bench/bundle-check.txt
scripts/demo.sh "$SRC"
python3 scripts/report.py
open bench/index.html
```

To try the smaller proxy directly, run `target/release/rust-video-engine play .local/proxy.mp4`. For the reference clip the verifier uses frames 0, 41, 70, 1985, 2014 and the final frame. The commands verify, bench, smoke and smoke-bundle target this fixture.

## Measurement boundaries

Three runs per input. Per run, read all 3,305 frames twice (normal and 90°), discard the first 30 timings from each pass, then perform 105 deterministic seeks with five warmups. Seek targets are (1217 × i + 173) modulo 3300. Validate exact PTS and compare sampled pixels from each YUV plane with a sequential pass. Separate pixel validation compares rotated readbacks with a CPU index permutation and sparse color samples with a CPU BT.709 calculation.

Total latency includes the decoder call, upload, GPU draw and blocking wait for GPU completion. It excludes setup, verification, display and encoding. The upload/render column includes queue and synchronization overhead. It is not GPU-only execution time. Reported percentiles are medians of the three per-run nearest-rank percentiles. The window smoke test rotates twice during 151 consecutive presentations and seeks to frame 1985. It measures application present calls, not the display's scan-out.

## License

[MIT](LICENSE) for this project's code. FFmpeg and other dependencies have their own licenses.

## VideoToolbox decoder

The software decoder is the default. Set `RVE_DECODER=vt` for a strict VideoToolbox run, or `RVE_DECODER=cpu` for software. For example, run `RVE_DECODER=vt cargo run --release --locked -- play /path/to/clip.mp4`. The mapped decoder requests VideoToolbox frames, skips GOP preroll before mapping the target buffer, and splits interleaved NV12 chroma for the existing shader. This path still uploads planes to Metal. An unavailable backend or unsupported format fails explicitly, so measurements never silently switch decoders.

## Scrub previews

Run `scripts/proxy.sh /absolute/path/to/clip.mp4` once to create `clip.mp4.proxy.mp4` alongside a local source. The local bundle script generates the same companion file for its own copy. Use files made for that exact source. The player checks modification time, aspect ratio, frame count, rate and the first frame. It falls back to the original when the proxy is missing or fails. These checks cannot identify an unrelated file with the same metadata.

The proxy uses half-size H.264 with a 15-frame GOP. Its decoder and textures stay independent of playback. The window title shows **Proxy** while previewing. Release can take longer than a drag update because the source decoder may need to traverse a long GOP.

## Frame cache

Playback keeps visible YUV rows in a per-source LRU. The original has a 48 MiB pixel budget and the proxy has 8 MiB, with at most 128 entries each. These limits exclude decoder, driver and application memory. A frame larger than its budget bypasses the cache. Small backwards misses rebuild a short run of earlier frames. The worker uses idle time to decode up to five upcoming source frames, checking for new requests between frames. It does not prefetch during proxy scrubbing.

The raw `Decoder` and `bench` paths remain available for comparisons without the cache.

## P3 benchmark

See [P3 measurements and reproduction steps](docs/p3.md) for the separate drag, release, cache, playback and VideoToolbox results. On the reference clip, drag p95 fell from 172.76 to 8.46 ms with a proxy. Full-resolution release still took 173.73 ms at p95.
