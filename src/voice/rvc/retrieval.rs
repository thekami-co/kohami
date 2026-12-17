use std::{fs::File, io::BufReader, path::Path};

use anyhow::{Context, Result, ensure};
use vocal_model::RetrievalIndex;

pub(super) struct Retrieval {
    index: RetrievalIndex,
    mix: f32,
    probes: Vec<(f32, usize)>,
}

impl Retrieval {
    pub(super) fn open(path: &Path, width: usize, mix: u8) -> Result<Self> {
        let file = File::open(path).context("Could not open the voice index.")?;
        let size = usize::try_from(file.metadata()?.len())?;
        let index = RetrievalIndex::from_faiss_reader(&mut BufReader::new(file), size)
            .context("Choose a matching Flat or IVF-Flat L2 voice index.")?;
        ensure!(
            !index.is_empty() && index.dimensions() == width,
            "The selected voice needs a nonempty {width}-dimensional index."
        );
        Ok(Self {
            index,
            mix: f32::from(mix) / 100.0,
            probes: Vec::new(),
        })
    }

    pub(super) fn blend(&mut self, frame: &mut [f32]) {
        let index = &self.index;
        let width = index.dimensions();
        self.probes.clear();
        self.probes.extend(
            index
                .centroids()
                .chunks_exact(width)
                .enumerate()
                .map(|(id, c)| (squared_distance(c, frame), id)),
        );
        let probes = index.nprobe();
        if probes < self.probes.len() {
            self.probes
                .select_nth_unstable_by(probes, |a, b| a.0.total_cmp(&b.0));
        }
        let mut nearest = [(f32::INFINITY, &[][..]); 8];
        for &(_, id) in &self.probes[..probes] {
            let start = index.offsets()[id] as usize * width;
            let end = index.offsets()[id + 1] as usize * width;
            for vector in index.vectors()[start..end].chunks_exact(width) {
                let distance = squared_distance(frame, vector);
                if distance < nearest[7].0 {
                    let slot = nearest.partition_point(|(d, _)| *d < distance);
                    nearest.copy_within(slot..7, slot + 1);
                    nearest[slot] = (distance, vector);
                }
            }
        }
        interpolate(frame, &nearest, self.mix);
    }
}

fn squared_distance(x: &[f32], y: &[f32]) -> f32 {
    x.iter().zip(y).map(|(x, y)| (x - y).powi(2)).sum()
}

// RVC weights neighbors by 1 / (squared L2 distance)^2. Normalize against
// the nearest first to keep exact matches finite and empty IVF lists inert.
fn interpolate(frame: &mut [f32], nearest: &[(f32, &[f32]); 8], mix: f32) {
    let best = nearest[0].0;
    if !best.is_finite() {
        return;
    }
    let weights = nearest.map(|(d, _)| if d == 0.0 { 1.0 } else { (best / d).powi(2) });
    let scale = mix / weights.iter().sum::<f32>();
    for x in frame.iter_mut() {
        *x *= 1.0 - mix;
    }
    for ((_, neighbor), weight) in nearest.iter().zip(weights) {
        for (x, y) in frame.iter_mut().zip(*neighbor) {
            *x += y * (scale * weight);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_lists_and_exact_matches_preserve_finite_features() {
        let mut frame = [1., 2.];
        let mut nearest = [(f32::INFINITY, &[][..]); 8];
        interpolate(&mut frame, &nearest, 1.);
        assert_eq!(frame, [1., 2.]);
        nearest[0] = (0., &[1., 2.]);
        nearest[1] = (4., &[1., 4.]);
        interpolate(&mut frame, &nearest, 1.);
        assert_eq!(frame, [1., 2.]);
        nearest[0] = (2., &[2., 3.]);
        interpolate(&mut frame, &nearest, 0.5);
        assert!((frame[0] - 1.4).abs() < 1e-6 && (frame[1] - 2.6).abs() < 1e-6);
    }
}
