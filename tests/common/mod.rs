use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

pub struct Worker {
    child: Child,
    diagnostics: File,
}

impl Worker {
    pub fn start(arg: &str, dir: &Path) -> Result<Self> {
        let exe = std::env::var_os("VOICE_EXE").map_or_else(
            || PathBuf::from(env!("CARGO_BIN_EXE_kohami")),
            PathBuf::from,
        );
        ensure!(exe.is_absolute(), "VOICE_EXE must be absolute");
        let diagnostics = tempfile::tempfile()?;
        let child = Command::new(exe)
            .arg(arg)
            .current_dir(dir)
            .env("KOHAMI_VOICE_DIAGNOSTICS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(diagnostics.try_clone()?)
            .spawn()?;
        Ok(Self { child, diagnostics })
    }

    pub fn request(&mut self, header: Value, pcm: &[u8]) -> Result<()> {
        let data = serde_json::to_vec(&header)?;
        let input = self.child.stdin.as_mut().unwrap();
        input.write_all(&u32::try_from(data.len())?.to_le_bytes())?;
        input.write_all(&data)?;
        input.write_all(pcm)?;
        Ok(())
    }

    pub fn response(&mut self, id: u64, op: &str) -> Result<(Value, Vec<u8>)> {
        let output = self.child.stdout.as_mut().unwrap();
        let mut len = [0; 4];
        output
            .read_exact(&mut len)
            .context("worker exited before response")?;
        let len = u32::from_le_bytes(len);
        ensure!((1..=1024 * 1024).contains(&len));
        let header: Value = serde_json::from_reader(output.take(len.into()))?;
        assert_eq!(header["id"], id);
        assert_eq!(header["op"], op);
        let size = header["bytes"].as_u64().context("missing payload length")?;
        if op == "audio" {
            ensure!(size > 0 && size <= 16 * 1024 * 1024 && size.is_multiple_of(2));
        } else {
            assert_eq!(size, 0);
        }
        if op == "audio" || op == "ready" {
            assert!(header.get("compute").is_none());
        }
        let mut pcm = vec![0; size as usize];
        output.read_exact(&mut pcm)?;
        Ok((header, pcm))
    }

    pub fn finish(mut self) -> Result<String> {
        drop(self.child.stdin.take());
        let mut extra = [0];
        ensure!(
            self.child.stdout.as_mut().unwrap().read(&mut extra)? == 0,
            "extra terminal frame"
        );
        let status = self.child.wait()?;
        ensure!(status.success(), "worker exited: {status}");
        self.logs()
    }

    fn logs(&mut self) -> Result<String> {
        self.diagnostics.rewind()?;
        let mut logs = String::new();
        self.diagnostics.read_to_string(&mut logs)?;
        Ok(logs
            .lines()
            .filter(|line| line.starts_with("stage="))
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Ok(logs) = self.logs() {
            eprintln!("{logs}");
        }
    }
}

pub fn check(device: &Value, input: bool) {
    let device = device.as_str().expect("missing compute device");
    let gpu = if input {
        matches!(device, "vulkan" | "metal")
    } else {
        matches!(
            device,
            "web_gpu" | "web_gpu_cpu" | "direct_ml" | "direct_ml_cpu"
        )
    };
    let cpu = matches!(device, "cpu" | "cpu_fallback");
    match std::env::var("EXPECT_VOICE").as_deref() {
        Ok("gpu") => assert!(gpu, "expected GPU, got {device}"),
        Ok("cpu") => assert!(cpu, "expected CPU, got {device}"),
        Err(_) => assert!(cpu || gpu),
        _ => panic!("EXPECT_VOICE must be cpu or gpu"),
    }
}
