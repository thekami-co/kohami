use serde::Serialize;

use super::PHRASE;

// Compare energy across normalized time, not individual samples: both TTS and
// RVC deliberately draw fresh noise. Never serialize audio or the envelope.
const BINS: usize = 64;

#[derive(Serialize)]
pub(super) struct Signal {
    sample_rate_hz: u32,
    pub duration_ms: f64,
    rms_dbfs: Option<f64>,
    clipped_samples: usize,
    #[serde(skip)]
    envelope: [f64; BINS],
}

#[derive(Serialize)]
pub(super) struct Consistency {
    same_sample_rate: bool,
    duration_delta_ms: f64,
    rms_delta_db: Option<f64>,
    energy_envelope_cosine: Option<f64>,
}

impl Signal {
    pub(super) fn measure(rate: u32, pcm: &[u8]) -> Self {
        let samples = pcm.as_chunks::<2>().0;
        let mut envelope = [0.0; BINS];
        let mut energy = 0.0;
        let mut clipped_samples = 0;
        for (i, bytes) in samples.iter().enumerate() {
            let sample = i16::from_le_bytes(*bytes);
            if matches!(sample, i16::MIN | i16::MAX) {
                clipped_samples += 1;
            }
            let power = f64::from(sample).powi(2);
            energy += power;
            envelope[i * BINS / samples.len()] += power;
        }
        let rms_dbfs = (energy > 0.0).then(|| {
            for bin in &mut envelope {
                *bin = (*bin / energy).sqrt();
            }
            10.0 * (energy / samples.len() as f64 / 32768.0_f64.powi(2)).log10()
        });
        Self {
            sample_rate_hz: rate,
            duration_ms: samples.len() as f64 * 1000.0 / f64::from(rate),
            rms_dbfs,
            clipped_samples,
            envelope,
        }
    }

    pub(super) fn compare(&self, warm: &Self) -> Consistency {
        let levels = self.rms_dbfs.zip(warm.rms_dbfs);
        Consistency {
            same_sample_rate: self.sample_rate_hz == warm.sample_rate_hz,
            duration_delta_ms: warm.duration_ms - self.duration_ms,
            rms_delta_db: levels.map(|(a, b)| b - a),
            energy_envelope_cosine: levels.map(|_| {
                self.envelope
                    .iter()
                    .zip(&warm.envelope)
                    .map(|(a, b)| a * b)
                    .sum::<f64>()
                    .min(1.0)
            }),
        }
    }
}

pub(super) fn matches_phrase(transcript: &str) -> bool {
    fn words(s: &str) -> impl Iterator<Item = &str> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| if w == "7" { "seven" } else { w })
    }
    let mut actual = words(transcript);
    words(PHRASE).all(|w| actual.next().is_some_and(|a| a.eq_ignore_ascii_case(w)))
        && actual.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_silence_clipping_and_gain_from_timing_changes() {
        let signal = |a: i16, b: i16| {
            let bytes: Vec<_> = [a, b].into_iter().flat_map(i16::to_le_bytes).collect();
            Signal::measure(16_000, &bytes)
        };
        let base = signal(100, 0);
        let louder = base.compare(&signal(200, 0));
        assert_eq!(louder.energy_envelope_cosine, Some(1.0));
        assert!((louder.rms_delta_db.unwrap() - 6.02).abs() < 0.01);
        assert_eq!(
            base.compare(&signal(0, 100)).energy_envelope_cosine,
            Some(0.0)
        );
        assert_eq!(base.compare(&signal(0, 0)).energy_envelope_cosine, None);
        assert_eq!(signal(i16::MIN, i16::MAX).clipped_samples, 2);
    }

    #[test]
    fn dictation_ignores_case_and_punctuation_but_not_lost_words() {
        assert!(matches_phrase(&PHRASE.to_uppercase().replace('.', "!")));
        assert!(!matches_phrase(&PHRASE.replace("bridge", "")));
        assert!(matches_phrase(&PHRASE.replace("seven", "7")));
        assert!(!matches_phrase(&format!("{PHRASE} Again.")));
    }
}
