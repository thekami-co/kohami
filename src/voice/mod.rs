pub mod audio;
pub(crate) mod benchmark;
pub mod call;
mod compute;
pub(crate) mod dictation;
mod install;
pub(crate) mod library;
mod rvc;
mod speech;
mod supertonic;
pub mod worker;

pub use audio::{Dictation, Playback};
pub use call::{Call, CallEvent, CallPhase, CallStatus};
pub(crate) use compute::{Compute, ComputeStatus};
pub use install::{InstallProgress, InstallStage, Pack, Voice};
pub(crate) use speech::speech_segments;
pub use worker::CustomVoice;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct RvcTuning {
    pub pitch: i8,
    pub index_mix: u8,
}

impl Default for RvcTuning {
    fn default() -> Self {
        Self {
            pitch: 6,
            index_mix: 90,
        }
    }
}
