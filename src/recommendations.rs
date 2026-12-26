use std::cmp::Ordering;

use anyhow::{Result, ensure};
use llmfit_core::{
    Capability, FitLevel, InferenceRuntime, LlmModel, ModelDatabase, ModelFit, ModelFormat,
    PlanRequest, RunMode, SystemSpecs, UseCase, estimate_model_plan, providers::ollama_pull_tag,
};

use crate::ollama::valid_pull_tag;

#[cfg(windows)]
mod windows_hardware;

const CONTEXT: u32 = 4096;
const MIN_TPS: f64 = 8.0;
const PER_PURPOSE: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Purpose {
    Chat,
    Coding,
    Reasoning,
    Images,
}

impl Purpose {
    pub(crate) const ALL: [Self; 4] = [Self::Chat, Self::Coding, Self::Reasoning, Self::Images];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Coding => "Coding",
            Self::Reasoning => "Problem solving",
            Self::Images => "Images",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Candidate {
    tag: String,
    purpose: Purpose,
    estimated_bytes: u64,
}

impl Candidate {
    pub(crate) fn tag(&self) -> &str {
        &self.tag
    }

    pub(crate) fn purpose(&self) -> Purpose {
        self.purpose
    }

    pub(crate) fn estimated_bytes(&self) -> u64 {
        self.estimated_bytes
    }

    pub(crate) fn matches_installed(&self, vision: bool) -> bool {
        self.purpose != Purpose::Images || vision
    }

    #[cfg(test)]
    pub(crate) fn fixture(tag: &str, purpose: Purpose) -> Self {
        Self {
            tag: tag.to_owned(),
            purpose,
            estimated_bytes: 1_000_000_000,
        }
    }
}

pub(crate) fn detect() -> Result<Vec<Candidate>> {
    // llmfit's Windows probe launches PowerShell and vendor CLIs with visible consoles.
    #[cfg(windows)]
    let system = windows_hardware::detect();
    #[cfg(not(windows))]
    let system = SystemSpecs::detect();
    evaluate(&system)
}

fn evaluate(system: &SystemSpecs) -> Result<Vec<Candidate>> {
    ensure!(
        system.total_cpu_cores > 0
            && system.total_ram_gb.is_finite()
            && system.total_ram_gb > 0.0
            && (0.0..=system.total_ram_gb).contains(&system.available_ram_gb)
            && [
                system.gpu_vram_gb,
                system.total_gpu_vram_gb,
                system.gpu_available_gb,
            ]
            .into_iter()
            .flatten()
            .all(|gb| gb.is_finite() && gb >= 0.0),
        "Invalid hardware measurements"
    );
    let db = ModelDatabase::embedded();
    let entries = db
        .get_all_models()
        .iter()
        .map(|model| (model, db.pipeline_tag(&model.name)));
    evaluate_entries(system, entries)
}

fn mapped_model(model: &LlmModel, pipeline: Option<&str>) -> Option<(String, Purpose)> {
    if !matches!(pipeline, Some("text-generation" | "image-text-to-text"))
        || model.format != ModelFormat::Gguf
        || model.requires_specialized_runtime()
    {
        return None;
    }
    let tag = ollama_pull_tag(&model.name)?;
    if !valid_pull_tag(&tag) || model.is_sanitization_demoted() {
        return None;
    }
    let purpose = match UseCase::from_model(model) {
        UseCase::Embedding => return None,
        _ if model.capabilities.contains(&Capability::Vision) => Purpose::Images,
        UseCase::Coding => Purpose::Coding,
        UseCase::Reasoning => Purpose::Reasoning,
        UseCase::Chat | UseCase::General => Purpose::Chat,
        UseCase::Multimodal => return None,
    };
    Some((tag, purpose))
}

fn download_bytes(tps: f64, disk_gb: f64) -> Option<u64> {
    let bytes = (disk_gb * 1_000_000_000.0).round();
    (tps.is_finite() && tps >= MIN_TPS && (1.0..u64::MAX as f64).contains(&bytes))
        .then_some(bytes as u64)
}

fn evaluate_entries<'a>(
    system: &SystemSpecs,
    entries: impl Iterator<Item = (&'a LlmModel, Option<&'a str>)>,
) -> Result<Vec<Candidate>> {
    let request = PlanRequest {
        context: CONTEXT,
        quant: None,
        target_tps: Some(MIN_TPS),
        kv_quant: None,
    };
    let mut evaluated = false;
    let mut ranked = Vec::new();
    for (model, pipeline) in entries {
        let Some((tag, purpose)) = mapped_model(model, pipeline) else {
            continue;
        };
        let Ok(plan) = estimate_model_plan(model, &request, system) else {
            continue;
        };
        evaluated = true;
        let Some(estimated_bytes) = download_bytes(plan.current.estimated_tps, plan.disk_size_gb)
        else {
            continue;
        };
        let cpu_only = plan.current.run_mode == RunMode::CpuOnly;
        match plan.current.fit_level {
            FitLevel::Perfect | FitLevel::Good => {}
            // llmfit 1.1.27's planner caps CPU at Marginal. Require its normal
            // Good headroom at the actual download quant AND a Good CPU fit below.
            FitLevel::Marginal
                if cpu_only
                    && model.estimate_memory_gb(&plan.quantization, CONTEXT)
                        <= system.available_ram_gb * 0.85 => {}
            _ => continue,
        }
        let fit = ModelFit::analyze_with_forced_runtime(
            model,
            system,
            Some(CONTEXT),
            Some(InferenceRuntime::LlamaCpp),
        );
        if !fit.score.is_finite()
            || (plan.current.fit_level == FitLevel::Marginal
                && (fit.run_mode != RunMode::CpuOnly || fit.fit_level != FitLevel::Good))
        {
            continue;
        }
        ranked.push(Ranked {
            candidate: Candidate {
                tag,
                purpose,
                estimated_bytes,
            },
            name: &model.name,
            perfect: plan.current.fit_level == FitLevel::Perfect,
            score: fit.score,
        });
    }
    ensure!(evaluated, "No mapped model could be evaluated");
    Ok(shortlist(ranked))
}

struct Ranked<'a> {
    candidate: Candidate,
    name: &'a str,
    perfect: bool,
    score: f64,
}

impl Ranked<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        other
            .perfect
            .cmp(&self.perfect)
            .then_with(|| other.score.total_cmp(&self.score))
            .then_with(|| {
                self.candidate
                    .estimated_bytes
                    .cmp(&other.candidate.estimated_bytes)
            })
            .then_with(|| self.candidate.tag.cmp(&other.candidate.tag))
            .then_with(|| self.name.cmp(other.name))
    }
}

fn shortlist(mut ranked: Vec<Ranked<'_>>) -> Vec<Candidate> {
    // Different catalog names can refer to the very same Ollama download.
    ranked.sort_unstable_by(|a, b| {
        a.candidate
            .tag
            .cmp(&b.candidate.tag)
            .then_with(|| a.compare(b))
    });
    ranked.dedup_by(|a, b| a.candidate.tag == b.candidate.tag);
    ranked.sort_unstable_by(Ranked::compare);
    let mut counts = [0; Purpose::ALL.len()];
    let mut choices = Vec::new();
    for entry in ranked {
        let count = &mut counts[entry.candidate.purpose as usize];
        if *count < PER_PURPOSE {
            choices.push(entry.candidate);
            *count += 1;
        }
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::*;
    use llmfit_core::GpuBackend;

    fn cpu() -> SystemSpecs {
        SystemSpecs {
            total_ram_gb: 16.0,
            available_ram_gb: 12.0,
            total_cpu_cores: 8,
            cpu_name: "Test CPU".into(),
            has_gpu: false,
            gpu_vram_gb: None,
            total_gpu_vram_gb: None,
            gpu_available_gb: None,
            gpu_name: None,
            gpu_count: 0,
            unified_memory: false,
            backend: GpuBackend::CpuX86,
            gpus: Vec::new(),
            cluster_mode: false,
            cluster_node_count: 0,
            cluster_node_gpu_counts: Vec::new(),
        }
    }

    #[test]
    fn embedded_choices_require_memory_and_explicit_local_mappings() {
        let db = ModelDatabase::embedded();
        let entries = || {
            db.get_all_models()
                .iter()
                .map(|model| (model, db.pipeline_tag(&model.name)))
        };
        let exhausted = SystemSpecs {
            available_ram_gb: 0.25,
            ..cpu()
        };
        assert!(evaluate_entries(&exhausted, entries()).unwrap().is_empty());
        let gpu = SystemSpecs {
            has_gpu: true,
            gpu_vram_gb: Some(24.0),
            total_gpu_vram_gb: Some(24.0),
            gpu_available_gb: Some(24.0),
            gpu_count: 1,
            gpu_name: Some("Test GPU".into()),
            backend: GpuBackend::Cuda,
            ..cpu()
        };
        let mapped: std::collections::HashSet<_> = entries()
            .filter_map(|(model, _)| ollama_pull_tag(&model.name))
            .collect();
        for system in [cpu(), gpu] {
            let choices = evaluate_entries(&system, entries()).unwrap();
            assert!(choices.iter().any(|c| c.purpose() == Purpose::Chat));
            if system.has_gpu {
                for purpose in Purpose::ALL {
                    assert!(
                        choices.iter().any(|c| c.purpose() == purpose),
                        "{purpose:?}"
                    );
                }
            }
            for choice in &choices {
                assert!(valid_pull_tag(choice.tag()));
                assert!(choice.estimated_bytes() > 0);
                assert!(mapped.contains(choice.tag()));
            }
        }

        let (source, pipeline) = entries()
            .find(|(model, pipeline)| {
                mapped_model(model, *pipeline).is_some_and(|(_, p)| p == Purpose::Chat)
            })
            .unwrap();
        assert!(mapped_model(source, None).is_none());
        assert!(mapped_model(source, Some("feature-extraction")).is_none());
        let mut model = source.clone();
        model.format = ModelFormat::Safetensors;
        assert!(mapped_model(&model, pipeline).is_none());
        model.format = ModelFormat::Gguf;
        model.capabilities.push(Capability::Tts);
        assert!(mapped_model(&model, pipeline).is_none());
        model.capabilities.clear();
        model.use_case = "Embedding".into();
        assert!(mapped_model(&model, pipeline).is_none());
        model.use_case = "Chat".into();
        model.name = "unmapped/novel-model".into();
        assert!(mapped_model(&model, pipeline).is_none());
        assert!(evaluate_entries(&cpu(), [(&model, pipeline)].into_iter()).is_err());

        model.name = "Qwen/Qwen3-0.6B".into();
        model.parameters_raw = Some(10_000_000_000);
        assert!(model.is_sanitization_demoted());
        assert!(mapped_model(&model, pipeline).is_none());
    }

    #[test]
    fn invalid_measurements_do_not_look_like_no_matches() {
        let mut system = cpu();
        system.available_ram_gb = f64::NAN;
        assert!(evaluate(&system).is_err());
        system = cpu();
        system.total_cpu_cores = 0;
        assert!(evaluate(&system).is_err());
        system = cpu();
        system.total_ram_gb = 0.0;
        assert!(evaluate(&system).is_err());
        system = cpu();
        system.gpu_available_gb = Some(f64::INFINITY);
        assert!(evaluate(&system).is_err());
    }

    #[test]
    fn speed_floor_and_positive_decimal_size_are_required() {
        assert_eq!(download_bytes(8.0, 1.25), Some(1_250_000_000));
        assert_eq!(download_bytes(7.9, 1.25), None);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
            assert_eq!(download_bytes(invalid, 1.0), None);
            assert_eq!(download_bytes(10.0, invalid), None);
        }
    }

    #[test]
    fn installed_capabilities_override_image_suggestions() {
        let images = Candidate::fixture("vision:2b", Purpose::Images);
        assert!(!images.matches_installed(false));
        assert!(images.matches_installed(true));
        let chat = Candidate::fixture("chat:1b", Purpose::Chat);
        assert!(chat.matches_installed(false));
        assert!(chat.matches_installed(true));
    }

    #[test]
    fn local_ids_only() {
        for tag in [
            "model",
            "model:latest",
            "model:2b-cloud",
            "ollama.com/model:2b",
            "org/model:2b",
            "model:3b:4b",
            "model:3b/..",
            "-model:1b",
            "model: 1b",
            "model:é1",
        ] {
            assert!(!valid_pull_tag(tag), "{tag}");
        }
    }

    #[test]
    fn rank_before_limiting_and_keep_only_the_best_alias_across_groups() {
        use Purpose::{Chat, Coding};
        let entry = |tag, purpose, perfect, score, estimated_bytes| Ranked {
            candidate: Candidate {
                estimated_bytes,
                ..Candidate::fixture(tag, purpose)
            },
            name: "model",
            perfect,
            score,
        };
        for best in ["first:1b", "another:2b"] {
            let choices = shortlist(vec![
                entry("a:1b", Chat, false, 90.0, 10),
                entry("b:1b", Chat, false, 90.0, 10),
                entry("c:1b", Chat, false, 90.0, 9),
                entry("d:1b", Chat, false, 89.0, 1),
                entry(best, Coding, false, 99.0, 5),
                entry(best, Chat, true, 75.0, 12),
                entry("code:2b", Coding, false, 85.0, 5),
            ]);
            let actual: Vec<_> = choices.iter().map(|c| (c.tag(), c.purpose())).collect();
            assert_eq!(
                actual,
                [
                    (best, Chat),
                    ("c:1b", Chat),
                    ("a:1b", Chat),
                    ("code:2b", Coding)
                ]
            );
        }
    }
}
