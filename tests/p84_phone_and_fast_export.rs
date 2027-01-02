//! Integration tests for P8.4: container display-matrix orientation, 8-bit SDR
//! HEVC, full-range/BT.601 color handling, 10-bit HDR rejection, VFR / non-zero
//! `start_time` / fragmented MP4, mixed-FPS timelines, and fast video streamcopy
//! export vs automatic GPU render fallback. All synthetic media lives inside
//! `tempfile::tempdir()` and is deleted automatically on drop.
use anyhow::{Context, Result, ensure};
use rust_video_engine::{
    audio::{EXPORT_RATE, timeline::TimelineMix},
    decode::{Backend, ColorMatrix, Decoder},
    gpu::{self, Gpu},
    proxy,
    surface::NativeRenderer,
    timeline::{
        Clip, Edit, Project,
        mp4::{ExportMode, export_mode, export_with_report},
        video::Compositor,
    },
};
use serde_json::{Value, json};
use std::{path::Path, process::Command, sync::atomic::AtomicBool};

mod support;
use support::{McpClient, write_sine_wav};

fn ffmpeg_ok(args: &[&str], out: &Path) -> Result<()> {
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .context("failed to run ffmpeg")?;
    ensure!(status.success(), "ffmpeg failed for {}", out.display());
    Ok(())
}

fn ffprobe_json(path: &Path) -> Result<Value> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=start_time,duration:stream=codec_name,codec_tag_string,width,height,pix_fmt,color_range,color_space,start_time,nb_frames:stream_side_data=rotation",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .context("failed to run ffprobe")?;
    ensure!(
        out.status.success(),
        "ffprobe failed for {}",
        path.display()
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn render_frame_rgba(
    path: &Path,
    backend: Backend,
    frame_idx: u32,
    turn: u32,
) -> Result<(Vec<u8>, [u32; 2])> {
    let mut dec = Decoder::open_with(path, backend)?;
    let info = dec.info();
    let gpu = Gpu::new(&gpu::instance(), info, None)?;
    let target = gpu.target(turn);
    let view = target.create_view(&Default::default());
    let frame = dec.read(frame_idx)?;
    gpu.upload.write(&frame);
    gpu.draw(&view, info.size(turn), turn, true)?;
    Ok((gpu.readback(&target)?, info.size(turn)))
}

fn render_native_rgba(path: &Path, frame_idx: u32, turn: u32) -> Result<(Vec<u8>, [u32; 2])> {
    let mut dec = Decoder::open_with(path, Backend::VideoToolbox)?;
    let info = dec.info();
    let gpu = Gpu::new(&gpu::instance(), info, None)?;
    let mut native = NativeRenderer::new(&gpu)?;
    let target = gpu.target(turn);
    let view = target.create_view(&Default::default());
    native.bind(dec.read_surface(frame_idx)?)?;
    native.draw(&view, info.size(turn), turn)?;
    Ok((gpu.readback(&target)?, info.size(turn)))
}

fn pixel_at(rgba: &[u8], [w, _h]: [u32; 2], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn max_abs_diff(a: &[u8], b: &[u8]) -> u8 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
fn p84_display_matrix_orientation_cpu_vt_native_and_proxy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("quad.mp4");
    let proxy_dir = dir.path().join("proxies");

    // 4-quadrant 320x180 limited-range BT.709 clip:
    // top-left=red, top-right=green, bottom-left=blue, bottom-right=yellow.
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=160x90:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "color=c=lime:s=160x90:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x90:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "color=c=yellow:s=160x90:r=30:d=1",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2[top];[2:v][3:v]hstack=inputs=2[bot];[top][bot]vstack=inputs=2,format=yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-c:v",
            "libx264",
            "-g",
            "15",
        ])
        .arg(&base)
        .status()?;
    ensure!(status.success(), "ffmpeg failed building quadrant fixture");

    // FFmpeg display_rotation is CCW: -90 => 90° CW (turn=1), 180 => turn=2, 90 => 270° CW (turn=3).
    let cases = [
        ("-90", 1u8, [180u32, 320]),
        ("180", 2u8, [320u32, 180]),
        ("90", 3u8, [180u32, 320]),
    ];

    for (angle, expected_turn, expected_size) in cases {
        let rot = dir.path().join(format!("rot_{angle}.mp4"));
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-display_rotation:v:0",
                angle,
                "-i",
            ])
            .arg(&base)
            .args(["-c", "copy"])
            .arg(&rot)
            .status()?;
        ensure!(status.success(), "ffmpeg failed tagging rotation {angle}");

        let info = Decoder::open_with(&rot, Backend::Software)?.info();
        assert_eq!(info.rotation, expected_turn, "angle={angle}");
        assert_eq!([info.width, info.height], expected_size, "angle={angle}");
        assert_eq!(info.coded_size(), [320, 180], "angle={angle}");

        let (sw, size) = render_frame_rgba(&rot, Backend::Software, 0, 0)?;
        let (vt, vt_size) = render_frame_rgba(&rot, Backend::VideoToolbox, 0, 0)?;
        let (nv, nv_size) = render_native_rgba(&rot, 0, 0)?;
        assert_eq!(size, expected_size);
        assert_eq!(vt_size, expected_size);
        assert_eq!(nv_size, expected_size);
        assert!(
            max_abs_diff(&sw, &vt) <= 2 && max_abs_diff(&sw, &nv) <= 2,
            "CPU/VT/Native mismatch for angle={angle}"
        );

        let check_quad = |px: [u8; 4], name: &str| {
            let [r, g, b, _] = px;
            match name {
                "red" => assert!(
                    r > 180 && g < 60 && b < 60,
                    "expected red, got {px:?} ({angle})"
                ),
                "green" => assert!(
                    g > 180 && r < 60 && b < 60,
                    "expected green, got {px:?} ({angle})"
                ),
                "blue" => assert!(
                    b > 180 && r < 60 && g < 60,
                    "expected blue, got {px:?} ({angle})"
                ),
                "yellow" => assert!(
                    r > 180 && g > 180 && b < 60,
                    "expected yellow, got {px:?} ({angle})"
                ),
                _ => unreachable!(),
            }
        };
        let [w, h] = size;
        // For -90° (90° CW): coded top-left (red) moves to top-right, bottom-left (blue) to top-left!
        match expected_turn {
            1 => {
                check_quad(pixel_at(&sw, size, w / 4, h / 4), "blue");
                check_quad(pixel_at(&sw, size, w * 3 / 4, h / 4), "red");
                check_quad(pixel_at(&sw, size, w / 4, h * 3 / 4), "yellow");
                check_quad(pixel_at(&sw, size, w * 3 / 4, h * 3 / 4), "green");
            }
            2 => {
                check_quad(pixel_at(&sw, size, w / 4, h / 4), "yellow");
                check_quad(pixel_at(&sw, size, w * 3 / 4, h / 4), "blue");
                check_quad(pixel_at(&sw, size, w / 4, h * 3 / 4), "green");
                check_quad(pixel_at(&sw, size, w * 3 / 4, h * 3 / 4), "red");
            }
            3 => {
                check_quad(pixel_at(&sw, size, w / 4, h / 4), "green");
                check_quad(pixel_at(&sw, size, w * 3 / 4, h / 4), "yellow");
                check_quad(pixel_at(&sw, size, w / 4, h * 3 / 4), "red");
                check_quad(pixel_at(&sw, size, w * 3 / 4, h * 3 / 4), "blue");
            }
            _ => unreachable!(),
        }

        // Verify user Edit::Rotate (R) composes cleanly on top of intrinsic rotation.
        let (rot_user, rot_user_size) = render_frame_rgba(&rot, Backend::Software, 0, 1)?;
        assert_eq!(rot_user_size, [expected_size[1], expected_size[0]]);
        if expected_turn == 1 {
            // 90° CW intrinsic + 90° CW user = 180° CW.
            let [rw, rh] = rot_user_size;
            check_quad(pixel_at(&rot_user, rot_user_size, rw / 4, rh / 4), "yellow");
            check_quad(
                pixel_at(&rot_user, rot_user_size, rw * 3 / 4, rh * 3 / 4),
                "red",
            );
        }

        // Verify auto-proxy generation does not double-rotate.
        let cancel = AtomicBool::new(false);
        let built = proxy::ensure_cached(&rot, info, &proxy_dir, &cancel)?
            .context("expected auto-proxy for rotated 320x180 clip")?;
        let p_info = Decoder::open_with(&built, Backend::Software)?.info();
        assert_eq!(p_info.rotation, 0, "proxy must be baked upright");
        assert_eq!(p_info.width * 2, expected_size[0]);
        assert_eq!(p_info.height * 2, expected_size[1]);
        let (p_rgba, p_size) = render_frame_rgba(&built, Backend::Software, 0, 0)?;
        let [pw, ph] = p_size;
        let orig_tl = pixel_at(&sw, size, w / 4, h / 4);
        let prox_tl = pixel_at(&p_rgba, p_size, pw / 4, ph / 4);
        for c in 0..3 {
            assert!(
                orig_tl[c].abs_diff(prox_tl[c]) < 35,
                "proxy top-left color diverged (possible double rotation): orig={orig_tl:?} proxy={prox_tl:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn p84_hevc_sdr_full_range_bt601_and_hdr10_rejection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let hevc_hvc1 = dir.path().join("sdr_hvc1.mp4");
    let full_bt601 = dir.path().join("full_bt601.mp4");
    let hdr10 = dir.path().join("hdr10.mp4");

    ffmpeg_ok(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=1",
            "-c:v",
            "hevc_videotoolbox",
            "-tag:v",
            "hvc1",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ],
        &hevc_hvc1,
    )?;
    let (sw, size) = render_frame_rgba(&hevc_hvc1, Backend::Software, 10, 0)?;
    let (vt, vt_size) = render_frame_rgba(&hevc_hvc1, Backend::VideoToolbox, 10, 0)?;
    let (nv, nv_size) = render_native_rgba(&hevc_hvc1, 10, 0)?;
    assert_eq!(size, [320, 180]);
    assert_eq!(vt_size, size);
    assert_eq!(nv_size, size);
    assert!(max_abs_diff(&sw, &vt) <= 3 && max_abs_diff(&sw, &nv) <= 3);

    // Full-range yuvj420p BT.601 black/white test frame.
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x180:r=30:d=0.5",
            "-f",
            "lavfi",
            "-i",
            "color=c=white:s=160x180:r=30:d=0.5",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2,format=yuvj420p",
            "-colorspace",
            "bt470bg",
            "-color_range",
            "pc",
            "-c:v",
            "libx264",
            "-g",
            "15",
        ])
        .arg(&full_bt601)
        .status()?;
    ensure!(
        status.success(),
        "ffmpeg failed creating full-range BT.601 fixture"
    );
    let info601 = Decoder::open_with(&full_bt601, Backend::Software)?.info();
    assert!(info601.full_range);
    assert_eq!(info601.matrix, ColorMatrix::Bt601);
    let (bw_sw, bw_size) = render_frame_rgba(&full_bt601, Backend::Software, 0, 0)?;
    let black = pixel_at(&bw_sw, bw_size, 40, 90);
    let white = pixel_at(&bw_sw, bw_size, 240, 90);
    assert!(
        black[0] <= 5 && black[1] <= 5 && black[2] <= 5,
        "black crushed/lifted: {black:?}"
    );
    assert!(
        white[0] >= 250 && white[1] >= 250 && white[2] >= 250,
        "white clipped/dim: {white:?}"
    );

    // 10-bit HEVC HDR must fail with an actionable SDR message.
    ffmpeg_ok(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x120:r=30:d=0.5",
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "smpte2084",
            "-colorspace",
            "bt2020nc",
            "-tag:v",
            "hvc1",
        ],
        &hdr10,
    )?;
    let err = Decoder::open(&hdr10)
        .err()
        .context("expected HDR10 rejection")?
        .to_string();
    assert!(
        err.contains("10-bit or HDR video is not supported yet"),
        "unexpected HDR10 error: {err}"
    );
    Ok(())
}

#[test]
fn p84_vfr_offset_audio_sync_fragmented_mp4_and_mixed_fps_timeline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vfr_src = dir.path().join("vfr_offset.mp4");
    let frag_mp4 = dir.path().join("frag.mp4");
    let c30 = dir.path().join("c30.mp4");
    let c60 = dir.path().join("c60.mp4");
    let c24 = dir.path().join("c24.mp4");
    let proxy_dir = dir.path().join("proxies");

    // VFR stream with dropped frames and 1.25 s non-zero start_time + immediate tone audio.
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=48000:d=2",
            "-vf",
            "select=not(between(n\\,5\\,8))*not(between(n\\,25\\,29))",
            "-fps_mode",
            "vfr",
            "-output_ts_offset",
            "1.25",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-g",
            "15",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ])
        .arg(&vfr_src)
        .status()?;
    ensure!(
        status.success(),
        "ffmpeg failed creating VFR offset fixture"
    );

    let mut vfr_dec = Decoder::open_with(&vfr_src, Backend::Software)?;
    let vfr_info = vfr_dec.info();
    assert!(
        vfr_info.frames >= 55 && vfr_info.frames <= 65,
        "frames={}",
        vfr_info.frames
    );
    let mut seq = Vec::new();
    for idx in [0, 5, 10, 26, 40, vfr_info.frames - 1] {
        seq.push((idx, vfr_dec.read(idx)?.pts));
    }
    // Seek backward and verify exact repeatable timestamps.
    for (idx, expected_pts) in seq.into_iter().rev() {
        assert_eq!(
            vfr_dec.read(idx)?.pts,
            expected_pts,
            "VFR seek mismatch at {idx}"
        );
    }

    // Audio must be aligned to video start_time (audible right away, not delayed by 1.25 s silence).
    let vfr_proj = Project::from_video(&vfr_src)?;
    let mix = TimelineMix::open(&vfr_proj, EXPORT_RATE)?;
    let mut pcm = [0.0f32; 4096];
    mix.render(0, &mut pcm);
    let peak = pcm.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    assert!(
        peak > 0.05,
        "expected audio aligned to video start_time, got peak={peak}"
    );

    // Auto-proxy must succeed for VFR + non-zero start_time clip.
    let cancel = AtomicBool::new(false);
    let built_proxy = proxy::ensure_cached(&vfr_src, vfr_info, &proxy_dir, &cancel)?
        .context("expected VFR auto-proxy")?;
    let p_info = Decoder::open(&built_proxy)?.info();
    assert_eq!(p_info.frames, vfr_info.frames);

    // Fragmented MP4 (missing nb_frames).
    ffmpeg_ok(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-movflags",
            "+frag_keyframe+empty_moov",
        ],
        &frag_mp4,
    )?;
    let mut frag_dec = Decoder::open(&frag_mp4)?;
    assert_eq!(frag_dec.info().frames, 30);
    assert!(frag_dec.read(29)?.pts > frag_dec.read(0)?.pts);

    // Mixed-FPS timeline: 30 fps project combining 30 fps, 60 fps, and 24 fps clips (1 s each).
    for (out, fps) in [(&c30, "30"), (&c60, "60"), (&c24, "24")] {
        ffmpeg_ok(
            &[
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=s=320x180:r={fps}:d=1"),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-color_range",
                "tv",
                "-g",
                "15",
            ],
            out,
        )?;
    }
    let mut mixed = Project::from_video(&c30)?;
    mixed.add(
        0,
        Clip {
            path: c60.canonicalize()?,
            at: 30,
            source: 0,
            length: 30,
            gain: 1.0,
            muted: false,
            opacity: 1.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: false,
            dialogue: false,
            envelope: Vec::new(),
        },
    )?;
    mixed.add(
        0,
        Clip {
            path: c24.canonicalize()?,
            at: 60,
            source: 0,
            length: 30,
            gain: 1.0,
            muted: false,
            opacity: 1.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: false,
            dialogue: false,
            envelope: Vec::new(),
        },
    )?;
    mixed.check_media()?;

    let gpu = Gpu::new(&gpu::instance(), mixed.info(), None)?;
    let target = gpu.target_size(mixed.size);
    let view = target.create_view(&Default::default());
    let mut comp = Compositor::new(gpu);
    for frame in [0, 29, 30, 45, 59, 60, 61, 89] {
        assert_eq!(comp.prepare(&mixed, frame)?, 1);
        comp.draw(&view, mixed.size, true)?;
    }

    let mixed_out = dir.path().join("mixed_export.mp4");
    let report = export_with_report(&mixed, &mixed_out, |_| Ok(()))?;
    assert_eq!(report.mode, ExportMode::Render);
    assert_eq!(report.frames, 90);
    assert_eq!(Decoder::open(&mixed_out)?.info().frames, 90);
    Ok(())
}

#[test]
fn p84_fast_streamcopy_export_vs_render_fallback_and_mcp() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let h264_base = dir.path().join("h264_base.mp4");
    let h264_rot = dir.path().join("h264_rot.mp4");
    let hevc_hev1 = dir.path().join("hevc_hev1.mp4");
    let bgm_wav = dir.path().join("bgm.wav");
    let rot_rvt = dir.path().join("rot.rvt");
    let hevc_rvt = dir.path().join("hevc.rvt");

    write_sine_wav(&bgm_wav, 2, 220.0, 0.25)?;
    ffmpeg_ok(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=48000:d=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-g",
            "15",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ],
        &h264_base,
    )?;
    ffmpeg_ok(
        &[
            "-display_rotation:v:0",
            "-90",
            "-i",
            h264_base.to_str().unwrap(),
            "-c",
            "copy",
        ],
        &h264_rot,
    )?;
    // Encode HEVC with default hev1 tag so we verify streamcopy re-tags to hvc1.
    ffmpeg_ok(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=2",
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
        ],
        &hevc_hev1,
    )?;

    // 1. Portrait -90° H.264 + ducked music bed -> fast streamcopy preserving rotation.
    let mut rot_proj = Project::from_video(&h264_rot)?;
    rot_proj.add(
        1,
        Clip {
            path: bgm_wav.canonicalize()?,
            at: 0,
            source: 0,
            length: 60,
            gain: 0.3,
            muted: false,
            opacity: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: true,
            dialogue: false,
            envelope: Vec::new(),
        },
    )?;
    rot_proj.duck_clip(1, 0, 10.0)?;
    assert_eq!(export_mode(&rot_proj), ExportMode::StreamCopy);
    rot_proj.save(&rot_rvt, false)?;

    // Hidden caption must still allow streamcopy.
    let mut hidden_cap = rot_proj.clone();
    hidden_cap.add_caption(5, 20, "Draft note")?;
    assert_eq!(export_mode(&hidden_cap), ExportMode::Render);
    hidden_cap.hide_captions = true;
    assert_eq!(export_mode(&hidden_cap), ExportMode::StreamCopy);

    // Trim, user rotation, and opacity change must fall back to Render.
    let mut trimmed = rot_proj.clone();
    trimmed.edit(
        0,
        0,
        Edit::Trim {
            skip: 0,
            length: 45,
        },
    )?;
    assert_eq!(export_mode(&trimmed), ExportMode::Render);

    let mut rotated = rot_proj.clone();
    rotated.edit(0, 0, Edit::Rotate)?;
    assert_eq!(export_mode(&rotated), ExportMode::Render);

    let mut faded = rot_proj.clone();
    faded.tracks[0][0].opacity = 0.8;
    assert_eq!(export_mode(&faded), ExportMode::Render);

    // 2. HEVC hev1 + audio bed -> streamcopy with hvc1 tag.
    let mut hevc_proj = Project::from_video(&hevc_hev1)?;
    hevc_proj.add(
        1,
        Clip {
            path: bgm_wav.canonicalize()?,
            at: 0,
            source: 0,
            length: 60,
            gain: 0.8,
            muted: false,
            opacity: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: true,
            dialogue: false,
            envelope: Vec::new(),
        },
    )?;
    assert_eq!(export_mode(&hevc_proj), ExportMode::StreamCopy);
    hevc_proj.save(&hevc_rvt, false)?;

    // 3. Verify MCP export_mp4 reports mode="streamcopy" and mode="render" cleanly.
    let mut mcp = McpClient::spawn_with_env(&[])?;
    let rot_out = dir.path().join("rot_copy.mp4");
    let res = mcp.tool(
        "export_mp4",
        json!({ "projectPath": rot_rvt, "outputPath": rot_out }),
    )?;
    assert!(res.get("isError").is_none(), "{res}");
    assert_eq!(res["structuredContent"]["mode"], "streamcopy");
    let out_info = Decoder::open(&rot_out)?.info();
    assert_eq!(out_info.rotation, 1);
    assert_eq!([out_info.width, out_info.height], [180, 320]);
    assert_eq!(out_info.frames, 60);

    let hevc_out = dir.path().join("hevc_copy.mp4");
    let res_hevc = mcp.tool(
        "export_mp4",
        json!({ "projectPath": hevc_rvt, "outputPath": hevc_out }),
    )?;
    assert!(res_hevc.get("isError").is_none(), "{res_hevc}");
    assert_eq!(res_hevc["structuredContent"]["mode"], "streamcopy");
    let probe = ffprobe_json(&hevc_out)?;
    assert_eq!(probe["streams"][0]["codec_name"], "hevc");
    assert_eq!(probe["streams"][0]["codec_tag_string"], "hvc1");

    let cap_rvt = dir.path().join("cap.rvt");
    hidden_cap.hide_captions = false;
    hidden_cap.save(&cap_rvt, false)?;
    let cap_out = dir.path().join("cap_render.mp4");
    let res_cap = mcp.tool(
        "export_mp4",
        json!({ "projectPath": cap_rvt, "outputPath": cap_out }),
    )?;
    assert!(res_cap.get("isError").is_none(), "{res_cap}");
    assert_eq!(res_cap["structuredContent"]["mode"], "render");

    mcp.shutdown()?;
    Ok(())
}
