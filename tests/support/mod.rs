use anyhow::{Context, Result, ensure};
use rust_video_engine::audio::EXPORT_RATE;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    pub fn spawn_with_env(envs: &[(&str, &Path)]) -> Result<Self> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"));
        cmd.arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .context("failed to spawn rust-video-engine mcp")?;
        let stdin = child.stdin.take().context("missing child stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("missing child stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
    }

    #[allow(dead_code)]
    pub fn notify(&mut self, method: &str) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        writeln!(self.stdin, "{}", serde_json::to_string(&msg)?)?;
        self.stdin.flush()?;
        Ok(())
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{}", serde_json::to_string(&msg)?)?;
        self.stdin.flush()?;
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line)?;
        ensure!(n > 0, "MCP server closed stdout unexpectedly");
        let reply: Value = serde_json::from_str(line.trim())
            .with_context(|| format!("non-JSON line on MCP stdout: {line:?}"))?;
        ensure!(
            reply["id"] == json!(id),
            "MCP reply id mismatch: expected {id}, got {reply}"
        );
        Ok(reply)
    }

    pub fn tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let reply = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )?;
        ensure!(reply.get("error").is_none(), "JSON-RPC error: {reply}");
        Ok(reply["result"].clone())
    }

    pub fn shutdown(mut self) -> Result<()> {
        drop(self.stdin);
        let status = self.child.wait()?;
        ensure!(status.success(), "MCP server exited with {status}");
        Ok(())
    }
}

#[allow(dead_code)]
pub fn write_sine_wav(path: &Path, seconds: usize, freq_hz: f32, amplitude: f32) -> Result<()> {
    let rate = EXPORT_RATE;
    let samples = seconds * rate as usize;
    let mut data = Vec::with_capacity(44 + samples * 4);
    let data_bytes = (samples * 4) as u32;
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&rate.to_le_bytes());
    data.extend_from_slice(&(rate * 4).to_le_bytes());
    data.extend_from_slice(&4u16.to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / rate as f32;
        let s = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * amplitude;
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        data.extend_from_slice(&v.to_le_bytes());
        data.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, data)?;
    Ok(())
}
