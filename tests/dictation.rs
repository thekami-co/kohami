mod common;

use std::{path::PathBuf, time::Instant};

use anyhow::Result;
use serde_json::json;

#[test]
#[ignore = "requires DICTATION_FIXTURE with the Parakeet GGUF and jfk.wav"]
fn offline_worker_transcribes_speech_after_a_short_recording() -> Result<()> {
    let dir = PathBuf::from(std::env::var_os("DICTATION_FIXTURE").unwrap());
    let wav = std::fs::read(dir.join("jfk.wav"))?;
    // The pinned 16 kHz PCM16 fixture includes a LIST chunk before its audio.
    assert_eq!(&wav[70..74], b"data");
    let cold = Instant::now();
    let mut worker = common::Worker::start("--dictation-worker", &dir)?;
    worker.request(json!({"id":1,"op":"load","bytes":0}), &[])?;
    worker.response(1, "ready")?;
    println!("input load {:?}", cold.elapsed());
    for (id, pcm) in [
        (2, &wav[78..80]),
        (3, &wav[78..590]),
        (4, &wav[78..]),
        (5, &wav[78..]),
    ] {
        let start = Instant::now();
        worker.request(
            json!({"id":id,"op":"transcribe","sample_rate":16000,"bytes":pcm.len()}),
            pcm,
        )?;
        let (reply, _) = worker.response(id, "transcript")?;
        if id < 4 {
            assert_eq!(reply["text"], "");
            assert!(reply.get("compute").is_none());
        } else {
            let compute = &reply["compute"];
            println!(
                "input {} {:?} {compute}",
                if id == 4 { "cold" } else { "warm" },
                start.elapsed()
            );
            assert_eq!(compute["stage"], "dictation");
            common::check(&compute["input"], true);
            assert!(
                reply["text"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .contains("your country can do for you")
            );
        }
    }
    worker.finish()?;
    Ok(())
}
