mod checkpoint;
mod retrieval;

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use ort::{
    session::Session,
    value::{Tensor, TensorRef},
};
use rand::Rng;
use rand_distr::StandardNormal;

use self::{checkpoint::Checkpoint, retrieval::Retrieval};
use super::{CustomVoice, RvcTuning, audio, worker};

const HOP: usize = audio::RATE as usize / 100;
const CONTEXT: usize = 32;
const WINDOW: usize = 800;
const OVERLAP: usize = 4;

struct Source {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

impl Source {
    fn open(path: PathBuf, extension: &str) -> Result<Self> {
        worker::validate_path(&path, extension)?;
        let info = path
            .metadata()
            .context("A custom voice file is missing. Select your voice again.")?;
        ensure!(info.is_file(), "Choose a local voice file.");
        Ok(Self {
            path,
            size: info.len(),
            modified: info.modified()?,
        })
    }

    fn check(&self) -> Result<()> {
        let info = self
            .path
            .metadata()
            .context("A custom voice file is missing. Select your voice again.")?;
        ensure!(
            info.len() == self.size && info.modified()? == self.modified,
            "The custom voice files changed. Select the voice again."
        );
        Ok(())
    }
}

pub(super) struct Conversion {
    encoder: Session,
    pitch: Option<Session>,
    generator: Session,
    checkpoint: Checkpoint,
    semitones: i8,
    model: Source,
    retrieval: Option<(Source, Retrieval)>,
}

fn contentvec(assets: &Path) -> Result<Session> {
    let mut archive = zip::ZipArchive::new(File::open(assets.join("contentvec.zip"))?)?;
    let model = archive.by_name("model.onnx")?;
    let size = usize::try_from(model.size())?;
    ensure!(
        size <= 400_000_000,
        "ContentVec model exceeds the size limit."
    );
    let mut graph = Vec::with_capacity(size);
    model.take(size as u64 + 1).read_to_end(&mut graph)?;
    ensure!(graph.len() == size, "Invalid ContentVec model size.");
    Ok(worker::session_builder()?.commit_from_memory(&graph)?)
}

impl Conversion {
    pub(super) fn load(
        assets: &Path,
        custom: Option<(CustomVoice, RvcTuning)>,
    ) -> Result<Option<Self>> {
        let encoder = contentvec(assets)
            .context("Could not load ContentVec. Repair voice support in Settings.")?;
        let pitch_path = assets.join("rmvpe.onnx");
        let Some((voice, tuning)) = custom else {
            // Installation validates both shared graphs before publishing the receipt.
            worker::session(&pitch_path)?;
            return Ok(None);
        };
        ensure!(
            (-12..=12).contains(&tuning.pitch) && tuning.index_mix <= 100,
            "Invalid custom voice settings."
        );
        let model = Source::open(voice.model, "pth")?;
        let cache = directories::BaseDirs::new()
            .context("Could not locate the voice cache.")?
            .cache_dir()
            .join("kohami/rvc");
        let checkpoint = checkpoint::import(&model.path, &cache)?;
        let generator = worker::session(&checkpoint.path)
            .context("Could not load this RVC voice. Choose a compatible WebUI checkpoint.")?;
        let pitch = checkpoint
            .pitch
            .then(|| worker::session(&pitch_path))
            .transpose()?;
        let retrieval = if let Some(path) = voice.index.filter(|_| tuning.index_mix > 0) {
            let source = Source::open(path, "index")?;
            let index = Retrieval::open(&source.path, checkpoint.width, tuning.index_mix)?;
            Some((source, index))
        } else {
            None
        };
        Ok(Some(Self {
            encoder,
            pitch,
            generator,
            checkpoint,
            semitones: tuning.pitch,
            model,
            retrieval,
        }))
    }

    pub(super) fn convert(&mut self, samples: Vec<f32>, rate: u32) -> Result<(u32, Vec<f32>)> {
        self.model.check()?;
        if let Some((index, _)) = &self.retrieval {
            index.check()?;
        }
        let samples = audio::resample_input(samples, rate)?;
        let frames = samples.len().div_ceil(HOP);
        let out_hop = self.checkpoint.rate as usize / 100;
        let mut result = Vec::with_capacity(frames * out_hop);
        // Keep self-attention bounded for long replies. Every window includes
        // context on both sides; only its center reaches the speaker.
        let mut start = 0;
        let mut input = Vec::new();
        while start < frames {
            let end = (start + WINDOW).min(frames);
            let count = end - start + 2 * CONTEXT;
            // ContentVec's 400-sample receptive field and 320-sample stride
            // need another 80 samples to emit the last pair of 10 ms frames.
            input.clear();
            input.resize(count.div_ceil(2) * HOP * 2 + 80, 0.0);
            let from = start.saturating_sub(CONTEXT) * HOP;
            let offset = CONTEXT.saturating_sub(start) * HOP;
            let n = (samples.len() - from).min(input.len() - offset);
            input[offset..offset + n].copy_from_slice(&samples[from..from + n]);
            self.window(&input, count, &mut result)?;
            if end == frames {
                break;
            }
            start = end - OVERLAP;
        }
        ensure!(
            !result.is_empty() && result.iter().all(|s| s.is_finite()),
            "The custom voice produced invalid audio."
        );
        Ok((self.checkpoint.rate, result))
    }

    fn window(&mut self, audio: &[f32], frames: usize, result: &mut Vec<f32>) -> Result<()> {
        let width = self.checkpoint.width;
        let wave = TensorRef::from_array_view(([1, audio.len()], audio))?;
        let pitch = self
            .pitch
            .as_mut()
            .map(|model| -> Result<_> {
                let output = model.run(ort::inputs![&*wave])?;
                let (_, bins) = output[0].try_extract_tensor::<f32>()?;
                ensure!(bins.len() >= frames * 360, "Incomplete pitch estimate.");
                Ok(bins
                    .as_chunks::<360>()
                    .0
                    .iter()
                    .take(frames)
                    .map(|frame| frequency(frame, self.semitones))
                    .collect::<Vec<_>>())
            })
            .transpose()?;
        let mut units = self.encoder.run(ort::inputs![wave])?;
        let name = if width == 256 { "unit9" } else { "unit12" };
        let (_, features) = units
            .get_mut(name)
            .context("Incompatible ContentVec model.")?
            .try_extract_tensor_mut::<f32>()?;
        ensure!(
            features.len() >= frames.div_ceil(2) * width,
            "Incomplete voice features."
        );
        let mut phone = Vec::with_capacity(frames * width);
        for (i, feature) in features
            .chunks_exact_mut(width)
            .take(frames.div_ceil(2))
            .enumerate()
        {
            let first = i * 2;
            // Protect unvoiced consonants from aggressive retrieval mixing.
            if let Some((_, index)) = &mut self.retrieval {
                let original = &mut [0.0; 768][..width];
                original.copy_from_slice(feature);
                index.blend(feature);
                for t in first..frames.min(first + 2) {
                    if pitch.as_ref().is_some_and(|hz| hz[t] == 0.0) {
                        phone.extend(
                            feature
                                .iter()
                                .zip(original.iter())
                                .map(|(a, b)| a * 0.33 + b * 0.67),
                        );
                    } else {
                        phone.extend_from_slice(feature);
                    }
                }
            } else {
                phone.extend_from_slice(feature);
                if first + 1 < frames {
                    phone.extend_from_slice(feature);
                }
            }
        }
        drop(units);
        let channels = self.checkpoint.channels;
        let noise: Vec<f32> = rand::thread_rng()
            .sample_iter(StandardNormal)
            .take(channels * frames)
            .collect();
        let mut inputs = ort::inputs![
            "phone" => Tensor::from_array(([1,frames,width], phone))?,
            "phone_lengths" => Tensor::from_array(([1], vec![frames as i64]))?,
            "ds" => Tensor::from_array(([1], vec![0i64]))?,
            "rnd" => Tensor::from_array(([1,channels,frames], noise))?,
        ];
        if let Some(hz) = pitch {
            let coarse = hz.iter().copied().map(pitch_bin).collect::<Vec<_>>();
            inputs.push((
                "pitch".into(),
                Tensor::from_array(([1, frames], coarse))?.into(),
            ));
            inputs.push((
                "pitchf".into(),
                Tensor::from_array(([1, frames], hz))?.into(),
            ));
        }
        let output = self.generator.run(inputs)?;
        let (_, samples) = output[0].try_extract_tensor::<f32>()?;
        let hop = self.checkpoint.rate as usize / 100;
        let center = samples
            .get(CONTEXT * hop..(frames - CONTEXT) * hop)
            .context("Incomplete custom voice output.")?;
        let overlap = result.len().min(OVERLAP * hop);
        let begin = result.len() - overlap;
        for (i, old) in result[begin..].iter_mut().enumerate() {
            let weight = i as f32 / overlap as f32;
            *old += (center[i] - *old) * weight;
        }
        result.extend_from_slice(&center[overlap..]);
        Ok(())
    }
}

// RMVPE salience bins start at 1997.38 cents above 10 Hz, 20 cents apart.
fn frequency(frame: &[f32], semitones: i8) -> f32 {
    let (peak, confidence) = frame
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap();
    if *confidence <= 0.03 {
        return 0.0;
    }
    let start = peak.saturating_sub(4);
    let mut sum = 0.0;
    let mut weight = 0.0;
    for (i, value) in frame[start..frame.len().min(peak + 5)].iter().enumerate() {
        sum += (i + start) as f32 * value;
        weight += value;
    }
    10.0 * ((1997.38 + 20.0 * sum / weight + 100.0 * f32::from(semitones)) / 1200.0).exp2()
}

fn pitch_bin(hz: f32) -> i64 {
    let mel = |f: f32| (f / 700.0).ln_1p();
    (1.0 + 254.0 * (mel(hz) - mel(50.0)) / (mel(1100.0) - mel(50.0)))
        .clamp(1.0, 255.0)
        .round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn octave_shift_keeps_unvoiced_frames_silent_and_bins_in_range() {
        let mut bins = [0.; 360];
        assert_eq!(frequency(&bins, 12), 0.);
        bins[0] = 0.9;
        let base = frequency(&bins, 0);
        assert!((base - 31.7).abs() < 0.01);
        assert!((frequency(&bins, 12) - 2.0 * base).abs() < 0.001);
        bins[359] = 1.0;
        assert_eq!(pitch_bin(frequency(&bins, 12)), 255);
        assert_eq!(pitch_bin(0.), 1);
    }
}
