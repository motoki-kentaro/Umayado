//! マイク取り込みと WAV 読み書き。
//! どちらの入力も `Conditioner` を通して 16kHz モノラル f32 に揃えてからコアに渡す。

pub mod alsa_capture;
pub mod capture;
pub mod conditioner;
pub mod wav;

pub use conditioner::Conditioner;
