//! SRT subtitle parsing, formatting, and rational frame/timestamp conversion.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{io::Write, path::Path};

pub const MAX_CAPTION_BYTES: usize = 2048;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Caption {
    pub at: u32,
    pub length: u32,
    pub text: String,
}

impl Caption {
    pub fn end(&self) -> u32 {
        self.at.saturating_add(self.length)
    }

    pub fn contains(&self, frame: u32) -> bool {
        self.at <= frame && frame < self.end()
    }
}

/// Normalize CRLF/CR to LF, tabs to spaces, trim trailing spaces per line,
/// and strip leading/trailing blank lines and outer whitespace.
pub fn normalize_text(raw: &str) -> String {
    let lf = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<String> = lf
        .split('\n')
        .map(|line| line.replace('\t', " ").trim_end().to_owned())
        .collect();
    let first = lines.iter().position(|l| !l.trim().is_empty());
    let last = lines.iter().rposition(|l| !l.trim().is_empty());
    match (first, last) {
        (Some(a), Some(b)) => {
            let mut out = lines[a..=b].join("\n");
            let trimmed_start = out.trim_start_matches(' ');
            if trimmed_start.len() != out.len() {
                out = trimmed_start.to_owned();
            }
            out
        }
        _ => String::new(),
    }
}

pub(crate) fn validate_text(text: &str) -> Result<()> {
    ensure!(!text.trim().is_empty(), "Caption text cannot be empty");
    ensure!(
        text.len() <= MAX_CAPTION_BYTES,
        "Caption text exceeds {MAX_CAPTION_BYTES} bytes"
    );
    ensure!(
        !text.chars().any(|ch| ch.is_control() && ch != '\n'),
        "Caption text contains unsupported control characters"
    );
    Ok(())
}

/// Convert a frame index to the nearest millisecond using rational `rate = [num, den]`.
pub fn frame_to_ms(frame: u32, rate: [i32; 2]) -> u64 {
    let num = u128::from(rate[0].max(1) as u64);
    let den = u128::from(rate[1].max(1) as u64);
    ((u128::from(frame) * 1000 * den + num / 2) / num) as u64
}

/// Convert milliseconds to the nearest frame index using rational `rate = [num, den]`.
pub fn ms_to_frame(ms: u64, rate: [i32; 2]) -> u32 {
    let num = u128::from(rate[0].max(1) as u64);
    let den = u128::from(rate[1].max(1) as u64);
    let scale = 1000 * den;
    let frame = (u128::from(ms) * num + scale / 2) / scale;
    u32::try_from(frame).unwrap_or(u32::MAX)
}

/// Format milliseconds as `HH:MM:SS,mmm`.
pub fn format_timestamp(ms: u64) -> String {
    let millis = ms % 1000;
    let total_sec = ms / 1000;
    let secs = total_sec % 60;
    let total_min = total_sec / 60;
    let mins = total_min % 60;
    let hours = total_min / 60;
    format!("{hours:02}:{mins:02}:{secs:02},{millis:03}")
}

/// Parse an SRT/VTT timestamp (`HH:MM:SS,mmm` or `HH:MM:SS.mmm`).
pub fn parse_timestamp(s: &str) -> Result<u64> {
    let s = s.trim();
    let (hms, ms_str) = s
        .split_once(',')
        .or_else(|| s.split_once('.'))
        .with_context(|| format!("Invalid SRT timestamp: {s}"))?;
    ensure!(
        ms_str.len() == 3 && ms_str.bytes().all(|b| b.is_ascii_digit()),
        "Invalid milliseconds in SRT timestamp: {s}"
    );
    let mut parts = hms.split(':');
    let (Some(h_str), Some(m_str), Some(sec_str), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("Invalid SRT timestamp: {s}");
    };
    ensure!(
        (1..=3).contains(&h_str.len())
            && h_str.bytes().all(|b| b.is_ascii_digit())
            && m_str.len() == 2
            && m_str.bytes().all(|b| b.is_ascii_digit())
            && sec_str.len() == 2
            && sec_str.bytes().all(|b| b.is_ascii_digit()),
        "Invalid SRT timestamp: {s}"
    );
    let hours: u64 = h_str.parse()?;
    let mins: u64 = m_str.parse()?;
    let secs: u64 = sec_str.parse()?;
    let millis: u64 = ms_str.parse()?;
    ensure!(
        mins < 60 && secs < 60 && millis < 1000,
        "SRT timestamp out of range: {s}"
    );
    Ok(((hours * 60 + mins) * 60 + secs) * 1000 + millis)
}

/// Parse UTF-8 SRT text into sorted, non-overlapping frame-based `Caption` cues.
pub fn parse_srt(input: &str, rate: [i32; 2]) -> Result<Vec<Caption>> {
    ensure!(
        rate[0] > 0 && rate[1] > 0,
        "Invalid frame rate for SRT conversion"
    );
    let stripped = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues: Vec<Caption> = Vec::new();
    let mut block: Vec<&str> = Vec::new();

    let mut flush = |lines: &mut Vec<&str>| -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let timing_idx = if lines[0].contains("-->") {
            0
        } else {
            let index_line = lines[0].trim();
            ensure!(
                !index_line.is_empty() && index_line.bytes().all(|b| b.is_ascii_digit()),
                "Invalid SRT cue index: {index_line}"
            );
            ensure!(lines.len() >= 2, "Missing SRT timing line after cue index");
            1
        };
        let timing = lines[timing_idx];
        let (start_raw, end_rest) = timing
            .split_once("-->")
            .with_context(|| format!("Invalid SRT timing line: {timing}"))?;
        let end_raw = end_rest
            .split_whitespace()
            .next()
            .with_context(|| format!("Missing SRT end timestamp: {timing}"))?;
        let start_ms = parse_timestamp(start_raw)?;
        let end_ms = parse_timestamp(end_raw)?;
        ensure!(end_ms > start_ms, "SRT cue end must follow start: {timing}");
        let raw_text = lines[timing_idx + 1..].join("\n");
        let text = normalize_text(&raw_text);
        lines.clear();
        if text.is_empty() {
            return Ok(());
        }
        validate_text(&text)?;
        let at = ms_to_frame(start_ms, rate);
        let end = ms_to_frame(end_ms, rate).max(at.saturating_add(1));
        let length = end
            .checked_sub(at)
            .filter(|&l| l > 0)
            .context("SRT cue duration overflow")?;
        cues.push(Caption { at, length, text });
        Ok(())
    };

    for line in normalized.split('\n') {
        if line.trim().is_empty() {
            flush(&mut block)?;
        } else {
            block.push(line);
        }
    }
    flush(&mut block)?;
    resolve_overlaps(cues)
}

/// Deterministically sort cues by start frame, merge same-start cues in order,
/// and trim staggered overlaps so consecutive cues hand off cleanly.
pub fn resolve_overlaps(mut cues: Vec<Caption>) -> Result<Vec<Caption>> {
    // Stable sort by start frame so simultaneous cues keep their original order.
    cues.sort_by_key(|c| c.at);
    let mut resolved: Vec<Caption> = Vec::with_capacity(cues.len());
    for cue in cues {
        if let Some(prev) = resolved.last_mut() {
            if cue.at == prev.at {
                let merged = format!("{}\n{}", prev.text, cue.text);
                validate_text(&merged)?;
                let end = prev.end().max(cue.end());
                prev.text = merged;
                prev.length = end - prev.at;
                continue;
            }
            if cue.at < prev.end() {
                let trimmed = cue.at - prev.at;
                if trimmed == 0 {
                    continue;
                }
                prev.length = trimmed;
            }
        }
        resolved.push(cue);
    }
    Ok(resolved)
}

/// Format frame-based `Caption` cues as UTF-8 SRT text.
pub fn format_srt(captions: &[Caption], rate: [i32; 2]) -> String {
    let mut out = String::new();
    for (i, cue) in captions.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let start = format_timestamp(frame_to_ms(cue.at, rate));
        let end = format_timestamp(frame_to_ms(cue.end(), rate));
        out.push_str(&format!("{}\n{start} --> {end}\n{}\n", i + 1, cue.text));
    }
    out
}

pub fn read_srt(path: &Path, rate: [i32; 2]) -> Result<Vec<Caption>> {
    ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("srt")),
        "Expected a .srt subtitle file"
    );
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Cannot read UTF-8 SRT file: {}", path.display()))?;
    parse_srt(&content, rate)
}

pub fn write_srt(path: &Path, captions: &[Caption], rate: [i32; 2], replace: bool) -> Result<()> {
    let (file, target) = stage_srt(path, captions, rate)?;
    if replace {
        file.persist(&target)?;
    } else {
        file.persist_noclobber(&target)
            .context("Cannot write SRT to an existing file")?;
    }
    Ok(())
}

fn stage_srt(
    path: &Path,
    captions: &[Caption],
    rate: [i32; 2],
) -> Result<(tempfile::NamedTempFile, std::path::PathBuf)> {
    ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("srt")),
        "Expected a .srt output file"
    );
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = parent.canonicalize()?;
    let target = dir.join(path.file_name().context("Missing SRT filename")?);
    let text = format_srt(captions, rate);
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    Ok((file, target))
}

/// Publish a new subtitle file before committing the project. If the project
/// write is rejected, roll back only the file created by this request.
pub(crate) fn with_new_srt<T>(
    path: &Path,
    captions: &[Caption],
    rate: [i32; 2],
    commit: impl FnOnce() -> Result<T>,
) -> Result<(T, std::path::PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let (file, target) = stage_srt(path, captions, rate)?;
    let ours = file.as_file().metadata()?;
    let _open = file.persist_noclobber(&target)?;
    match commit() {
        Ok(value) => Ok((value, target)),
        Err(error) => {
            if let Ok(current) = target.symlink_metadata()
                && (ours.dev(), ours.ino()) == (current.dev(), current.ino())
            {
                std::fs::remove_file(&target)
                    .context("Project write failed and SRT cleanup failed")?;
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_ms_bijection_across_common_rates() {
        for rate in [
            [24, 1],
            [25, 1],
            [30, 1],
            [60, 1],
            [30000, 1001],
            [24000, 1001],
        ] {
            for frame in [0, 1, 2, 15, 29, 30, 41, 100, 1800, 10_000] {
                let ms = frame_to_ms(frame, rate);
                assert_eq!(
                    ms_to_frame(ms, rate),
                    frame,
                    "rate={rate:?} frame={frame} ms={ms}"
                );
            }
        }
    }

    #[test]
    fn parse_srt_handles_bom_crlf_dots_unicode_and_position_tags() -> Result<()> {
        let raw = "\u{FEFF}1\r\n00:00:00,500 --> 00:00:02.000 X1:0 Y1:0\r\nHello!\r\nTest glyphs ắ ệ ư.  \r\n\r\n2\r\n00:00:02,000 --> 00:00:03,500\r\nGlyphs a\u{0309} u\u{031B}\u{0323} 日 🐝\r\n\r\n3\r\n00:00:04,000 --> 00:00:04,500\r\n   \r\n";
        let cues = parse_srt(raw, [30, 1])?;
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].at, 15);
        assert_eq!(cues[0].length, 45);
        assert_eq!(cues[0].text, "Hello!\nTest glyphs ắ ệ ư.");
        assert_eq!(cues[1].at, 60);
        assert_eq!(cues[1].length, 45);
        assert_eq!(cues[1].text, "Glyphs a\u{0309} u\u{031B}\u{0323} 日 🐝");

        let exported = format_srt(&cues, [30, 1]);
        let round_trip = parse_srt(&exported, [30, 1])?;
        assert_eq!(round_trip, cues);
        Ok(())
    }

    #[test]
    fn parse_srt_resolves_overlaps_and_same_start_merges() -> Result<()> {
        let raw = "\
1
00:00:01,000 --> 00:00:03,000
First line

2
00:00:01,000 --> 00:00:02,500
Second same-start line

3
00:00:02,000 --> 00:00:04,000
Third overlapping line
";
        let cues = parse_srt(raw, [30, 1])?;
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].at, 30);
        assert_eq!(cues[0].end(), 60);
        assert_eq!(cues[0].text, "First line\nSecond same-start line");
        assert_eq!(cues[1].at, 60);
        assert_eq!(cues[1].end(), 120);
        assert_eq!(cues[1].text, "Third overlapping line");
        Ok(())
    }

    #[test]
    fn parse_srt_rejects_malformed_timestamps_and_control_chars() {
        assert!(parse_timestamp("00:60:00,000").is_err());
        assert!(parse_timestamp("00:00:60,000").is_err());
        assert!(parse_timestamp("00:00:01,12").is_err());
        assert!(parse_timestamp("bad").is_err());
        assert!(parse_srt("1\n00:00:02,000 --> 00:00:01,000\nhi\n", [30, 1]).is_err());
        assert!(parse_srt("not-a-number\n00:00:00,000 --> 00:00:01,000\nhi\n", [30, 1]).is_err());
        assert!(parse_srt("1\n00:00:00,000 --> 00:00:01,000\nhi\x07\n", [30, 1]).is_err());
        assert!(
            parse_srt("1\n00:00:00,000 --> 00:00:01,000\n", [30, 1])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn write_srt_respects_noclobber_and_extension() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("subtitles.srt");
        let cues = vec![Caption {
            at: 0,
            length: 30,
            text: "Hello".into(),
        }];
        write_srt(&path, &cues, [30, 1], false)?;
        assert!(write_srt(&path, &cues, [30, 1], false).is_err());
        write_srt(&path, &cues, [30, 1], true)?;
        assert!(write_srt(&dir.path().join("subtitles.txt"), &cues, [30, 1], true).is_err());
        assert_eq!(read_srt(&path, [30, 1])?, cues);
        Ok(())
    }
}
