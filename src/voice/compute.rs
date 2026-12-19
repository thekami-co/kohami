use std::{ffi::CStr, path::Path, ptr};

use anyhow::{Context, Result};
use ort::{
    AsPointer, Error,
    session::{Session, builder::SessionBuilder},
};

use super::{CustomVoice, RvcTuning};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Compute {
    Cpu,
    CpuFallback,
    Vulkan,
    Metal,
    WebGpu,
    WebGpuCpu,
    DirectMl,
    DirectMlCpu,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ComputeReport {
    Dictation {
        input: Compute,
    },
    Speech {
        output: Compute,
        #[serde(skip_serializing_if = "Option::is_none")]
        rvc: Option<Compute>,
    },
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct ComputeStatus {
    pub input: Option<Compute>,
    pub output: Option<Compute>,
    pub rvc: Option<(CustomVoice, RvcTuning, Compute)>,
}

impl ComputeStatus {
    pub(super) fn clear(&mut self, input: bool, output: bool, rvc: bool) -> bool {
        let mut changed = false;
        if input {
            changed |= self.input.take().is_some();
        }
        if output {
            changed |= self.output.take().is_some();
        }
        if rvc {
            changed |= self.rvc.take().is_some();
        }
        changed
    }

    pub(super) fn record(
        &mut self,
        report: ComputeReport,
        custom: Option<&(CustomVoice, RvcTuning)>,
    ) -> bool {
        match report {
            ComputeReport::Dictation { input } => self.input.replace(input) != Some(input),
            ComputeReport::Speech { output, rvc } => {
                let changed = self.output.replace(output) != Some(output);
                if let Some((device, (voice, tuning))) = rvc.zip(custom)
                    && !self
                        .rvc
                        .as_ref()
                        .is_some_and(|(v, t, d)| v == voice && t == tuning && *d == device)
                {
                    self.rvc = Some((voice.clone(), *tuning, device));
                    return true;
                }
                changed
            }
        }
    }
}

pub(super) fn forced() -> bool {
    std::env::var_os("KOHAMI_VOICE_CPU").is_some_and(|v| v == "1")
}

pub(super) fn diagnostics() -> bool {
    std::env::var_os("KOHAMI_VOICE_DIAGNOSTICS").is_some_and(|v| v == "1")
}

const PROVIDER: &str = if cfg!(target_os = "windows") {
    "directml"
} else {
    "webgpu"
};

#[derive(Default, Debug, Clone, Copy)]
pub(super) struct Placement {
    cpu: usize,
    gpu: usize,
    heavy: usize,
}

impl Placement {
    fn record(&mut self, provider: &[u8], op: &[u8]) {
        if matches!(op, b"MemcpyFromHost" | b"MemcpyToHost" | b"Memcpy") {
            return;
        }
        if matches!(
            provider,
            b"WebGpuExecutionProvider" | b"DmlExecutionProvider"
        ) {
            self.gpu += 1;
            if matches!(
                op,
                b"Conv"
                    | b"ConvTranspose"
                    | b"MatMul"
                    | b"Gemm"
                    | b"FusedConv"
                    | b"FusedMatMul"
                    | b"FusedGemm"
                    | b"QLinearConv"
                    | b"QLinearMatMul"
                    | b"MatMulInteger"
                    | b"ConvInteger"
            ) {
                self.heavy += 1;
            }
        } else {
            self.cpu += 1;
        }
    }

    fn report(self, stage: &str, reason: &str) {
        if diagnostics() {
            eprintln!(
                "stage={stage} provider={PROVIDER} reason={reason} gpu={} heavy={} cpu={}",
                self.gpu, self.heavy, self.cpu
            );
        }
    }
}

// ORT owns both arrays and every string. Read them only while the session is
// borrowed, and never construct slices from a possibly null empty array.
fn placement(session: &Session) -> ort::Result<Placement> {
    let api = ort::api();
    let mut assigned = Placement::default();
    let mut graphs = ptr::null();
    let mut count = 0;
    // SAFETY: all output pointers come from checked ORT calls on this session;
    // the counts bound pointer arithmetic and ORT supplies nul-terminated names.
    unsafe {
        Error::result_from_status((api.Session_GetEpGraphAssignmentInfo)(
            session.ptr(),
            &mut graphs,
            &mut count,
        ))?;
        if graphs.is_null() {
            return Ok(assigned);
        }
        for i in 0..count {
            let graph = *graphs.add(i);
            if graph.is_null() {
                return Err(Error::new("Missing assignment"));
            }
            let mut provider = ptr::null();
            let mut nodes = ptr::null();
            let mut len = 0;
            Error::result_from_status((api.EpAssignedSubgraph_GetEpName)(graph, &mut provider))?;
            Error::result_from_status((api.EpAssignedSubgraph_GetNodes)(
                graph, &mut nodes, &mut len,
            ))?;
            if len == 0 {
                continue;
            }
            if provider.is_null() || nodes.is_null() {
                return Err(Error::new("Missing provider or nodes"));
            }
            let provider = CStr::from_ptr(provider).to_bytes();
            for j in 0..len {
                let node = *nodes.add(j);
                if node.is_null() {
                    return Err(Error::new("Missing assigned node"));
                }
                let mut op = ptr::null();
                Error::result_from_status((api.EpAssignedNode_GetOperatorType)(node, &mut op))?;
                if op.is_null() {
                    return Err(Error::new("Missing operator"));
                }
                assigned.record(provider, CStr::from_ptr(op).to_bytes());
            }
        }
    }
    Ok(assigned)
}

fn builder() -> ort::Result<SessionBuilder> {
    // Only one model runs at once. Do not let idle pools contend with local chat.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    Ok(Session::builder()?
        .with_intra_threads(threads)?
        .with_intra_op_spinning(false)?
        .with_log_level(ort::logging::LogLevel::Fatal)?)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn accelerate(builder: SessionBuilder) -> Result<SessionBuilder, &'static str> {
    use ort::{environment::Environment, ep::ExecutionProviderLibrary};
    use std::sync::{Arc, LazyLock};
    type Plugin = (Arc<Environment>, ExecutionProviderLibrary);
    static PLUGIN: LazyLock<Result<Plugin, &'static str>> = LazyLock::new(|| {
        let exe = std::env::current_exe().map_err(|_| "missing_plugin")?;
        let path = exe.with_file_name("libonnxruntime_providers_webgpu.so");
        if !path.is_file() {
            return Err("missing_plugin");
        }
        let env = Environment::current().map_err(|_| "environment")?;
        let library = env
            .register_ep_library("webgpu", path)
            .map_err(|_| "registration")?;
        Ok((env, library))
    });
    let (env, _) = PLUGIN.as_ref().map_err(|e| *e)?;
    let device = env
        .devices()
        .find(|d| d.ep().ok() == Some("WebGpuExecutionProvider"))
        .ok_or("no_adapter")?;
    builder
        .with_devices(
            [device],
            // ORT 1.28's NHWC rewrite omits preassigned compute nodes from
            // assignment records. Keep the exported layout for auditable placement.
            Some(&[
                (
                    "WebGpuExecutionProvider.powerPreference".into(),
                    "high-performance".into(),
                ),
                (
                    "WebGpuExecutionProvider.preferredLayout".into(),
                    "NCHW".into(),
                ),
            ]),
        )
        .map_err(|_| "registration")
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn accelerate(builder: SessionBuilder) -> Result<SessionBuilder, &'static str> {
    use ort::ep::{DirectML, directml::PerformancePreference};
    let provider = DirectML::default()
        .with_performance_preference(PerformancePreference::HighPerformance)
        .build()
        .error_on_failure();
    let registration_error = |_| "registration";
    builder
        .with_parallel_execution(false)
        .map_err(registration_error)?
        .with_memory_pattern(false)
        .map_err(registration_error)?
        .with_execution_providers([provider])
        .map_err(registration_error)
}

#[cfg(not(all(
    target_arch = "x86_64",
    any(target_os = "windows", target_os = "linux")
)))]
fn accelerate(_: SessionBuilder) -> Result<SessionBuilder, &'static str> {
    Err("cpu_only")
}

#[derive(Debug)]
pub(super) struct Inference(pub(super) &'static str);

impl std::fmt::Display for Inference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Inference {}

pub(super) struct Stage<T> {
    model: Option<T>,
    pub(super) sessions: Sessions,
}

impl<T> Stage<T> {
    pub(super) fn new(model: T, sessions: Sessions) -> Self {
        Self {
            model: Some(model),
            sessions,
        }
    }

    // Each attempt owns its complete output. No window reaches playback here.
    pub(super) fn run<R>(
        &mut self,
        stage: &str,
        check: impl Fn(&T) -> Result<()>,
        mut infer: impl FnMut(&mut T) -> Result<R>,
        reload: impl FnOnce(&mut Sessions) -> Result<T>,
    ) -> Result<R> {
        let model = self
            .model
            .as_mut()
            .context("Voice reload failed. Restart voice.")?;
        check(model)?;
        match infer(model) {
            Err(error) if self.sessions.gpu && error.is::<Inference>() => {
                Placement::default().report(stage, "runtime");
                check(model)?;
                drop(self.model.take());
                self.sessions = Sessions::new(false, self.sessions.custom_voice);
                infer(self.model.insert(reload(&mut self.sessions)?))
            }
            result => result,
        }
    }
}

pub(super) struct Sessions {
    auto: bool,
    custom_voice: bool,
    pub(super) gpu: bool,
    cpu: bool,
}

impl Sessions {
    pub(super) fn new(auto: bool, custom_voice: bool) -> Self {
        Self {
            auto,
            custom_voice,
            gpu: false,
            cpu: false,
        }
    }

    pub(super) fn device(&self) -> Compute {
        if !self.gpu {
            return if !self.auto
                || cfg!(all(
                    target_arch = "x86_64",
                    any(target_os = "linux", target_os = "windows")
                )) {
                Compute::CpuFallback
            } else {
                Compute::Cpu
            };
        }
        match (cfg!(target_os = "windows"), self.cpu) {
            (true, false) => Compute::DirectMl,
            (true, true) => Compute::DirectMlCpu,
            (false, false) => Compute::WebGpu,
            (false, true) => Compute::WebGpuCpu,
        }
    }

    pub(super) fn file(&mut self, path: &Path) -> Result<Session> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let stage = match name.as_ref() {
            "duration_predictor.onnx" => "duration",
            "text_encoder.onnx" => "text",
            "vector_estimator.onnx" => "estimator",
            "vocoder.onnx" => "vocoder",
            "rmvpe.onnx" => "pitch",
            _ if name.ends_with(".conditioning.onnx") => "conditioning",
            _ => "generator",
        };
        self.commit(stage, |mut b| b.commit_from_file(path))
            .with_context(|| format!("Could not load {name}. Repair voice in Settings."))
    }

    pub(super) fn memory(&mut self, graph: &[u8]) -> Result<Session> {
        Ok(self.commit("contentvec", |mut b| b.commit_from_memory(graph))?)
    }

    fn commit(
        &mut self,
        stage: &str,
        load: impl Fn(SessionBuilder) -> ort::Result<Session>,
    ) -> ort::Result<Session> {
        // WebGPU shares one context across a worker, initialized by its first
        // graph (Supertonic). Submit RVC work one dispatch at a time so the
        // compositor can run between the decoder's expensive convolutions.
        let limit_dispatches = cfg!(target_os = "linux") && self.custom_voice;
        self.select(
            stage,
            || {
                let b = builder()
                    .and_then(|mut b| {
                        if limit_dispatches {
                            b = b.with_config_entry(
                                "ep.webgpuexecutionprovider.maxNumPendingDispatches",
                                "1",
                            )?;
                        }
                        Ok(b.with_config_entry("session.record_ep_graph_assignment_info", "1")?)
                    })
                    .map_err(|_| "options")?;
                let session = load(accelerate(b)?).map_err(|error| {
                    // Dawn discovers adapters at commit, not EP registration.
                    // ORT exposes this distinction only in its diagnostic text;
                    // never use the text to decide whether to retry.
                    if diagnostics() && error.message().contains("Failed to get a WebGPU adapter") {
                        "no_adapter"
                    } else {
                        "commit"
                    }
                })?;
                let assigned = placement(&session).map_err(|_| "assignment")?;
                Ok((session, assigned))
            },
            || load(builder()?),
        )
    }

    fn select<T>(
        &mut self,
        stage: &str,
        candidate: impl FnOnce() -> Result<(T, Placement), &'static str>,
        cpu: impl FnOnce() -> ort::Result<T>,
    ) -> ort::Result<T> {
        if self.auto {
            match candidate() {
                Ok((session, assigned)) if assigned.heavy > 0 => {
                    assigned.report(stage, "assigned");
                    self.gpu = true;
                    self.cpu |= assigned.cpu > 0;
                    return Ok(session);
                }
                Ok((_, assigned)) => assigned.report(stage, "no_heavy_ops"),
                Err(reason) => Placement::default().report(stage, reason),
            }
        } else {
            Placement::default().report(stage, "forced_cpu");
        }
        self.cpu = true;
        cpu()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_one_pack_only_clears_its_stage() {
        let mut status = ComputeStatus::default();
        let custom = (
            CustomVoice {
                model: "test.pth".into(),
                index: None,
            },
            RvcTuning::default(),
        );
        status.record(
            ComputeReport::Dictation {
                input: Compute::Vulkan,
            },
            None,
        );
        status.record(
            ComputeReport::Speech {
                output: Compute::WebGpuCpu,
                rvc: Some(Compute::CpuFallback),
            },
            Some(&custom),
        );
        assert!(status.clear(false, false, true));
        assert_eq!(status.input, Some(Compute::Vulkan));
        assert_eq!(status.output, Some(Compute::WebGpuCpu));
        assert!(status.rvc.is_none());
        assert!(!status.clear(false, false, true));
    }

    #[test]
    fn failed_second_window_restarts_whole_segment_and_stays_cpu() {
        let mut sessions = Sessions::new(true, false);
        sessions.gpu = true;
        let mut stage = Stage::new("gpu", sessions);
        let mut calls = Vec::new();
        let mut infer = |model: &mut &str| {
            let mut result = Vec::new();
            for window in 0..2 {
                calls.push((model.to_string(), window));
                if *model == "gpu" && window == 1 {
                    return Err(Inference("failed window").into());
                }
                result.push(window);
            }
            Ok(result)
        };
        assert_eq!(
            stage
                .run("rvc", |_| Ok(()), &mut infer, |_| Ok("cpu"))
                .unwrap(),
            [0, 1]
        );
        assert_eq!(
            stage.run("rvc", |_| Ok(()), infer, |_| panic!()).unwrap(),
            [0, 1]
        );
        assert_eq!(
            calls,
            [
                ("gpu", 0),
                ("gpu", 1),
                ("cpu", 0),
                ("cpu", 1),
                ("cpu", 0),
                ("cpu", 1)
            ]
            .map(|(m, w)| (m.to_owned(), w))
        );
        let error = stage
            .run::<()>(
                "rvc",
                |_| Ok(()),
                |_| Err(Inference("cpu failure").into()),
                |_| panic!(),
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "cpu failure");
    }

    #[test]
    fn changed_sources_and_invalid_input_are_not_retried() {
        let mut sessions = Sessions::new(true, false);
        sessions.gpu = true;
        let mut stage = Stage::new((), sessions);
        let count = std::cell::Cell::new(0);
        let err = stage
            .run::<()>(
                "rvc",
                |_| {
                    anyhow::ensure!(count.replace(1) == 0, "changed");
                    Ok(())
                },
                |_| Err(Inference("runtime").into()),
                |_| panic!(),
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "changed");
        let err = stage
            .run::<()>(
                "rvc",
                |_| Ok(()),
                |_| anyhow::bail!("invalid"),
                |_| panic!(),
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid");
    }

    #[test]
    fn rejected_provider_and_light_nodes_fall_back_independently() {
        let mut sessions = Sessions::new(true, false);
        let mut nodes = Placement::default();
        for op in [b"MemcpyFromHost".as_slice(), b"Add", b"Reshape"] {
            nodes.record(b"WebGpuExecutionProvider", op);
        }
        for candidate in [Err("registration"), Ok(("gpu", nodes))] {
            assert_eq!(
                sessions.select("text", || candidate, || Ok("cpu")).unwrap(),
                "cpu"
            );
            assert!(!sessions.gpu);
        }
        nodes.record(b"DmlExecutionProvider", b"Conv");
        assert_eq!(
            sessions
                .select("vocoder", || Ok(("gpu", nodes)), || panic!())
                .unwrap(),
            "gpu"
        );
        assert!(sessions.gpu && sessions.cpu);
    }
}
