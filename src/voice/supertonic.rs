use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use supertonic3_tts::{
    DEFAULT_SILENCE_DURATION, DEFAULT_VOICE_QUALITY,
    helper::{LANG_AGNOSTIC, Style, TextToSpeech, UnicodeProcessor, load_cfgs, max_chunk_length},
};

use super::compute::{Inference, Sessions};

pub(super) struct Supertonic {
    tts: TextToSpeech,
    style: Style,
}

impl Supertonic {
    pub(super) fn load(models: &Path, sessions: &mut Sessions) -> Result<Self> {
        let onnx = models.join("onnx");
        let voice = fs::read(models.join("voice_styles/F1.json"))
            .context("Could not read the Supertonic F1 voice.")?;
        let style = Style::from_voice_style_data(&serde_json::from_slice(&voice)?)?;
        let tts = TextToSpeech::new(
            load_cfgs(&onnx)?,
            UnicodeProcessor::new(onnx.join("unicode_indexer.json"))?,
            sessions.file(&onnx.join("duration_predictor.onnx"))?,
            sessions.file(&onnx.join("text_encoder.onnx"))?,
            sessions.file(&onnx.join("vector_estimator.onnx"))?,
            sessions.file(&onnx.join("vocoder.onnx"))?,
        );
        Ok(Self { tts, style })
    }

    pub(super) fn speak(&mut self, text: &str) -> Result<(u32, Vec<f32>)> {
        // Match Supertonic 3's multilingual SDK defaults rather than forcing English.
        const SPEED: f32 = 1.05;
        let rate = u32::try_from(self.tts.sample_rate)?;
        let mut remaining = text.trim();
        let mut samples = Vec::new();
        while !remaining.is_empty() {
            let (chunk, rest) = split_chunk(remaining);
            let (audio, _) = self
                .tts
                .infer_single(
                    chunk,
                    LANG_AGNOSTIC,
                    &self.style,
                    DEFAULT_VOICE_QUALITY,
                    SPEED,
                    None,
                )
                .context(Inference("Supertonic inference failed."))?;
            ensure!(
                !audio.is_empty(),
                Inference("Supertonic produced no audio.")
            );
            if samples.is_empty() {
                samples = audio;
            } else {
                let pause = (rate as f32 * DEFAULT_SILENCE_DURATION) as usize;
                samples.reserve(pause + audio.len());
                samples.resize(samples.len() + pause, 0.0);
                samples.extend_from_slice(&audio);
            }
            remaining = rest.trim_start();
        }
        ensure!(!samples.is_empty(), "No text to speak.");
        for sample in &mut samples {
            ensure!(
                sample.is_finite(),
                Inference("Supertonic produced invalid audio.")
            );
            *sample = sample.clamp(-1.0, 1.0);
        }
        Ok((rate, samples))
    }
}

// Speech requests are already sentence segments. Bound even a single oversized word,
// counting Unicode characters as the model does rather than splitting by UTF-8 bytes.
fn split_chunk(text: &str) -> (&str, &str) {
    let Some((limit, next)) = text.char_indices().nth(max_chunk_length(LANG_AGNOSTIC)) else {
        return (text, "");
    };
    let end = if next.is_whitespace() {
        limit
    } else {
        text[..limit].rfind(char::is_whitespace).unwrap_or(limit)
    };
    text.split_at(end)
}

#[cfg(test)]
mod tests {
    use super::split_chunk;

    #[test]
    fn long_word_after_a_comma_stays_in_order_and_splits_at_a_character() {
        let word = format!("{}éclair", "a".repeat(299));
        let sentence = format!("First, {word}");
        let (first, rest) = split_chunk(&sentence);
        assert_eq!(first, "First,");
        let (head, tail) = split_chunk(rest.trim_start());
        assert!(head.ends_with('é'));
        assert_eq!(tail, "clair");
        assert_eq!(format!("{head}{tail}"), word);
    }
}
