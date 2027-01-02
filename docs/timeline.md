# Edit a multi-track project

Use the [macOS build prerequisites](../README.md#try-a-local-clip). The timeline is a separate window from the single-clip player. Both use FFmpeg, Rust and Metal. A project stores edits as JSON and leaves the original files intact.

## Open a demo

```sh
cargo build --release --locked
engine=target/release/rust-video-engine
"$engine" timeline demo grid.rvt input.mp4 8 grid
"$engine" timeline preview grid.rvt
```

The demo uses 300 frames from each of eight different positions in a single clip. It needs at least 307 source frames. Use 2 or 4 for fewer tracks. Use `stack` to blend every layer over the full image, as in the [P5 benchmark](p5.md).

For a local, ad hoc signed macOS app, run `scripts/timeline_bundle.sh "$VIDEO_SAMPLE"` with an absolute input filename. Open `Rust Timeline.app` inside `.local/p5-demo/`. Keep the folder together. The app starts paused on `demo.rvt`, a copy of the eight-track grid. Drop `grid-2.rvt` or `grid-4.rvt` onto the window to switch projects. The script accepts a new destination directory as its second argument and refuses to replace an existing directory. The app uses the local FFmpeg libraries. The bundle script also prepares a half-size proxy for the sample.

## Try VideoToolbox layers on macOS

The timeline uses software decoding by default. To try the [P5.6 configuration](p56.md), leave `RVE_DECODER` unset and specify how many track slots should use VideoToolbox.

```sh
env -u RVE_DECODER RVE_TIMELINE_NATIVE=4 "$engine" timeline preview grid.rvt
```

The first four slots use VideoToolbox when active. Any remaining slots use software. The limit can range from 0 to 16. A value of 0 disables native layers. The option applies to the editor and its playback traces. It leaves project files and exports unchanged. Remove the variable to restore the default.

Native layers require IOSurface-backed, video-range NV12. Unsupported frames return an error. The compositor skips its HD rendered-replay cache when using native layers. In the [short selection runs](p56/measurements.md#short-selection-runs), eight simultaneous native tracks fell far behind the playback clock. Start with a lower limit if playback stalls.

## Measure playback on a stacked project

[P5.7](p57.md) prepares a picture at playback start and can look ahead across contiguous cuts in the same source or a rewind to frame zero. This applies to high-rate UHD layers in projects with at least eight tracks. In mixed mode, pairs of software layers with matching dimensions can reuse one temporary upload buffer. The second group must wait for the first transfer to finish before writing to the shared buffer.

For a basic edit, use one or two tracks at the original resolution with the default decoder. To check playback, run `"$engine" timeline demo basic.rvt input.mp4 2 stack` and then `"$engine" timeline preview basic.rvt`. Use 1 for a single clip.

[P5.8](p58.md) starts decoding both groups together and waits only before reusing a buffer. On macOS, high-rate UHD workers in mixed projects with eight or more tracks also request interactive priority. This may leave less CPU time for other apps. Run `scripts/p58.sh "$VIDEO_SAMPLE"` for three quick8 pairs against P5.7. The report separates gaps between cuts from startup and the cut itself.

Run `scripts/p57.sh "$VIDEO_SAMPLE"` for three short comparisons with four native and four software layers on each build. The original P5.6 runner still uses a software-only P5.5 baseline.

The [P5.5 report](p55.md) compares eight-track 4K60 traces and includes an interval chart for the two 30-second timelines. For playback with at least eight project tracks and a source at or above 3840 × 2160 pixels and 50 FPS, the compositor waits for the preceding plane copies before requesting another batch. This allows workers to reuse their mapped upload buffers. A slow transfer can delay the next batch. Paused seeks and transient scrubs do not take this wait.

The [P5.2 report](p52.md) explains the timings and memory budgets. These opt-in commands write CSV to standard output. Use a stack with every lane visible throughout the measurement.

```sh
"$engine" timeline demo stack.rvt input.mp4 8 stack
"$engine" timeline trace stack.rvt ui 150
"$engine" timeline trace stack.rvt video 150
"$engine" timeline stages stack.rvt
"$engine" timeline soak stack.rvt 40
"$engine" timeline resume stack.rvt 0 5
```

- `trace` runs through the requested timeline index. It mixes audio with silent output and records presentation gaps. The `video` control omits panel drawing but preserves the viewport. Normal preview always draws the panel.
- `stages` measures 100 offscreen pictures with GPU waits between upload, video and panel passes. It runs without audio.
- `soak` expects one clip of at least 300 frames per lane starting at zero. It plays 90 intervals per cycle, samples process RSS, splits a clip, toggles mute twice and rejoins the pieces. It checks that the project is unchanged after each cycle and never saves the test edits.
- `resume` takes a delay in milliseconds and a visit count. It times a settled seek to frame 170, the next Play action and 15 subsequent presentations. It requires the same project layout as `soak`. See [P5.3](p53.md) for the first-use and repeat timings, extra decoder memory and UHD60 results. [P5.4](p54.md) repeats the comparison with a shared cache of rendered frames.

## Scrub a timeline

Drag the gold **SEEK** ruler above the clips. The editor pauses and requests a preview at the pointer. Drag the center of a clip to move it or either edge to trim it. Release the ruler to restore the exact source frame. The preview label identifies the use of a proxy. Projects and exports continue to reference the original.

To enable half-size previews for your own source, run the following command before dragging.

```sh
scripts/proxy.sh input.mp4
```

The script creates a sibling `input.mp4.proxy.mp4` with the VideoToolbox H.264 encoder. It leaves existing files alone. Prepare one proxy per source. The editor checks freshness, dimensions, aspect ratio, rate and frame count at the start of a drag. Sources without a usable sibling proxy automatically generate a half-size proxy in the background inside a managed cache directory (`RVE_PROXY_DIR`, or the system temp directory under `rust-video-engine-proxies`), capped at 256 MiB with least-recently-used eviction. Set `RVE_AUTO_PROXY=0` to disable background generation. Run `timeline proxy PROJECT.rvt` to warm the cache ahead of time or `timeline clear-proxies` to remove cached files. Manual sibling proxies always take precedence, and exports continue to use the originals. Cache cleanup only recognizes names of the form `rve-<32 lowercase hexadecimal digits>.proxy.mp4`. It leaves older unprefixed cache entries and other files alone. Older entries may take up space until you remove them separately.

A drag uses a separate worker group. One request can be in flight while the newest pointer position replaces pending input. The editor samples motion after an initial 66 ms window and then at intervals of at least 33 ms. Superseded work can stop between decoder operations. Input sampling, event dispatch and display refresh add latency beyond the [offscreen scrub measurements](p51.md).

## Edit in the window

Click a clip to select its track and set the playhead. Drag the center of the clip horizontally or onto another existing track to move it. A rejected edit leaves the project unchanged. A gold outline marks the selected clip.

| Control | Action |
| --- | --- |
| SEEK ruler | Drag for a transient preview and release for the exact source frame |
| Space or video click | Play or pause from the playhead |
| Left / Right, Home / End | Step one frame or jump to a project boundary |
| Up / Down | Select a track |
| Command+Z or Undo | Undo the last change |
| Command+Shift+Z or Redo | Reapply the last undone change |
| X | Split just before the current frame |
| J | Join the selected clip to its next contiguous piece. Select the left piece first |
| I / O | Keep frames from the playhead onward or through the playhead, inclusive |
| M | Toggle mute and retain the previous gain |
| R | Rotate the selected video clip 90 degrees clockwise |
| D | Detach the selected video clip's audio onto an audio-only track |
| K or Duck | Toggle automatic speech ducking (-10 dB gain envelope) on the selected clip |
| Shift+K or Shift+Click Duck | Recompute the ducking envelope after dialogue or caption changes |
| V or Keep Voice | Run a 10-second local AI dialogue preview on the selected clip, or click **Apply Voice** to commit the full clip |
| Shift+V | Isolate the full selected clip directly without running the 10-second preview first |
| Option+V | Cycle the local dialogue model between **Bandit v2** (`CC-BY-SA-4.0`) and **UVR Voc-FT** (`MIT`) |
| A | Toggle live **A** (`Original`) vs **B** (`Dialogue`) playback while a 10-second dialogue preview is active |
| Option+Minus / Option+Equals | Nudge the selected clip's gain envelope at the playhead by 5% |
| Minus / Equals | Decrease or increase clip gain by five percentage points |
| Left / Right bracket | Decrease or increase opacity by five percentage points |
| G | Arrange video clips by track in a grid on the existing canvas and reset opacity to 100% |
| Drag a clip edge | Preview the first or last retained frame. Release to trim or press Escape to cancel |
| Pinch or Command+Scroll | Zoom the timeline around the pointer (or the playhead when outside the tracks) |
| Command+= / Command+- / Command+0 | Zoom in, zoom out or fit the full timeline |
| Horizontal swipe, Shift+Scroll or scrollbar | Pan horizontally when zoomed in. Click the zoom readout to fit |
| N or Snap | Toggle magnetic snapping for trim and move drags |
| C or CC | Show or hide the captions sidebar |
| T | Start automatic speech captions with local `whisper.cpp` |
| U / Shift+U | Preview cutting video under the active caption (`U`), or cut immediately without preview (`Shift+U`) |
| L / Shift+L / Option+L | Preview stripping silent pauses (`L`), strip immediately (`Shift+L`), or cycle minimum pause preset (`Option+L`) |
| Enter / A (in Cut Preview) | Apply active Cut Preview as one undo step (`Enter`), or toggle `B: After Cut` vs `A: Original` (`A`) |
| B | Toggle burned-in caption visibility |
| Hold Option (Alt) while dragging | Temporarily bypass snapping |
| Delete / Backspace | Remove the selected clip, leaving a gap |
| Ripple or Shift+Delete / Shift+Backspace | Remove the selected clip and move later clips on its track earlier by its duration |
| S | Save the current project |
| E or Export | Export the current timeline to MP4. Press Escape to cancel |
| Escape or close | Exit. When there are unsaved edits, close again to discard them |

Drop a supported video to add it at the playhead on a new track. A new video initially covers the canvas. Adjust opacity or press G to see earlier tracks. Dropping a standalone WAV, MP3, M4A, FLAC or AAC adds an audio-only clip through the end of the timeline with 20% gain. Dropping a `.srt` subtitle file imports its cues (as one undo step) and opens the captions sidebar. Dropping a revision-checked `.json` [agent patch](#agent-patches-and-local-mcp-server) validates and applies the entire batch as one undo step (opening the captions sidebar if captions changed). Save before dropping another project. Opening a different project starts a new history.

## Trim and ripple delete

**Trim a clip.** Drag the vertical grip at either end. The viewer shows the first or last frame you will keep. The status line shows the source range and the new length in frames. Drag inward to shorten a clip or outward to recover available footage. At least one frame remains. The edge stops at a neighboring clip or the source boundary. An audio-only clip can extend to the project end, with silence past its available samples. Trimming leaves the other clips in place. For very short clips, use the arrow keys with **I** or **O** for precise cuts.

**Remove a section.** Press **X** at each end of the section, click inside the middle clip and choose **Ripple**. For example, deleting the middle of three adjacent three-second clips produces six seconds of continuous video on a single track. The last clip keeps its original source frames and attached audio. Existing gaps keep their length. At least one clip must remain in the project.

Ripple affects only the selected track. Music and overlays on other tracks keep their timeline positions and can outlast the edited video. Check their timing before export. Choose **Delete** to leave the removed clip's time empty instead.

Each completed drag or ripple deletion takes one undo step. Cancel a drag with **Escape** to leave the project and redo history unchanged. Resizing the window or switching away also cancels a drag.

## Zoom, scroll and snap

Use a two-finger pinch, **Command+Scroll**, or **Command+=** / **Command+-** to zoom from the full timeline (`1.0x`) down to individual frames. Pointer zooming anchors the frame under the cursor. The ruler switches to finer ticks as you zoom in. Press **Command+0** or click the zoom label beside the scrollbar to fit the whole project again.

When zoomed in, pan horizontally with a trackpad swipe, **Shift+Scroll**, or by dragging the scrollbar thumb. Stepping frames, editing, or playing advances the view automatically to keep the playhead in sight.

Dragging a clip's center now draws a live target outline. A gold outline marks a valid placement, while red marks an overlap that will be rejected on release. Magnetic **Snap** starts enabled and pulls moving or trimmed edges within 8 pixels of the playhead, timeline boundaries, or clip edges on any track. A teal vertical guide appears when locked onto a target. Press **N** or click the **Snap** button to toggle snapping, or hold **Option (Alt)** while dragging to bypass it temporarily.

## Audio waveforms

Each timeline clip displays its audio peak waveform directly inside its bar so you can spot speech, music beats and silent gaps while splitting, trimming or lining up cuts.

- Waveforms are decoded on a single background thread at 48 kHz using a multi-resolution peak pyramid (256-sample base blocks, absolute max across stereo channels so opposite-phase signals never cancel). Playback, scrubbing and frame presentation stay responsive while peaks load progressively.
- Each unique source file is cached once across the session (up to 32 MiB). Splitting, trimming, moving, undoing and redoing reuse the cached peaks immediately without re-decoding.
- Zooming in queries finer levels of the pyramid down to sub-frame precision. Clip labels sit in a header strip above the waveform trough for projects with up to eight tracks; larger timelines switch to a compact overlay layout.
- Bar heights scale with clip gain (using square-root perceptual scaling). Audio-only clips render in bright mint-teal, video clips with audio in ice-white, muted clips in dimmed gray, and zero-gain clips show only the baseline.
- `timeline poster` decodes waveforms synchronously so exported preview PNGs match the editor window.

## Rotate, detach audio and level sliders

The inspector strip directly below the toolbar acts on the clip selected at the playhead:

- **Rotate 90 (`R`).** Rotates the selected video clip clockwise in 90-degree quarter-turns (`0`, `90`, `180`, `270`). The button and clip header show the current angle. Video frames fit inside the clip rectangle with black letterbox bars when rotated between portrait and landscape. Joining requires matching rotation angles.
- **Detach Audio (`D`).** Moves the selected video clip's audio (preserving its source range, gain, mute state and gain envelope) onto the first non-overlapping audio-only track below it, creating a new track if needed (up to the 16-track limit). The original video clip's gain drops to `0%` to prevent audio doubling and clears its waveform and envelope. The operation checks that the media contains audio samples in that range and counts as one undo step.
- **Duck (`K`).** Toggles automatic speech ducking on the selected clip using a smooth gain envelope stored in the project file. See [Background music and speech ducking](#background-music-and-speech-ducking).
- **Keep Voice / Apply Voice (`V`).** Extracts spoken dialogue locally via ONNX Runtime, starting with a 10-second live **A/B** preview before committing the full clip. See [AI dialogue isolation and 10-second A/B preview](#ai-dialogue-isolation-and-10-second-ab-preview).
- **Volume and Opacity sliders.** Drag either slider for live visual feedback (waveform height updates immediately; video opacity updates live in the viewer). Releasing commits one undo step. Press **Escape** while dragging to cancel without changing the project or redo history. The **Minus / Equals** and **Left / Right bracket** shortcuts continue to adjust levels in 5% steps.

## Background music and speech ducking

Drop a background music file onto the timeline, select it, and press **K** (or click **Duck** in the inspector strip) to automatically lower the music whenever dialogue plays on other tracks:

- **Adaptive speech detection.** The editor analyzes active audio on other unmuted tracks inside the clip's range (plus ramp margins) using adaptive dBFS hysteresis, bridging brief consonant gaps and ignoring short clicks and quiet noise floors. When no other audio tracks overlap, caption cue intervals are used as fallback triggers. Video without an audio stream allows this fallback. An overlapping recording of silence still counts as audio.
- **Smooth gain envelope.** Speech regions generate a piecewise-linear envelope with `-10 dB` default reduction (`0.3162x`), a `180 ms` attack lead-in, `120 ms` hold, and `450 ms` recovery ramp. Phrases separated by short pauses merge automatically so music never pumps abruptly.
- **Visual feedback and manual tweaks.** Ducked clips attenuate their waveform bars directly and draw a gold envelope curve across the waveform trough. Press **Option+Minus** or **Option+Equals** to nudge the envelope at the playhead by 5%, press **Shift+K** to recompute after trimming dialogue, or press **K** again to clear ducking. Every change is one undo step.
- **Single envelope for preview and export.** Envelopes are stored as source-anchored keypoints in `.rvt` JSON (omitted when empty so older projects serialize identically). Real-time audio preview, `timeline wav`, and `timeline mp4` all evaluate the same sample-accurate envelope through `TimelineMix`. Splitting keeps the envelope on both pieces; joining requires matching envelopes.

## AI dialogue isolation and 10-second A/B preview

Select any clip with audio and press **V** (or click **Keep Voice** in the inspector strip) to separate spoken dialogue from music and background noise locally via Homebrew ONNX Runtime (`brew install onnxruntime`, or `RVE_ORT_DYLIB`). See [P8.2 measurements and primary sources](p82.md).

- **10-second live A/B audition.** The first press isolates a 10-second window around the playhead in a background `dialogue-worker` process group. When ready, the inspector button switches to **Apply Voice**, playback loops the 10-second window, and **A** toggles instantaneously between `A: Original` and `B: Dialogue`. Selecting a different clip clears the stale preview so **Keep Voice** always targets the active selection.
- **Full-clip commit without doubling.** Pressing **V** or clicking **Apply Voice** (or pressing **Shift+V** to skip the preview) isolates the entire clip, inserts the resulting 48 kHz stereo WAV onto an audio-only track marked `dialogue: true`, and drops the original video clip's gain to `0%` so audio never doubles. The commit counts as one undo step (**Command+Z** / **Command+Shift+Z**).
- **Models and cancellation.** Press **Option+V** to cycle between `Bandit v2` (default, 48 kHz, `CC-BY-SA-4.0`) and `UVR Voc-FT` (44.1→48 kHz, `MIT`, significantly faster on CPU). Weights download on demand into `~/Library/Caches/bee-editor/dialogue-models` (`RVE_DIALOGUE_MODEL_DIR`) with SHA-256 verification. Press **Escape** during inference to terminate the worker process group immediately. Reusable inference WAVs live in `~/Library/Caches/bee-editor/dialogue` (`RVE_DIALOGUE_CACHE_DIR`, 512 MiB LRU limit); saving or applying isolation materializes a durable `<project>-dialogue-<hash>.wav` sidecar beside the `.rvt` file by default so clearing or pruning the cache never breaks saved projects.
- **Optional CoreML EP.** CPU execution is the default. Set `RVE_DIALOGUE_EP=coreml` to opt into CoreML (see [P8.2](p82.md#apple-m4-pro-measurements) for measured memory and latency trade-offs).

## Autosave, crash recovery and missing media

- **Autosave and crash recovery.** While the editor has unsaved changes, it writes an atomic recovery sidecar at `<project>.rvt.autosave` about 1.5 seconds after the last edit. It writes pending edits immediately before starting an MP4 export and when prompted before closing. Saving (**S**), undoing back to the saved state, or confirming discard (pressing **Escape** or closing twice) removes the sidecar. Reopening after an unexpected exit automatically loads the recovered timeline as unsaved edits with the saved file preserved underneath, so **Command+Z** reverts directly to the saved version, **S** saves the recovered edits, or closing twice discards them. Run `timeline recover PROJECT.rvt` from the CLI to apply a matching autosave directly to the project file. CLI and agent edits that would replace a project stop if a recovery file is pending. Open and reconcile the recovery first. If the recovery belongs to another revision, preserve both files separately before editing.
- **Missing media and relinking.** If a referenced file is moved or missing when opening the editor, the project still opens with missing clips highlighted in crimson (`MISSING <filename>`). Playback skips missing clips and export is blocked until every clip is online. Drop a replacement file onto the window to relink it (matched by filename, or automatically when only one file is missing), restore the original file and refocus the window to reconnect automatically, or run `timeline relink PROJECT.rvt TARGET NEW_FILE` (`--all-missing` matches all offline clips). You can save a partial relink and repeat the command for the next missing file. Export stays blocked until all media is available. Non-ASCII and macOS NFD filenames remain intact in UTF-8 on disk and in `.rvt` files while folding cleanly to ASCII inside the timeline UI.

## Captions and SRT burn-in

Projects store optional UTF-8 caption cues (`[at, at + length)` half-open frame intervals) and a `hide_captions` flag in `.rvt` JSON. Projects without captions serialize identically to earlier versions.

- **Sidebar and in-place editing.** Press **C** or click the **CC** pill beside **Snap** to toggle the captions sidebar (it opens automatically when opening a project that already contains captions or dropping a `.srt` file). Click any cue card to seek to its start and edit the text in place with live video burn-in preview. Press **Enter** to apply, **Shift+Enter** for a new line, **Escape** to cancel, or **Command+V** to paste. macOS input methods (IME) are supported while editing, and clearing a cue's text removes it on commit.
- **Controls and markers.** Use **+ Add** to insert a cue at the playhead, **Burn: On / Off** (**B**) to toggle burned-in rendering, **Save SRT** to write a non-clobbering `<project>-captions.srt` file beside the project, **Cut** (`U`) on the active card to preview cutting the corresponding video and dialogue, and **Del** on the active card to remove text only. Use **Cut Silence** (`L`) and its **Pause: 0.5s** preset pill (`Option+L`) to detect and preview stripping silent pauses across dialogue/video tracks without letting background music mask dead air. Caption ranges appear as thin bars directly below the seek ruler (gold for the active cue, teal when burn-in is enabled, muted when hidden), and clip moves and trims snap magnetically to caption edges. See [P8.3 measurements and design notes](p83.md).
- **Live Cut Preview (`A` / `Enter` / `Esc`).** Previewing a caption cut or silence strip opens a live A/B comparison across the first cut seam: **`B: After Cut`** loops the spliced video and audio with an amber seam marker, while **`A: Original`** highlights removed ranges in coral on the timeline and marks the targeted cue card. Background music beds stay continuous, trim to the new synchronized duration, and automatically re-duck against the post-cut speech. Press **Enter**, **U**/**L**, or click **Apply** to commit as a single undoable step (**Command+Z** / **Command+Shift+Z**), or **Esc** / **Cancel** to dismiss without closing the window.
- **Automatic captions (`whisper.cpp`).** Click **Auto Captions** (or press **T**) in the captions sidebar to transcribe speech locally via `whisper-cli` (Metal on Apple Silicon, `brew install whisper-cpp`, or `RVE_WHISPER_BIN`). Use the **Lang** pill to cycle `Auto`, `VI`, and `EN`, and the model pill to cycle `Turbo` (default), `Small`, and `Base`. First use downloads the SHA-256-verified GGML model and Silero VAD weights into `~/Library/Caches/bee-editor/whisper` (override with `RVE_WHISPER_MODEL_DIR` or `RVE_WHISPER_MODEL`). Whole-project runs prefer isolated `dialogue: true` tracks and skip added `audio_only` music beds when audible dialogue is present (and include detached dialogue from the same source even if only one segment was detached). Progress updates live in the sidebar; click **Cancel** or press **Escape** to abort immediately. Completed captions commit as one undoable step. Starting a caption edit, changing the project or canceling before publication prevents an older result from replacing the edit. Per-slice results are cached up to 64 MiB inside `RVE_WHISPER_CACHE_DIR` (or the system temp directory under `rust-video-engine-whisper-cache`). Set `RVE_WHISPER_NO_GPU=1` to force CPU inference. See [P8.1 measurements and sources](p81.md).
- **Shared Unicode burn-in.** Live preview, ruler scrubbing, `timeline frame`, `timeline poster` and `timeline mp4` all render captions through the same CoreText + CoreGraphics + Metal overlay with automatic font fallback (including Vietnamese NFC/NFD diacritics, CJK and emoji), word/character wrapping, rounded translucent pills and outlined glyphs sized proportionally to the video canvas.
- **SRT import and export.** Importing `.srt` handles UTF-8 BOM, CRLF/LF line endings, comma or dot millisecond separators, optional trailing position tags, multi-line cues, exact rational frame conversion and deterministic overlap resolution (same-start cues merge; staggered overlaps hand off cleanly). Deleting caption text never alters video clips; cutting video remains a separate command.

## Agent patches and local MCP server

External scripts and local AI agents can inspect a project, preview proposed edits with thumbnails and listening WAV samples, and apply revision-checked batch edits without modifying the active `.rvt` file by default:

- **Deterministic revisions and IDs.** `timeline inspect PROJECT.rvt` outputs JSON containing a SHA-256 `revision` token (`rev_...`), canvas and rate metadata, assets (`a1`, `a2`, ...), tracks and clips (`c1`, `c2`, ...), caption cues (`cap1`, `cap2`, ...), and any missing media paths.
- **Transactional batch patches.** A JSON patch specifies `{ "baseRevision": "rev_...", "assets": { ... }, "operations": [ ... ] }` (up to 256 operations, 1 MiB limit). Supported operations include `split`, `join`, `trim`, `setClipRange`, `remove`, `rippleDelete`, `moveClip`, `rotate`, `setLevels`, `setMute`, `setRect`, `arrangeGrid`, `addClip`, `addMusic`, `replaceAudio`, `detachAudio`, `isolateDialogue`, `duckMusic`, `unduckMusic`, `setEnvelopePoint`, `addCaption`, `editCaption`, `retimeCaption`, `removeCaption`, `cutCaption`, `cutRanges`, `stripSilence`, `clearCaptions`, `importSrt`, `transcribeCaptions`, `setCaptionsVisible`, and `relinkMedia`. Custom IDs (`id`, `rightId`, `audioId`) allow later operations in the same batch to target newly created clips or cues. Stale `baseRevision` values or any invalid operation reject the whole batch cleanly.
- **Non-clobbering outputs.** `timeline patch PROJECT.rvt PATCH.json` writes a new `<stem>-edited.rvt` file by default (pass an unused output `.rvt` path or `--in-place` to overwrite atomically). Dropping a `.json` patch onto the editor window applies the entire multi-operation batch as a single undoable step (`Command+Z` reverts all operations at once).
- **Local MCP server over stdio.** Run `rust-video-engine mcp` (or `rust-video-engine timeline mcp`) to expose ten JSON-RPC 2.0 MCP tools over stdio (newline-delimited framing, with `Content-Length` compatibility): `inspect_project`, `read_transcript`, `transcribe_captions`, `isolate_dialogue`, `cut_segments`, `render_thumbnail`, `render_audio_sample`, `propose_edits`, `apply_edits`, and `export_mp4`. `export_mp4` automatically returns `"mode": "streamcopy"` when video pixels are unmodified and `"mode": "render"` when compositing is required. `cut_segments` defaults to dry-run analysis and supports optional `outputOriginalWavPath` / `outputPreviewWavPath` A/B seam samples plus revision- and autosave-checked commits. `isolate_dialogue` validates revisions, paths, and pending autosave files before running ONNX inference, supports optional `outputWavPath` / `inPlace` updates, and rolls back a newly published WAV if the project write fails. `transcribe_captions` defaults to read-only dry-run analysis and supports optional `outputSrtPath`, `outputProjectPath`, and revision-checked `inPlace` updates. `propose_edits` refuses to overwrite the active project file and can generate preview `.rvt`, `.png` thumbnail, and stereo 48 kHz `.wav` listening sample artifacts before approval.

### Agent output and conflict handling

- The 1 MiB patch limit applies to JSON files and to the inline patch object received by either MCP editing tool. Whitespace inside the object counts toward the limit.
- For `addMusic`, `fit` defaults to `trimToProject`. Use `source` without a length to keep the remaining source audio after the specified offset. This can extend the project. The importer counts decoded samples through the end of the file, rounds up to a whole video frame and rejects sources over the audio budget. Use `explicit` with `length` for an exact number of project frames.
- In-place saves by the editor, CLI and MCP recheck the saved revision while holding a directory lock. A conflicting writer must inspect the project again and prepare a new patch. External programs that ignore this lock can still change files.
- Proposals stage thumbnails and listening samples beside their destinations and publish the preview project last. A failed request cleans up its own new artifacts. You can retry with the same unused paths after correcting an invalid frame or sample range.

## Undo and redo

Click **Undo** or press **Command+Z**. Use **Redo** or **Command+Shift+Z** to reapply the change. The same shortcuts work with Control in place of Command. A dimmed button means there is no step available in that direction.

The editor remembers up to 100 changes in the current session. Each split, join, trim, deletion, clip move, level adjustment, mute toggle, grid arrangement or media drop counts as one step. Undo and redo pause playback and restore the selected track and playhead. Seeking and playback leave history alone. After undo, making a new change clears redo. Rejected edits and edits that leave the timeline unchanged preserve it.

**Save** keeps history available. Undoing back to the last saved version clears the unsaved indicator. To keep an earlier edit on disk, undo and save again. Closing the editor or opening another project clears history. The project file contains the saved edit only. Undo and redo leave source files and exported videos untouched.

## Export an MP4

Click **Export** or press **E**. Playback pauses and the status line shows progress. The editor uses the current timeline, including unsaved edits. Other edits are disabled during export. Escape or closing the window requests cancellation and keeps the project open. Cancellation can take a moment during audio preparation or file finalization.

For `cut.rvt`, the video appears beside the project as `cut-export.mp4`, then `cut-export-2.mp4` and so on. Press **S** separately to save the editable project. To choose an exact output path for a saved project, run the command below with an unused filename.

```sh
target/release/rust-video-engine timeline mp4 cut.rvt finished.mp4
```

The [exporter](../src/timeline/mp4.rs) uses original media, the canvas size and the project frame rate. Audio always follows the timeline mix, including clip gain, mute, isolated dialogue, ducking envelopes and silence. When the timeline has no active burned-in captions and exactly one untrimmed, unrotated (`turn == 0`), full-canvas, zero-start H.264 or HEVC `.mp4`/`.mov`/`.m4v` video clip covering the full project duration (for example, after isolating dialogue or replacing/ducking music), export automatically uses lossless video **streamcopy** (`-c:v copy`, adding `-tag:v hvc1` for HEVC and preserving container rotation metadata) and re-encodes only the mixed stereo 48 kHz AAC audio. Cuts, trims, user rotations, overlays, opacity changes, non-zero `start_time` sources or active burned-in captions automatically fall back to the full GPU compositor render path (H.264 video in limited-range BT.709 with stereo 48 kHz AAC). See [P8.4 benchmarks and details](p84.md).

Export needs the FFmpeg executable with VideoToolbox H.264 and AAC encoders. The app also checks the standard Homebrew binary directories. Allow space in the destination folder for the movie and a temporary stereo PCM16 WAV. The existing timeline audio memory and WAV limits apply. The exporter publishes a new file only after encoding succeeds.

## Build an edit from the command line

The example uses a video of at least 300 frames and makes a cut, appends another section, adds a translucent layer and exports the resulting frame and soundtrack.

```sh
engine=target/release/rust-video-engine
"$engine" timeline new cut.rvt input.mp4
"$engine" timeline trim cut.rvt 1 0 0 150
"$engine" timeline add cut.rvt input.mp4 1 end 200 100
"$engine" timeline add cut.rvt input.mp4 2 30 100 120
"$engine" timeline levels cut.rvt 2 30 0.5 0.2
"$engine" timeline levels cut.rvt 1 0 1 0.8
"$engine" timeline frame cut.rvt 60 frame.png
"$engine" timeline poster cut.rvt 60 editor.png
"$engine" timeline wav cut.rvt mix.wav
"$engine" timeline preview cut.rvt
```

Run `timeline COMMAND PROJECT.rvt` followed by the arguments below. Tracks start at 1. Frames start at 0 and durations count project frames, including audio-only ranges. New projects and exports require unused filenames. Each successful CLI edit replaces the project atomically.

| Command | Arguments | Meaning |
| --- | --- | --- |
| `new` | `VIDEO` | Use the source frame rate, size and entire first clip |
| `demo` | `VIDEO COUNT grid` or `VIDEO COUNT stack` | Create staggered 300-frame clips with equal gains |
| `inspect` | None | Print JSON snapshot with revision token, stable IDs and missing media |
| `propose` | `PATCH.json [PREVIEW.rvt]` | Validate a revision-checked batch patch without modifying the source project |
| `patch` | `PATCH.json [OUT.rvt or --in-place]` | Apply a revision-checked batch patch (writes a new `<stem>-edited.rvt` by default) |
| `mcp` | None | Run the local MCP JSON-RPC 2.0 server over stdio (no project argument) |
| `preview`, `show` | None | Open the editor or print the saved JSON |
| `add`, `audio` | `FILE TRACK AT SOURCE LENGTH` | Insert video with its sound or audio alone. Use `end` for AT to append to the chosen track |
| `split`, `join`, `mute`, `rotate`, `detach`, `remove` | `TRACK FRAME` | Select a clip by position and apply the edit |
| `isolate` | `[TRACK FRAME] [MODEL] [OUT.wav]` | Isolate dialogue onto an audio-only track (`dialogue: true`) and silence the source video clip (`bandit`, `vocals`, or custom `.onnx`) |
| `isolate-preview` | `TRACK FRAME OUT.wav [SECONDS] [MODEL]` | Export a preview isolated dialogue WAV (default `10` s) without modifying the project |
| `dialogue-models` | None | Print JSON status of `libonnxruntime.dylib`, model/cache dirs, licenses, and presets (no project argument) |
| `clear-dialogue-cache` | None | Remove cached isolated dialogue WAV files (no project argument) |
| `ripple-delete` | `TRACK FRAME` | Remove a clip and shift later clips on the same track by its duration |
| `move` | `TRACK FRAME DEST START` | Set the destination track and new start |
| `trim` | `TRACK FRAME SKIP LENGTH` | Drop SKIP frames at the beginning and keep LENGTH. The start advances by SKIP |
| `levels` | `TRACK FRAME OPACITY GAIN` | Set both values in the range 0–1 |
| `duck` | `TRACK FRAME [DB]` | Generate a speech-ducking gain envelope (default `10` dB, range `1–36`) |
| `unduck` | `TRACK FRAME` | Clear the gain envelope from the selected clip |
| `envelope` | `TRACK FRAME AT GAIN` | Insert or update a linear gain keypoint (`0–1`) at timeline frame `AT` |
| `srt-import` | `INPUT.srt` | Import UTF-8 SRT cues into the project and enable burn-in |
| `srt-export` | `OUTPUT.srt` | Write captions to a new UTF-8 SRT file |
| `transcribe` | `[LANG] [MODEL] [TRACK]` | Generate local `whisper.cpp` captions (`auto`, `turbo`/`small`/`base` or `.bin` path, optional 1-based track). A track filter preserves cues outside clips with detected speech. With no speech, the project is unchanged. Local model paths work offline without Silero. |
| `whisper-models` | None | Print JSON status of `whisper-cli`, model/cache dirs, and presets (no project argument) |
| `clear-whisper-cache` | None | Remove cached transcript JSON files (no project argument) |
| `caption-add` | `AT LENGTH TEXT` | Insert a caption cue spanning `[AT, AT + LENGTH)` frames |
| `caption-edit` | `FRAME TEXT` | Replace the text of the caption cue active at FRAME |
| `caption-retime` | `FRAME NEW_AT NEW_LENGTH` | Move or resize the caption cue active at FRAME |
| `caption-remove` | `FRAME` or `--all` | Remove the caption cue active at FRAME or clear all cues (text only) |
| `caption-cut` | `(FRAME \| --index N) [--dry-run]` | Synchronously ripple-cut video, dialogue, and captions for the selected cue while keeping background music continuous |
| `cut-range` | `START_FRAME END_FRAME [--dry-run]` | Synchronously ripple-cut half-open `[START_FRAME, END_FRAME)` across video, dialogue, and captions |
| `strip-silence` | `[MIN_SEC] [PAD_SEC] [DB\|auto] [--dry-run]` | Detect and ripple-cut silent pauses on dialogue/video tracks and automatically re-duck continuous music beds |
| `captions` | `on` or `off` | Show or hide burned-in captions in preview and export |
| `recover` | None | Apply a matching `.rvt.autosave` recovery file and save |
| `relink` | `TARGET NEW_FILE` | Relink matching clips (exact path, filename or `--all-missing`) |
| `proxy` | None | Build or verify cached half-size proxies for all video clips |
| `clear-proxies` | None | Remove cached automatic proxy files (no project argument) |
| `frame`, `poster` | `FRAME OUTPUT.png` | Export a full-canvas composite or a 1000 × 820 editor preview |
| `wav` | `OUTPUT.wav` | Export a stereo 48 kHz PCM16 mix |
| `sample-wav` | `START_FRAME END_FRAME OUTPUT.wav` | Export a short listening sample (`<= 60 s`) as stereo 48 kHz PCM16 WAV |
| `mp4` | `OUTPUT.mp4` | Export the full timeline with H.264 video and AAC audio |
| `scrub` | None | Measure preview requests, a rapid burst and exact release on a stacked demo |
| `bench`, `smoke` | None | Collect offscreen or silent window metrics on a [benchmark project](p5.md) |

## Current limits

- The [project model](../src/timeline/mod.rs) supports 1–16 tracks, with at least one clip overall. Clips on a given track cannot overlap. Gaps contribute black or silence. Higher track numbers draw last. Joining requires matching media, contiguous source and timeline ranges, equal levels, mute state and placement. Append different files as separate clips.
- Video clips may mix frame rates on one timeline (rational sample-and-hold mapping to the project rate) and may use container `DISPLAYMATRIX` orientation (`0°`, `90°`, `180°`, `270°`), 8-bit SDR H.264 or HEVC, full-range `yuvj420p`, BT.601/BT.709 color, VFR timestamps, non-zero `start_time`, or fragmented containers without `nb_frames`. 10-bit/HDR streams are rejected explicitly with a conversion message. Clip rectangles stretch to fit normalized canvas coordinates. The grid command uses the existing canvas. The demo creator adjusts the canvas width for rectangular grids. The [compositor](../src/timeline/video.rs) uses original media for settled frames. Repeated jumps can reuse packed YUV frames. The active decoder group splits a 32 MiB RAM budget and a 192 MiB temporary file budget across lanes. A frame larger than its lane allowance bypasses the cache. Continuous playback does not populate it.
- [Replay](../src/editor/replay.rs) can save one short sequence of rendered video after a costly seek on four or more eligible software-decoded tracks. The texture payload has its own 48 MiB limit. Starting again at the same position with the same project and viewport lets the active decoders catch up behind those pictures. The controls and audio remain live. When a sequence cannot fit, the editor keeps the earlier per-lane replay policy where available.
- The [timeline mixer](../src/audio/timeline.rs) prepares PCM before playback and rebuilds it on the next play after an edit. It packs the union of referenced sample ranges per file, omitting gaps, with a 256 MiB combined PCM limit. Decoding still traverses intervening samples. Short audio ends in silence. Summed samples clamp to the output range. Lower gains to avoid clipping. Preview requires a supported stereo float device unless you set `RVE_AUDIO=0`.
- Projects store paths relative to the project directory and can refer to files outside it. Keep private project files local. The timeline exports MP4, PNG and WAV.
