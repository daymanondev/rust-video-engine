use super::check_cancel;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};

#[cfg(unix)]
pub(super) fn configure_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
pub(super) fn configure_process_group(_cmd: &mut Command) {}

#[cfg(unix)]
pub(super) fn kill_process_tree(child: &mut std::process::Child) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    let pid = child.id() as i32;
    if pid > 0 {
        unsafe {
            let _ = kill(-pid, SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
pub(super) fn kill_process_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolve the worker binary: `RVE_DIALOGUE_BIN` override (for offline tests) or
/// the current `rust-video-engine` executable invoked with `dialogue-worker`.
pub fn find_worker_binary() -> Result<(PathBuf, bool)> {
    if let Some(override_bin) = std::env::var_os("RVE_DIALOGUE_BIN").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(override_bin);
        ensure!(
            is_executable_file(&path),
            "RVE_DIALOGUE_BIN is not an executable file: {}",
            path.display()
        );
        return Ok((path, true));
    }
    let exe = std::env::current_exe().context("Cannot resolve current executable path")?;
    Ok((exe, false))
}

fn parse_progress_line(line: &str) -> Option<u32> {
    let rest = line.trim().strip_prefix("PROGRESS ")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok().map(|v| v.min(100))
}

pub(super) fn run_worker_subprocess(
    model_kind: &str,
    model_path: &Path,
    input_wav: &Path,
    output_wav: &Path,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(u32),
) -> Result<()> {
    check_cancel(cancel)?;
    let (binary, is_override) = find_worker_binary()?;
    let mut cmd = Command::new(&binary);
    configure_process_group(&mut cmd);
    if !is_override {
        cmd.arg("dialogue-worker");
    }
    cmd.args(["--model-kind", model_kind, "--model"])
        .arg(model_path)
        .args(["--input"])
        .arg(input_wav)
        .args(["--output"])
        .arg(output_wav);
    if let Ok(ep) = std::env::var("RVE_DIALOGUE_EP")
        && !ep.trim().is_empty()
    {
        cmd.args(["--ep", ep.trim()]);
    }
    cmd.args(["--threads", "4"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to launch dialogue worker {}", binary.display()))?;
    let stderr = child.stderr.take().context("Missing worker stderr")?;
    let progress = Arc::new(AtomicU32::new(0));
    let progress_reader = progress.clone();
    let stderr_tail = thread::spawn(move || -> String {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::with_capacity(256);
        let mut tail = String::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    if let Some(pct) = parse_progress_line(&line) {
                        progress_reader.store(pct, Ordering::Relaxed);
                    } else {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() && tail.len() < 2048 {
                            if !tail.is_empty() {
                                tail.push('\n');
                            }
                            let rem = 2048 - tail.len();
                            let slice: String = trimmed.chars().take(rem).collect();
                            tail.push_str(&slice);
                        }
                    }
                }
            }
        }
        tail
    });

    let mut last_pct = u32::MAX;
    let status = loop {
        let pct = progress.load(Ordering::Relaxed);
        if pct != last_pct {
            on_progress(pct);
            last_pct = pct;
        }
        if cancel.load(Ordering::Acquire) {
            kill_process_tree(&mut child);
            let _ = stderr_tail.join();
            bail!("Dialogue isolation canceled");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(25));
    };
    let final_pct = progress.load(Ordering::Relaxed);
    if final_pct != last_pct {
        on_progress(final_pct);
    }
    let stderr_msg = stderr_tail.join().unwrap_or_default();
    if !status.success() {
        let detail = stderr_msg.trim();
        if !detail.is_empty() {
            bail!("Dialogue worker failed: {detail}");
        }
        bail!("Dialogue worker exited with {status}");
    }
    ensure!(
        output_wav.is_file(),
        "Dialogue worker did not write output WAV: {}",
        output_wav.display()
    );
    Ok(())
}
