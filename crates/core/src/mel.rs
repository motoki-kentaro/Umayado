//! ログメル特徴量（自作のメルフィルタ。FFT だけ realfft を使う）。
//!
//! 入力は 16kHz（設定可能）モノラルの f32 サンプル（-1.0〜1.0）。
//! 入力を一括で渡しても細切れで渡しても、出力はビット単位で一致する。
//! フレーム i はサンプル [i*hop, i*hop + win) から作る（先頭の詰め物はしない）。

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};

/// ログメルの設定。初期値は 25ms 窓 / 10ms ずらし / 80 次元。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogMelConfig {
    /// 入力のサンプリングレート [Hz]。
    pub sample_rate: u32,
    /// 窓の長さ [ms]。
    pub window_ms: f32,
    /// ずらし幅 [ms]。
    pub hop_ms: f32,
    /// メル帯域の数。
    pub n_mels: usize,
    /// FFT 長。省略時は窓長以上の最小の2のべき乗。
    pub n_fft: Option<usize>,
    /// メルフィルタの下限 [Hz]。
    pub f_min: f32,
    /// メルフィルタの上限 [Hz]。省略時はナイキスト周波数。
    pub f_max: Option<f32>,
    /// プリエンファシス係数（フレームごとに適用。0 で無効）。
    pub preemphasis: f32,
    /// log を取る前の下限値（log(0) を避ける）。
    pub log_floor: f32,
}

impl Default for LogMelConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            window_ms: 25.0,
            hop_ms: 10.0,
            n_mels: 80,
            n_fft: None,
            f_min: 0.0,
            f_max: None,
            preemphasis: 0.97,
            log_floor: 1e-10,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfigError {
    Invalid(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Invalid(m) => write!(f, "ログメル設定が不正: {m}"),
        }
    }
}

impl std::error::Error for ConfigError {}

fn hz_to_mel(hz: f32) -> f32 {
    2595.0 * (1.0 + hz / 700.0).log10()
}

fn mel_to_hz(mel: f32) -> f32 {
    700.0 * (10f32.powf(mel / 2595.0) - 1.0)
}

/// 三角フィルタ1本。0 でない係数だけを持つ。
#[derive(Debug, Clone)]
struct MelFilter {
    first_bin: usize,
    weights: Vec<f32>,
}

/// ストリーミング対応のログメル抽出器。
pub struct LogMel {
    cfg: LogMelConfig,
    win_len: usize,
    hop_len: usize,
    n_fft: usize,
    window: Vec<f32>,
    filters: Vec<MelFilter>,
    centers_hz: Vec<f32>,
    fft: Arc<dyn RealToComplex<f32>>,
    fft_in: Vec<f32>,
    fft_out: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    power: Vec<f32>,
    /// まだフレームにしていないサンプル。
    pending: Vec<f32>,
    frames_emitted: u64,
}

impl LogMel {
    pub fn new(cfg: LogMelConfig) -> Result<Self, ConfigError> {
        let sr = cfg.sample_rate as f32;
        if cfg.sample_rate == 0 {
            return Err(ConfigError::Invalid("sample_rate が 0".into()));
        }
        let win_len = (sr * cfg.window_ms / 1000.0).round() as usize;
        let hop_len = (sr * cfg.hop_ms / 1000.0).round() as usize;
        if win_len < 2 || hop_len == 0 {
            return Err(ConfigError::Invalid(format!(
                "窓長 {win_len} / ずらし {hop_len} サンプルは小さすぎる"
            )));
        }
        let n_fft = cfg.n_fft.unwrap_or_else(|| win_len.next_power_of_two());
        if n_fft < win_len {
            return Err(ConfigError::Invalid(format!(
                "n_fft {n_fft} が窓長 {win_len} より短い"
            )));
        }
        let nyquist = sr / 2.0;
        let f_max = cfg.f_max.unwrap_or(nyquist);
        if !(0.0 <= cfg.f_min && cfg.f_min < f_max && f_max <= nyquist) {
            return Err(ConfigError::Invalid(format!(
                "周波数範囲 {}..{} Hz が不正（ナイキスト {} Hz）",
                cfg.f_min, f_max, nyquist
            )));
        }
        if cfg.n_mels == 0 {
            return Err(ConfigError::Invalid("n_mels が 0".into()));
        }
        if !(0.0..1.0).contains(&cfg.preemphasis) {
            return Err(ConfigError::Invalid("preemphasis は 0 以上 1 未満".into()));
        }
        if cfg.log_floor <= 0.0 {
            return Err(ConfigError::Invalid("log_floor は正の値".into()));
        }

        // 対称 Hann 窓。
        let window = (0..win_len)
            .map(|i| {
                0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (win_len - 1) as f32).cos()
            })
            .collect();

        // メル軸で等間隔な n_mels + 2 点を取り、隣り合う3点で三角フィルタを作る（HTK式）。
        let n_bins = n_fft / 2 + 1;
        let bin_hz = sr / n_fft as f32;
        let mel_lo = hz_to_mel(cfg.f_min);
        let mel_hi = hz_to_mel(f_max);
        let points_hz: Vec<f32> = (0..cfg.n_mels + 2)
            .map(|i| mel_to_hz(mel_lo + (mel_hi - mel_lo) * i as f32 / (cfg.n_mels + 1) as f32))
            .collect();
        let mut filters = Vec::with_capacity(cfg.n_mels);
        for m in 0..cfg.n_mels {
            let (left, center, right) = (points_hz[m], points_hz[m + 1], points_hz[m + 2]);
            let mut first_bin = None;
            let mut weights = Vec::new();
            for k in 0..n_bins {
                let f = k as f32 * bin_hz;
                let w = if f > left && f <= center {
                    (f - left) / (center - left)
                } else if f > center && f < right {
                    (right - f) / (right - center)
                } else {
                    0.0
                };
                if w > 0.0 {
                    first_bin.get_or_insert(k);
                    weights.push(w);
                } else if first_bin.is_some() {
                    break;
                }
            }
            let Some(first_bin) = first_bin else {
                return Err(ConfigError::Invalid(format!(
                    "メル帯域 {m}（{left:.1}..{right:.1} Hz）に FFT ビンが1つもない。\
                     n_mels を減らすか n_fft を増やす"
                )));
            };
            filters.push(MelFilter { first_bin, weights });
        }
        let centers_hz = points_hz[1..=cfg.n_mels].to_vec();

        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n_fft);
        let fft_in = fft.make_input_vec();
        let fft_out = fft.make_output_vec();
        let scratch = fft.make_scratch_vec();

        Ok(Self {
            power: vec![0.0; n_bins],
            pending: Vec::with_capacity(win_len + hop_len * 64),
            cfg,
            win_len,
            hop_len,
            n_fft,
            window,
            filters,
            centers_hz,
            fft,
            fft_in,
            fft_out,
            scratch,
            frames_emitted: 0,
        })
    }

    pub fn config(&self) -> &LogMelConfig {
        &self.cfg
    }

    pub fn n_mels(&self) -> usize {
        self.cfg.n_mels
    }

    pub fn window_len(&self) -> usize {
        self.win_len
    }

    pub fn hop_len(&self) -> usize {
        self.hop_len
    }

    pub fn n_fft(&self) -> usize {
        self.n_fft
    }

    /// 各メル帯域の中心周波数 [Hz]。
    pub fn center_frequencies(&self) -> &[f32] {
        &self.centers_hz
    }

    /// これまでに出したフレーム数。
    pub fn frames_emitted(&self) -> u64 {
        self.frames_emitted
    }

    /// `n_samples` サンプルを一括で入れたときのフレーム数。
    pub fn frame_count(&self, n_samples: usize) -> usize {
        if n_samples < self.win_len {
            0
        } else {
            (n_samples - self.win_len) / self.hop_len + 1
        }
    }

    /// 内部状態を捨てて最初からやり直す。
    pub fn reset(&mut self) {
        self.pending.clear();
        self.frames_emitted = 0;
    }

    /// サンプルを追加し、できあがったフレームを `out` の末尾に `n_mels` 個ずつ足す。
    /// 戻り値は追加したフレーム数。
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) -> usize {
        self.pending.extend_from_slice(samples);
        let mut pos = 0;
        let mut n = 0;
        while self.pending.len() - pos >= self.win_len {
            self.compute_frame(pos, out);
            pos += self.hop_len;
            n += 1;
        }
        self.pending.drain(..pos);
        self.frames_emitted += n as u64;
        n
    }

    fn compute_frame(&mut self, pos: usize, out: &mut Vec<f32>) {
        let frame = &self.pending[pos..pos + self.win_len];
        let x = &mut self.fft_in;
        x[..self.win_len].copy_from_slice(frame);
        x[self.win_len..].fill(0.0);

        // プリエンファシス（フレーム内で完結させるので、入力の区切り方に依存しない）。
        let c = self.cfg.preemphasis;
        if c != 0.0 {
            for i in (1..self.win_len).rev() {
                x[i] -= c * x[i - 1];
            }
            x[0] -= c * x[0];
        }
        for (s, w) in x.iter_mut().zip(&self.window) {
            *s *= w;
        }

        self.fft
            .process_with_scratch(x, &mut self.fft_out, &mut self.scratch)
            .expect("FFT バッファ長は生成時に揃えてある");
        for (p, c) in self.power.iter_mut().zip(&self.fft_out) {
            *p = c.norm_sqr();
        }

        let floor = self.cfg.log_floor;
        out.extend(self.filters.iter().map(|f| {
            let bins = &self.power[f.first_bin..f.first_bin + f.weights.len()];
            let e: f32 = bins.iter().zip(&f.weights).map(|(p, w)| p * w).sum();
            e.max(floor).ln()
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sr: u32, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin())
            .collect()
    }

    /// 再現性のある疑似乱数（線形合同法）。
    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((s >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
            })
            .collect()
    }

    fn argmax(v: &[f32]) -> usize {
        v.iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0
    }

    #[test]
    fn default_geometry() {
        let m = LogMel::new(LogMelConfig::default()).unwrap();
        assert_eq!(m.window_len(), 400);
        assert_eq!(m.hop_len(), 160);
        assert_eq!(m.n_fft(), 512);
        assert_eq!(m.n_mels(), 80);
        assert_eq!(m.frame_count(399), 0);
        assert_eq!(m.frame_count(400), 1);
        assert_eq!(m.frame_count(16_000), 98);
    }

    #[test]
    fn sine_peaks_in_expected_band() {
        let mut m = LogMel::new(LogMelConfig::default()).unwrap();
        let centers = m.center_frequencies().to_vec();
        for band in [20, 35, 50, 65, 78] {
            let f = centers[band];
            m.reset();
            let mut out = Vec::new();
            let n = m.push(&sine(f, 16_000, 16_000, 0.5), &mut out);
            assert!(n > 0);
            for frame in out.chunks_exact(m.n_mels()) {
                assert_eq!(argmax(frame), band, "{f:.1} Hz の正弦波");
            }
        }
    }

    #[test]
    fn sine_peak_follows_frequency_without_preemphasis() {
        // プリエンファシスなし、帯域中心でない周波数でも、最大の帯域は中心が最も近い帯域になる。
        let cfg = LogMelConfig {
            preemphasis: 0.0,
            ..Default::default()
        };
        let mut m = LogMel::new(cfg).unwrap();
        let centers = m.center_frequencies().to_vec();
        for f in [440.0f32, 1000.0, 2000.0, 3500.0, 6000.0] {
            m.reset();
            let mut out = Vec::new();
            m.push(&sine(f, 16_000, 8_000, 0.5), &mut out);
            let nearest = argmax(&centers.iter().map(|c| -(c - f).abs()).collect::<Vec<_>>());
            for frame in out.chunks_exact(m.n_mels()) {
                let got = argmax(frame);
                assert!(
                    got.abs_diff(nearest) <= 1,
                    "{f} Hz: 最大は帯域 {got}、期待は {nearest} 付近"
                );
            }
        }
    }

    #[test]
    fn chunked_input_matches_batch_bit_for_bit() {
        let signal = noise(16_000 * 3 + 123, 7);
        let mut batch = LogMel::new(LogMelConfig::default()).unwrap();
        let mut expected = Vec::new();
        let n = batch.push(&signal, &mut expected);
        assert_eq!(n, batch.frame_count(signal.len()));

        for chunk in [1usize, 7, 159, 160, 161, 400, 1023, 4096] {
            let mut m = LogMel::new(LogMelConfig::default()).unwrap();
            let mut got = Vec::new();
            for c in signal.chunks(chunk) {
                m.push(c, &mut got);
            }
            assert_eq!(m.frames_emitted() as usize, n, "chunk={chunk}");
            // 浮動小数点でも完全一致を要求する（同じ WAV なら常に同じ結果）。
            assert!(
                got.iter()
                    .zip(&expected)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "chunk={chunk} で一括処理と不一致"
            );
            assert_eq!(got.len(), expected.len());
        }
    }

    #[test]
    fn irregular_chunks_match_batch() {
        let signal = noise(20_000, 99);
        let mut batch = LogMel::new(LogMelConfig::default()).unwrap();
        let mut expected = Vec::new();
        batch.push(&signal, &mut expected);

        let mut m = LogMel::new(LogMelConfig::default()).unwrap();
        let mut got = Vec::new();
        let sizes = [0usize, 3, 500, 1, 0, 1777, 42, 9000];
        let mut off = 0;
        let mut i = 0;
        while off < signal.len() {
            let k = sizes[i % sizes.len()].min(signal.len() - off);
            m.push(&signal[off..off + k], &mut got);
            off += k;
            i += 1;
        }
        assert_eq!(got, expected);
    }

    #[test]
    fn silence_hits_floor() {
        let mut m = LogMel::new(LogMelConfig::default()).unwrap();
        let mut out = Vec::new();
        m.push(&[0.0; 800], &mut out);
        let floor = 1e-10f32.ln();
        assert!(out.iter().all(|&v| v == floor));
    }

    #[test]
    fn configurable_geometry() {
        let cfg = LogMelConfig {
            window_ms: 32.0,
            hop_ms: 20.0,
            n_mels: 40,
            ..Default::default()
        };
        let mut m = LogMel::new(cfg).unwrap();
        assert_eq!(m.window_len(), 512);
        assert_eq!(m.hop_len(), 320);
        let mut out = Vec::new();
        let n = m.push(&noise(16_000, 1), &mut out);
        assert_eq!(n, (16_000 - 512) / 320 + 1);
        assert_eq!(out.len(), n * 40);
    }

    #[test]
    fn rejects_invalid_config() {
        let bad = [
            LogMelConfig {
                n_mels: 0,
                ..Default::default()
            },
            LogMelConfig {
                f_max: Some(9000.0),
                ..Default::default()
            },
            LogMelConfig {
                n_fft: Some(256),
                ..Default::default()
            },
            // 帯域が細かすぎて空のフィルタができる。
            LogMelConfig {
                n_mels: 400,
                ..Default::default()
            },
        ];
        for cfg in bad {
            assert!(LogMel::new(cfg.clone()).is_err(), "{cfg:?}");
        }
    }
}
