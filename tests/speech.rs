mod common;

use std::{env, path::PathBuf, time::Instant};

use anyhow::Result;
use serde_json::json;

const SHORT: &str = "Testing local voice.";
const LONG: &str = "When the train reaches the last station by the river, walk slowly across the old wooden bridge, turn left at the bakery, and follow the winding path through the trees until you see the red house with a little garden at the top of the hill.";

#[test]
#[ignore = "requires SPEECH_FIXTURE, RVC_FIXTURE and RVC_MODEL"]
fn local_voice_and_custom_voice() -> Result<()> {
    let models = PathBuf::from(env::var_os("SPEECH_FIXTURE").unwrap());
    let assets = PathBuf::from(env::var_os("RVC_FIXTURE").unwrap());
    let model = PathBuf::from(env::var_os("RVC_MODEL").unwrap());
    let rate = env::var("RVC_RATE").map_or(Ok(48000), |s| s.parse::<usize>())?;
    for custom in [false, true] {
        let (stage, config, rate) = if custom {
            (
                "rvc",
                json!({"backend":"rvc", "models":models, "assets":assets,
                "custom":[{"model":model,"index":null},{"pitch":6,"index_mix":90}]}),
                rate,
            )
        } else {
            (
                "output",
                json!({"backend":"supertonic", "models":models}),
                44100,
            )
        };
        let cold = Instant::now();
        let mut worker = common::Worker::start("--speech-worker", &models)?;
        worker.request(
            json!({"op":"load", "bytes":0, "id":1, "config":config}),
            &[],
        )?;
        worker.response(1, "ready")?;
        println!("{stage} load {:?}", cold.elapsed());
        for (id, kind, text) in [(2, "cold", SHORT), (3, "warm", SHORT), (4, "long", LONG)] {
            let start = Instant::now();
            worker.request(json!({"op":"speak", "id":id, "text":text, "bytes":0}), &[])?;
            let (audio, pcm) = worker.response(id, "audio")?;
            let elapsed = start.elapsed();
            assert_eq!(audio["sample_rate"], rate);
            if text == LONG {
                assert!(pcm.len() / 2 > rate * 8, "must span RVC windows");
            }
            let samples = pcm.as_chunks::<2>().0;
            assert!(
                samples
                    .iter()
                    .any(|b| i16::from_le_bytes(*b).unsigned_abs() > 100)
            );
            let (done, _) = worker.response(id, "done")?;
            let report = &done["compute"];
            println!("{stage} {kind} {elapsed:?} {report}");
            assert_eq!(report["stage"], "speech");
            common::check(&report["output"], false);
            assert_eq!(report.get("rvc").is_some(), custom);
            if custom {
                common::check(&report["rvc"], false);
            }
        }
        let logs = worker.finish()?;
        if env::var("EXPECT_VOICE").as_deref() == Ok("gpu") {
            let require = |graph: &str| {
                let prefix = format!("stage={graph} ");
                assert!(
                    logs.lines().any(|line| line.starts_with(&prefix)
                        && line.contains("reason=assigned ")
                        && line.split_whitespace().any(|field| field
                            .strip_prefix("heavy=")
                            .and_then(|n| n.parse::<usize>().ok())
                            .is_some_and(|n| n > 0))),
                    "no heavy GPU work on {graph}"
                );
            };
            require("estimator");
            require("vocoder");
            if custom {
                require("contentvec");
                require("conditioning");
                require("generator");
                if logs.contains("stage=pitch ") {
                    require("pitch");
                }
            }
        }
    }
    Ok(())
}
