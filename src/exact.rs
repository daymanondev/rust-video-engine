//! Optional lossless edit media. The original stays authoritative for export.
//! Only use locally prepared sidecars from a trusted directory. The checksums
//! detect stale or damaged files, they do not authenticate an untrusted manifest.
use crate::decode::{Backend, Decoder, Frame};
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

fn directory(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".rve");
    name.into()
}

fn digest(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut sha = Sha256::new();
    let mut block = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut block)?;
        if n == 0 {
            break;
        }
        sha.update(&block[..n]);
    }
    Ok(format!("{:x}", sha.finalize()))
}

fn equal(a: &Frame<'_>, b: &Frame<'_>) -> bool {
    a.planes.iter().zip(&b.planes).all(|(x, y)| {
        x.width == y.width
            && x.height == y.height
            && x.bytes
                .chunks(x.stride as usize)
                .zip(y.bytes.chunks(y.stride as usize))
                .all(|(a, b)| a[..x.width as usize] == b[..y.width as usize])
    })
}

fn validate(source: &Path, copy: &Path) -> Result<u32> {
    let mut a = Decoder::open_with(source, Backend::Software)?;
    let mut b = Decoder::open_with(copy, Backend::Software)?;
    let info = a.info();
    ensure!(
        info.size(0) == b.info().size(0)
            && info.rate == b.info().rate
            && info.frames == b.info().frames,
        "Edit media geometry or timing mismatch"
    );
    // Decoder::read checks presentation timestamps against the same CFR
    // frame index in each stream's own time base.
    for i in 0..info.frames {
        ensure!(
            equal(&a.read(i)?, &b.read(i)?),
            "Lossless check failed at frame {i}"
        );
    }
    Ok(info.frames)
}

pub fn prepare(path: &Path) -> Result<()> {
    encode(path, "1")
}

pub fn prepare_compact(path: &Path) -> Result<()> {
    encode(path, "8")
}

fn encode(path: &Path, gop: &str) -> Result<()> {
    let dir = directory(path);
    ensure!(!dir.try_exists()?, "Edit directory already exists");
    let info = Decoder::open_with(path, Backend::Software)?.info();
    ensure!(
        info.rotation == 0 && !info.full_range && info.matrix == crate::decode::ColorMatrix::Bt709,
        "Lossless edit sidecars require unrotated limited-range BT.709 input"
    );
    let tmp = dir.with_extension(format!("rve-{}.tmp", std::process::id()));
    fs::create_dir(&tmp)?;
    let result = (|| {
        let copy = tmp.join("edit.mp4");
        let original = digest(path)?;
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-n", "-i"])
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-qp",
                "0",
                "-g",
                gop,
                "-bf",
                "0",
                "-fps_mode",
                "passthrough",
                "-colorspace",
                "bt709",
                "-color_range",
                "tv",
            ])
            .arg(&copy)
            .status()?;
        ensure!(status.success(), "Lossless encode failed");
        let frames = validate(path, &copy)?;
        ensure!(
            digest(path)? == original,
            "Source changed during preparation"
        );
        fs::write(
            tmp.join("manifest"),
            format!("v1 {original} {}", digest(&copy)?),
        )?;
        let bytes = copy.metadata()?.len();
        fs::rename(&tmp, &dir)?;
        println!("Verified {frames} frames, all visible YUV bytes matched, edit_bytes={bytes}");
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(tmp);
    }
    result
}

fn verified(path: &Path, dir: &Path) -> Result<Decoder> {
    let copy = dir.join("edit.mp4");
    let manifest = fs::read_to_string(dir.join("manifest"))?;
    ensure!(
        manifest == format!("v1 {} {}", digest(path)?, digest(&copy)?),
        "Stale or damaged edit media"
    );
    Decoder::open_with(&copy, Backend::Software)
}

/// Only the interactive software path can use a prepared copy.
pub fn open(path: &Path) -> Result<Decoder> {
    Ok(open_source(path)?.0)
}

/// The second value indicates that the optional lossless sidecar is in use.
pub fn open_source(path: &Path) -> Result<(Decoder, bool)> {
    let dir = directory(path);
    if Backend::from_env()? == Backend::Software && dir.is_dir() {
        match verified(path, &dir) {
            Ok(dec) => {
                eprintln!("Verified lossless edit media");
                return Ok((dec, true));
            }
            Err(e) => eprintln!("Using original after edit media check failed: {e}"),
        }
    }
    Ok((Decoder::open_interactive(path)?, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mismatched_manifest_is_rejected() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("rve-test-{}", std::process::id()));
        fs::create_dir(&tmp)?;
        fs::write(tmp.join("edit.mp4"), b"damaged")?;
        fs::write(tmp.join("manifest"), b"v1 invalid")?;
        let err = verified(&tmp.join("edit.mp4"), &tmp).err().unwrap();
        fs::remove_dir_all(tmp)?;
        assert!(err.to_string().contains("Stale"));
        Ok(())
    }
}
