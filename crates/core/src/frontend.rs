//! 特徴量の入口: ハイパスを掛けてからログメルを計算する。
//!
//! 履歴バッファには生の音を残し、ここで連続した音に掛ける。
//! 一括で渡しても細切れで渡しても出力はビット単位で一致する。

use crate::highpass::{HighPass, HighPassConfig, HighPassError};
use crate::mel::{ConfigError, LogMel, LogMelConfig};

#[derive(Debug)]
pub enum FrontEndError {
    HighPass(HighPassError),
    Mel(ConfigError),
}

impl std::fmt::Display for FrontEndError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrontEndError::HighPass(e) => e.fmt(f),
            FrontEndError::Mel(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for FrontEndError {}

pub struct FrontEnd {
    hp: HighPass,
    mel: LogMel,
    scratch: Vec<f32>,
}

impl FrontEnd {
    pub fn new(hp: &HighPassConfig, mel: LogMelConfig) -> Result<Self, FrontEndError> {
        let rate = mel.sample_rate;
        Ok(Self {
            hp: HighPass::new(hp, rate).map_err(FrontEndError::HighPass)?,
            mel: LogMel::new(mel).map_err(FrontEndError::Mel)?,
            scratch: Vec::new(),
        })
    }

    /// 生の音 `x` を受け取り、完成したフレームの特徴量を `out` の末尾に足す。
    pub fn push(&mut self, x: &[f32], out: &mut Vec<f32>) {
        self.scratch.clear();
        self.hp.process_into(x, &mut self.scratch);
        self.mel.push(&self.scratch, out);
    }

    pub fn mel(&self) -> &LogMel {
        &self.mel
    }

    pub fn highpass(&self) -> &HighPass {
        &self.hp
    }

    /// 状態を消す（連続しない音を新しく始めるとき）。
    pub fn reset(&mut self) {
        self.hp.reset();
        self.mel.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: usize = 16_000;

    fn sine(f: f64, amp: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (amp * (2.0 * std::f64::consts::PI * f * i as f64 / FS as f64).sin()) as f32)
            .collect()
    }

    fn feats(hp: &HighPassConfig, x: &[f32], chunk: usize) -> (Vec<f32>, usize) {
        let mut fe = FrontEnd::new(hp, LogMelConfig::default()).unwrap();
        let mut out = Vec::new();
        for c in x.chunks(chunk) {
            fe.push(c, &mut out);
        }
        (out, fe.mel().n_mels())
    }

    #[test]
    fn chunked_equals_batch() {
        let n = FS * 2;
        let x: Vec<f32> = sine(11.5, 0.3, n)
            .iter()
            .zip(sine(700.0, 0.05, n))
            .map(|(a, b)| a + b)
            .collect();
        let hp = HighPassConfig::default();
        let (batch, _) = feats(&hp, &x, n);
        for chunk in [1, 37, 160, 400, 4096] {
            assert_eq!(feats(&hp, &x, chunk).0, batch, "chunk {chunk}");
        }
    }

    #[test]
    fn sway_does_not_reach_features() {
        // 揺れあり・なしで、ハイパス後の特徴量がほぼ同じになる（ハイパスなしでは低い帯域が大きく違う）。
        let n = FS * 3;
        // 実際の録音と同じく、背景の雑音（約 -60dBFS の白色雑音。決まった乱数列）を敷く。
        let mut seed = 12345u32;
        let tone: Vec<f32> = sine(1000.0, 0.01, n)
            .into_iter()
            .map(|v| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                v + ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.0035
            })
            .collect();
        let swayed: Vec<f32> = tone
            .iter()
            .zip(sine(11.5, 0.3, n))
            .map(|(a, b)| a + b)
            .collect();
        let on = HighPassConfig::default();
        let off = HighPassConfig {
            cutoff_hz: 0.0,
            order: 4,
        };
        // 遮断周波数より十分上（中心 150Hz 以上）の帯域だけ比べる。それより下の帯域は
        // ハイパス後にほぼ空になり、対数では僅かな残りでも値が大きく振れるため。
        let centers = LogMel::new(LogMelConfig::default())
            .unwrap()
            .center_frequencies()
            .to_vec();
        let max_diff = |hp: &HighPassConfig| {
            let (a, m) = feats(hp, &tone, n);
            let (b, _) = feats(hp, &swayed, n);
            // 過渡応答を避けて 1 秒目以降のフレームだけ比べる。
            a.iter()
                .zip(&b)
                .enumerate()
                .skip(100 * m)
                .filter(|(i, _)| centers[i % m] >= 150.0)
                .map(|(_, (x, y))| (x - y).abs())
                .fold(0.0f32, f32::max)
        };
        let with_hp = max_diff(&on);
        let without = max_diff(&off);
        assert!(with_hp < 0.5, "ハイパスあり: {with_hp}");
        assert!(without > 1.0, "ハイパスなし: {without}");
    }
}
