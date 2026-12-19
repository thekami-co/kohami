use std::{
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;

use super::{
    graphics::Probe,
    memory::{Memory, Usage},
};
use crate::voice::worker::Worker;

const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 60);

#[derive(Serialize)]
pub(super) struct Frames {
    samples: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    over_60hz_budget: usize,
    p95_vs_idle_ms: Option<f64>,
}

fn summarize(mut times: Vec<Duration>, idle: Option<&Frames>) -> Option<Frames> {
    if times.is_empty() {
        return None;
    }
    times.sort_unstable();
    let samples = times.len();
    let percentile = |p: usize| times[(samples * p).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    let p95_ms = percentile(95);
    Some(Frames {
        samples,
        p50_ms: percentile(50),
        p95_ms,
        max_ms: percentile(100),
        over_60hz_budget: samples - times.partition_point(|&time| time <= PERIOD),
        p95_vs_idle_ms: idle.map(|baseline| p95_ms - baseline.p95_ms),
    })
}

#[derive(Serialize)]
pub(super) struct Metrics {
    pub elapsed_ms: f64,
    frames: Option<Frames>,
    peak_worker_gpu_memory: Option<Usage>,
}

pub(super) struct Monitor {
    probe: Option<Probe>,
    pub idle: Option<Frames>,
}

impl Monitor {
    pub(super) fn new(mut probe: Option<Probe>) -> Self {
        let idle = probe.as_mut().and_then(|gpu| {
            let mut times = Vec::with_capacity(30);
            for _ in 0..30 {
                let time = gpu.frame().ok()?;
                times.push(time);
                thread::sleep(PERIOD.saturating_sub(time));
            }
            summarize(times, None)
        });
        if idle.is_none() {
            probe = None;
        }
        Self { probe, idle }
    }

    // Run inference on a separate thread. Joining a slow GPU submission must
    // not inflate the reported inference latency, even on the last frame.
    pub(super) fn during<T: Send>(
        &mut self,
        worker: &Worker,
        work: impl FnOnce() -> T + Send,
    ) -> (T, Metrics) {
        let pid = worker.pid();
        let mut memory = Memory::new(pid);
        let mut peak = memory.sample();
        let mut last_sample = Instant::now();
        let mut times = Vec::new();
        let (value, elapsed) = thread::scope(|scope| {
            let task = scope.spawn(move || {
                let start = Instant::now();
                (work(), start.elapsed())
            });
            while !task.is_finished() {
                let tick = Instant::now();
                if let Some(gpu) = &mut self.probe {
                    match gpu.frame() {
                        Ok(time) => times.push(time),
                        Err(_) => {
                            self.probe = None;
                            times.clear();
                        }
                    }
                }
                if last_sample.elapsed() >= Duration::from_millis(100) {
                    accumulate(&mut peak, memory.sample());
                    last_sample = Instant::now();
                }
                thread::sleep(PERIOD.saturating_sub(tick.elapsed()));
            }
            task.join().expect("voice benchmark thread panicked")
        });
        if pid == worker.pid() {
            accumulate(&mut peak, memory.sample());
        } else {
            // A crashed GPU worker was replaced by a CPU worker mid-request.
            peak = None;
        }
        let metrics = Metrics {
            elapsed_ms: elapsed.as_secs_f64() * 1000.0,
            frames: summarize(times, self.idle.as_ref()),
            peak_worker_gpu_memory: peak,
        };
        (value, metrics)
    }
}

fn accumulate(peak: &mut Option<Usage>, sample: Option<Usage>) {
    if let Some(sample) = sample {
        let usage = peak.get_or_insert(sample);
        usage.dedicated_bytes = usage.dedicated_bytes.max(sample.dedicated_bytes);
        usage.shared_bytes = usage.shared_bytes.max(sample.shared_bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_retain_outliers_and_count_deadline_misses() {
        let idle = summarize(vec![Duration::from_millis(1)], None);
        let mut samples = vec![Duration::from_millis(2); 19];
        samples.insert(0, Duration::from_millis(70));
        let stats = summarize(samples, idle.as_ref()).unwrap();
        assert_eq!(stats.p95_vs_idle_ms, Some(1.0));
        assert_eq!(stats.over_60hz_budget, 1);
        assert_eq!(stats.max_ms, 70.0);
        assert!(summarize(Vec::new(), None).is_none());
    }
}
