//! Optional sibling proxies for zero-based CFR sources. Playback and final
//! positioning always use the original decoder.
use crate::decode::{Backend, Decoder, Info};
use anyhow::{Result, ensure};
use std::path::{Path, PathBuf};

fn compatible(source: Info, proxy: Info) -> bool {
    source.frames == proxy.frames
        && source.rate == proxy.rate
        && proxy.width < source.width
        && proxy.height < source.height
        && (source.width as i64 * proxy.height as i64 - source.height as i64 * proxy.width as i64)
            .abs()
            <= 2 * i64::from(source.width.max(source.height))
}

/// Probe the sidecar without trusting its filename or loading it into the GPU.
pub fn probe(path: &Path, source: Info) -> Result<Option<(PathBuf, Info)>> {
    let mut name = path.as_os_str().to_owned();
    name.push(".proxy.mp4");
    let proxy = PathBuf::from(name);
    if !proxy.is_file() {
        return Ok(None);
    }
    ensure!(
        proxy.metadata()?.modified()? >= path.metadata()?.modified()?,
        "stale proxy"
    );
    let mut decoder = Decoder::open_with(&proxy, Backend::Software)?;
    let info = decoder.info();
    ensure!(
        compatible(source, info),
        "proxy dimensions, frame count or rate mismatch"
    );
    decoder.read(0)?;
    Ok(Some((proxy, info)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_sidecar() {
        let original = Info {
            width: 1080,
            height: 1920,
            frames: 3305,
            rate: [30, 1],
        };
        let proxy = Info {
            width: 540,
            height: 960,
            ..original
        };
        assert!(compatible(original, proxy));
        for bad in [
            Info {
                frames: 3304,
                ..proxy
            },
            Info {
                rate: [24, 1],
                ..proxy
            },
            Info {
                height: 500,
                ..proxy
            },
            original,
        ] {
            assert!(!compatible(original, bad));
        }
    }
}
