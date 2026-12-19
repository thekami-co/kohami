use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use tempfile::NamedTempFile;

use super::Stage;

pub(super) struct Output {
    pub json: bool,
    pub path: Option<PathBuf>,
}

impl Output {
    pub(super) fn parse(args: impl Iterator<Item = OsString>) -> Result<Self> {
        let mut json = false;
        let mut path = None;
        for arg in args {
            if arg == "--json" && !json {
                json = true;
            } else if path.is_none() && Path::new(&arg).extension().is_some_and(|e| e == "json") {
                path = Some(PathBuf::from(arg));
            } else {
                bail!("Usage: kohami --benchmark [--json] [report.json]");
            }
        }
        if !json && path.is_none() {
            let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
            path = Some(PathBuf::from(format!("kohami-benchmark-{timestamp}.json")));
        }
        Ok(Self { json, path })
    }

    pub(super) fn file(&self) -> Result<Option<NamedTempFile>> {
        let Some(path) = &self.path else {
            return Ok(None);
        };
        ensure!(
            !path.try_exists()?,
            "Report already exists. Choose another filename."
        );
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Ok(Some(
            NamedTempFile::new_in(dir).context("Cannot write benchmark report")?,
        ))
    }

    pub(super) fn print(&self, out: &mut impl Write, report: &Value) -> Result<()> {
        if self.json {
            serde_json::to_writer_pretty(&mut *out, report)?;
            writeln!(out)?;
        } else {
            summary(out, report)?;
            if let Some(path) = &self.path {
                writeln!(out, "\nSaved {}", path.display())?;
            }
        }
        Ok(())
    }
}

fn summary(out: &mut impl Write, report: &Value) -> io::Result<()> {
    let os = report["os_version"]
        .as_str()
        .or_else(|| report["os"].as_str())
        .unwrap_or_default();
    writeln!(out, "\nKohami voice benchmark  ·  {os}")?;
    let adapter = &report["graphics_probe"]["adapter"];
    if let Some(gpu) = adapter["model"].as_str() {
        write!(out, "{gpu}")?;
        if let Some(driver) = adapter["driver_version"].as_str() {
            write!(out, "  ·  {driver}")?;
        }
        writeln!(out)?;
    } else {
        writeln!(out, "Offscreen graphics probe unavailable")?;
    }
    if report["cpu_forced"] == true {
        writeln!(out, "Voice processing forced to CPU")?;
    }
    writeln!(
        out,
        "\n{:<11} {:<14} {:>9} {:>9} {:>10} {:>12}",
        "Stage", "Compute", "Cold", "Warm", "Peak VRAM", "Slow frames"
    )?;
    writeln!(out, "{:─<70}", "")?;
    let mut measured = false;
    for stage in Stage::ALL {
        let name = match stage {
            Stage::Dictation => "Dictation",
            Stage::Supertonic => "Supertonic",
            Stage::Rvc => "RVC",
        };
        let row = &report["voice"][stage.name()];
        if row["status"] != "ok" {
            let status = if row["status"] == "skipped" {
                "Skipped"
            } else {
                "Failed"
            };
            let reason = row["reason"].as_str().unwrap_or_default().replace('_', " ");
            writeln!(out, "{name:<11} {status} — {reason}")?;
            continue;
        }
        measured = true;
        let warm = &row["warm"];
        let metrics = &warm["metrics"];
        let compute = match warm["compute"].as_str() {
            Some("web_gpu_cpu") => "WebGPU + CPU",
            Some("web_gpu") => "WebGPU",
            Some("direct_ml_cpu") => "DirectML + CPU",
            Some("direct_ml") => "DirectML",
            Some("vulkan") => "Vulkan",
            Some("metal") => "Metal",
            Some("cpu_fallback") if report["cpu_forced"] != true => "CPU fallback",
            Some("cpu" | "cpu_fallback") => "CPU",
            _ => "—",
        };
        let cold = duration(&row["cold"]["metrics"]["elapsed_ms"]);
        let elapsed = duration(&metrics["elapsed_ms"]);
        let vram = metrics["peak_worker_gpu_memory"]["dedicated_bytes"]
            .as_u64()
            .map(|bytes| format!("{:.0} MiB", bytes as f64 / 1048576.0))
            .unwrap_or_else(|| "—".into());
        let frames = &metrics["frames"];
        let slow = match (
            frames["over_60hz_budget"].as_u64(),
            frames["samples"].as_u64(),
        ) {
            (Some(over), Some(total)) => format!("{over}/{total}"),
            _ => "—".into(),
        };
        writeln!(
            out,
            "{name:<11} {compute:<14} {cold:>9} {elapsed:>9} {vram:>10} {slow:>12}"
        )?;
    }
    if measured {
        writeln!(
            out,
            "\nCompute, VRAM and frames: warm run. Slow = over 16.7 ms at 60 Hz."
        )?;
    } else {
        writeln!(out, "\nCheck voice packs in Settings → Voice & audio.")?;
    }
    Ok(())
}

fn duration(value: &Value) -> String {
    match value.as_f64() {
        Some(ms) if ms >= 1000.0 => format!("{:.2} s", ms / 1000.0),
        Some(ms) => format!("{ms:.0} ms"),
        None => "—".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_stdout_is_one_document_without_an_implicit_file() -> Result<()> {
        let output = Output::parse([OsString::from("--json")].into_iter())?;
        assert!(output.path.is_none());
        let report = json!({"voice":{"dictation":{"status":"skipped"}}});
        let mut bytes = Vec::new();
        output.print(&mut bytes, &report)?;
        assert_eq!(serde_json::from_slice::<Value>(&bytes)?, report);
        Ok(())
    }

    #[test]
    fn distinguishes_missing_counters_from_measured_zero_and_skips() -> Result<()> {
        let report = json!({"voice":{
            "dictation":{"status":"ok","warm":{"compute":"cpu_fallback","metrics":{
                "elapsed_ms":13.0,"frames":{"samples":4,"over_60hz_budget":0}}}},
            "supertonic":{"status":"skipped","reason":"spoken_replies_not_installed"},
            "rvc":{"status":"failed","reason":"worker_load_failed"}
        }});
        let mut bytes = Vec::new();
        Output::parse(std::iter::empty())?.print(&mut bytes, &report)?;
        let text = String::from_utf8(bytes)?;
        assert!(text.contains("CPU fallback"));
        assert!(text.contains("0/4"));
        assert!(!text.contains("0 MiB"));
        assert!(text.contains("Skipped — spoken replies not installed"));
        assert!(text.contains("Failed — worker load failed"));
        Ok(())
    }
}
