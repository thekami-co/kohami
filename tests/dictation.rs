use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

use anyhow::Result;
use serde_json::{Value, json};

// The manual smoke workflow supplies the pinned model and public speech sample.
#[test]
#[ignore = "requires DICTATION_FIXTURE with the Parakeet GGUF and jfk.wav"]
fn offline_worker_transcribes_speech_after_a_short_recording() -> Result<()> {
    let dir = std::path::PathBuf::from(std::env::var_os("DICTATION_FIXTURE").unwrap());
    let wav = std::fs::read(dir.join("jfk.wav"))?;
    // The pinned 16 kHz PCM16 fixture includes a LIST chunk before its audio.
    assert_eq!(&wav[70..74], b"data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_kohami"))
        .arg("--dictation-worker")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    for (id, pcm) in [(1, &[][..]), (2, &wav[78..80]), (3, &wav[78..])] {
        let request = if id == 1 {
            json!({"id": id, "op": "load", "bytes": 0})
        } else {
            json!({"id": id, "op": "transcribe", "sample_rate": 16000, "bytes": pcm.len()})
        };
        let bytes = serde_json::to_vec(&request)?;
        input.write_all(&(bytes.len() as u32).to_le_bytes())?;
        input.write_all(&bytes)?;
        input.write_all(pcm)?;
        let mut len = [0; 4];
        output.read_exact(&mut len)?;
        let reply: Value =
            serde_json::from_reader((&mut output).take(u32::from_le_bytes(len).into()))?;
        assert_eq!(reply["id"], id);
        assert_eq!(reply["bytes"], 0);
        assert_eq!(
            reply["op"],
            if id == 1 { "ready" } else { "transcript" },
            "{reply}"
        );
        if id == 2 {
            assert_eq!(reply["text"], "");
        } else if id == 3 {
            let text = reply["text"].as_str().unwrap();
            println!("{text}");
            assert!(text.to_lowercase().contains("your country can do for you"));
        }
    }
    drop(input);
    assert!(child.wait()?.success());
    Ok(())
}
