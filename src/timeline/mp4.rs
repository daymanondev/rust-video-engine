//! Render the project at its exact frame rate, independently of the preview clock.
use super::{Project, video::Compositor};
use crate::{
    audio::{EXPORT_RATE, timeline::TimelineMix},
    gpu,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

fn encoder() -> Command {
    // Finder launches apps without the Homebrew directories on PATH.
    let mut command = Command::new("ffmpeg");
    if let Some(path) = std::env::var_os("PATH") {
        let mut paths = std::env::split_paths(&path).collect::<Vec<_>>();
        paths.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
        if let Ok(search) = std::env::join_paths(paths) {
            command.env("PATH", search);
        }
    }
    command
}

/// Export the current edit, including unsaved changes. Report completed frame
/// counts to the caller. Returning an error cancels before publication.
pub fn export(
    project: &Project,
    path: &Path,
    mut progress: impl FnMut(u32) -> Result<()>,
) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4")),
        "Expected a .mp4 output"
    );
    ensure!(!path.try_exists()?, "Output already exists");
    let info = project.info();
    ensure!(info.frames > 0, "Empty timeline");
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temp = tempfile::tempdir_in(parent)?;
    let scratch = temp.path().canonicalize()?;
    let audio = scratch.join("mix.wav");
    let errors = scratch.join("encoder.log");
    let movie = tempfile::NamedTempFile::new_in(&scratch)?;
    progress(0)?;
    TimelineMix::open(project, EXPORT_RATE)?.export(&audio)?;
    progress(0)?;
    let gpu = gpu::Gpu::new(&gpu::instance(), info, None)?;
    let target = gpu.target_size(project.size);
    let view = target.create_view(&Default::default());
    let mut renderer = Compositor::new(gpu);
    let mut child = encoder()
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-y",
            "-f",
            "rawvideo",
            "-pixel_format",
            "rgba",
            "-video_size",
            &format!("{}x{}", info.width, info.height),
            "-framerate",
            &format!("{}/{}", info.rate[0], info.rate[1]),
            "-i",
            "pipe:0",
            "-i",
        ])
        .arg(&audio)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-vf",
            "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-c:v",
            "h264_videotoolbox",
            "-q:v",
            "65",
            "-bf",
            "0",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ])
        .arg(movie.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(File::create(&errors)?)
        .spawn()
        .context("Cannot start FFmpeg. Install ffmpeg with VideoToolbox support")?;

    // Always close the pipe and reap the encoder, including on cancellation.
    let render = (|| -> Result<()> {
        let mut input = child.stdin.take().context("Missing encoder input")?;
        for frame in 0..info.frames {
            renderer.prepare(project, frame)?;
            renderer.draw(&view, project.size, false)?;
            input.write_all(&renderer.gpu.readback(&target)?)?;
            progress(frame + 1)?;
        }
        Ok(())
    })();
    if render.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    if !status.success() {
        let mut message = String::new();
        File::open(errors)?
            .take(2048)
            .read_to_string(&mut message)?;
        if !message.trim().is_empty() {
            bail!("FFmpeg failed: {}", message.trim());
        }
        render?;
        bail!("FFmpeg exited with {status}");
    }
    render?;
    progress(info.frames)?;
    movie
        .persist_noclobber(path)
        .context("Cannot save MP4 to a new file")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode::Decoder, timeline::Edit};

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 90 frames, Metal and FFmpeg"]
    fn mp4_cut_round_trip_and_cancel() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").context("Set VIDEO_SAMPLE")?;
        let mut project = Project::demo(Path::new(&source), 1, 90, false)?;
        project.edit(0, 15, Edit::Split)?;
        let second = &mut project.tracks[0][1];
        second.source = 75;
        second.length = 15;
        second.muted = true;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Test cut.mp4");
        let cancel = export(&project, &path, |n| {
            ensure!(n < 2, "Canceled by test");
            Ok(())
        });
        assert_eq!(cancel.unwrap_err().to_string(), "Canceled by test");
        assert_eq!(dir.path().read_dir()?.count(), 0);

        export(&project, &path, |_| Ok(()))?;
        assert!(export(&project, &path, |_| Ok(())).is_err());
        let mut output = Decoder::open(&path)?;
        let mut original = Decoder::open(Path::new(&source))?;
        assert_eq!(output.info(), project.info());
        for (index, reference) in [(0, 0), (14, 14), (15, 75), (29, 89)] {
            let frame = output.read(index)?;
            let expected = original.read(reference)?;
            // H.264 is lossy. Compare visible luma without the plane padding.
            let a = &frame.planes[0];
            let b = &expected.planes[0];
            let mut error = 0u64;
            for y in 0..a.height {
                for x in 0..a.width {
                    let first = a.bytes[(y * a.stride + x) as usize];
                    let second = b.bytes[(y * b.stride + x) as usize];
                    error += u64::from(first.abs_diff(second));
                }
            }
            assert!(error < 8 * u64::from(a.width * a.height), "Frame {index}");
        }
        let decoded = Project::from_video(&path)?;
        let mix = TimelineMix::open(&decoded, EXPORT_RATE)?;
        let mut block = [0.; 1024];
        mix.render(mix.frames * 3 / 4, &mut block);
        assert!(block.iter().all(|v| v.abs() < 0.001));
        Ok(())
    }
}
