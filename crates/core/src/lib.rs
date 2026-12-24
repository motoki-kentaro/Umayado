//! Umayado のコア。音声デバイス・ネットワーク・時計に依存しない純粋なライブラリ。

pub mod config;
pub mod dictate;
pub mod dtw;
pub mod embed;
pub mod frontend;
pub mod highpass;
pub mod history;
pub mod mel;
pub mod spsc;
pub mod utterance;
pub mod wake;

pub use config::Config;
pub use dictate::{DictationConfig, Dictator};
pub use frontend::FrontEnd;
pub use highpass::{HighPass, HighPassConfig};
pub use history::History;
pub use mel::{LogMel, LogMelConfig};
pub use utterance::{UtteranceConfig, UtteranceCutter};
pub use wake::{NameDetector, WakeConfig};
