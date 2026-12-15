pub mod audio;
pub mod call;
mod install;
mod speech;
pub mod worker;

pub use audio::{Dictation, Playback};
pub use call::{Call, CallEvent, CallPhase, CallStatus};
pub use install::{InstallProgress, InstallStage, Pack, Voice};
pub(crate) use speech::speech_segments;
pub use worker::CustomVoice;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
