//! ハイパスフィルタ（Butterworth、2次の区間を縦につなぐ）。
//!
//! マイクの音には約 11.5Hz の不可聴の揺れが乗っており、これが RMS や特徴量を狂わせる。
//! 特徴量を計算する直前に、連続した音へ掛ける。履歴バッファには生の音を残す。
//!
//! - 状態を持つので、一括で渡しても細切れで渡しても出力はビット単位で一致する
//! - 途中から掛け始めると立ち上がりの過渡応答が出る（100Hz・4次なら数十 ms で収まる）。
//!   履歴バッファから遡って掛けるときは、使う区間より少し前から掛ける
//! - 係数は双一次変換（周波数のプリワープ込み）。内部の計算は f64

use serde::{Deserialize, Serialize};

/// ハイパスの設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HighPassConfig {
    /// 遮断周波数 [Hz]。0 で無効（素通し）。
    pub cutoff_hz: f32,
    /// 次数（2 の倍数）。
    pub order: usize,
}

impl Default for HighPassConfig {
    fn default() -> Self {
        Self {
            cutoff_hz: 100.0,
            order: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HighPassError {
    Invalid(String),
}

impl std::fmt::Display for HighPassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HighPassError::Invalid(m) => write!(f, "ハイパス設定が不正: {m}"),
        }
    }
}

impl std::error::Error for HighPassError {}

/// 2次の区間1つ（転置直接形 II）。
#[derive(Debug, Clone)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn highpass(cutoff_hz: f64, sample_rate: f64, q: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * cutoff_hz / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 + cos) / 2.0 / a0,
            b1: -(1.0 + cos) / a0,
            b2: (1.0 + cos) / 2.0 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn step(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    /// 周波数 f での振幅（線形）。
    fn magnitude(&self, f: f64, sample_rate: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / sample_rate;
        // H(e^jw) = (b0 + b1 z^-1 + b2 z^-2) / (1 + a1 z^-1 + a2 z^-2)
        let (c1, s1) = (w.cos(), -w.sin());
        let (c2, s2) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = self.b1 * s1 + self.b2 * s2;
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = self.a1 * s1 + self.a2 * s2;
        ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()
    }
}

/// Butterworth ハイパス。`cutoff_hz = 0` なら素通し。
#[derive(Debug, Clone)]
pub struct HighPass {
    sections: Vec<Biquad>,
    sample_rate: f64,
}

impl HighPass {
    pub fn new(cfg: &HighPassConfig, sample_rate: u32) -> Result<Self, HighPassError> {
        let fs = sample_rate as f64;
        let fc = cfg.cutoff_hz as f64;
        if !fc.is_finite() || fc < 0.0 {
            return Err(HighPassError::Invalid(format!(
                "遮断周波数が不正: {}",
                cfg.cutoff_hz
            )));
        }
        if fc == 0.0 {
            return Ok(Self {
                sections: Vec::new(),
                sample_rate: fs,
            });
        }
        if fc >= fs / 2.0 {
            return Err(HighPassError::Invalid(format!(
                "遮断周波数 {fc} Hz がナイキスト周波数 {} Hz 以上",
                fs / 2.0
            )));
        }
        if cfg.order == 0 || !cfg.order.is_multiple_of(2) {
            return Err(HighPassError::Invalid(format!(
                "次数は 2 の倍数にする: {}",
                cfg.order
            )));
        }
        let n = cfg.order;
        // Butterworth の極の配置から、各2次区間の Q を決める。
        let sections = (1..=n / 2)
            .map(|k| {
                let theta = std::f64::consts::PI * (2 * k - 1) as f64 / (2 * n) as f64;
                Biquad::highpass(fc, fs, 1.0 / (2.0 * theta.cos()))
            })
            .collect();
        Ok(Self {
            sections,
            sample_rate: fs,
        })
    }

    /// 素通しか。
    pub fn is_bypass(&self) -> bool {
        self.sections.is_empty()
    }

    /// その場で掛ける。
    pub fn process(&mut self, x: &mut [f32]) {
        if self.sections.is_empty() {
            return;
        }
        for s in x.iter_mut() {
            let mut v = *s as f64;
            for b in &mut self.sections {
                v = b.step(v);
            }
            *s = v as f32;
        }
    }

    /// `x` に掛けた結果を `out` の末尾に足す。
    pub fn process_into(&mut self, x: &[f32], out: &mut Vec<f32>) {
        let start = out.len();
        out.extend_from_slice(x);
        self.process(&mut out[start..]);
    }

    /// 状態を消す（連続しない音を新しく掛け始めるとき）。
    pub fn reset(&mut self) {
        for b in &mut self.sections {
            b.z1 = 0.0;
            b.z2 = 0.0;
        }
    }

    /// 周波数 f での利得 [dB]（理論値）。
    pub fn gain_db(&self, f: f64) -> f64 {
        let m: f64 = self
            .sections
            .iter()
            .map(|b| b.magnitude(f, self.sample_rate))
            .product();
        20.0 * m.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: u32 = 16_000;

    fn hp() -> HighPass {
        HighPass::new(&HighPassConfig::default(), FS).unwrap()
    }

    fn sine(f: f64, amp: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (amp * (2.0 * std::f64::consts::PI * f * i as f64 / FS as f64).sin()) as f32)
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// 正弦波を通し、過渡応答を捨てた後の利得 [dB] を測る。
    fn measured_gain_db(f: f64) -> f64 {
        let n = FS as usize * 4;
        let x = sine(f, 0.5, n);
        let mut y = x.clone();
        hp().process(&mut y);
        let skip = FS as usize * 2;
        20.0 * (rms(&y[skip..]) / rms(&x[skip..])).log10()
    }

    #[test]
    fn butterworth_response() {
        let h = hp();
        // 遮断周波数で -3dB、通過域は平ら、11.5Hz は大きく落ちる（4次なら 1/10 の周波数で -80dB）。
        assert!(
            (h.gain_db(100.0) + 3.0103).abs() < 0.01,
            "{}",
            h.gain_db(100.0)
        );
        assert!(h.gain_db(1000.0).abs() < 0.001);
        assert!(h.gain_db(11.5) < -70.0, "{}", h.gain_db(11.5));
        assert!((h.gain_db(10.0) + 80.0).abs() < 0.5, "{}", h.gain_db(10.0));
    }

    #[test]
    fn measured_matches_theory() {
        let h = hp();
        for f in [50.0, 100.0, 200.0, 1000.0, 4000.0] {
            let m = measured_gain_db(f);
            assert!(
                (m - h.gain_db(f)).abs() < 0.05,
                "{f} Hz: {m} vs {}",
                h.gain_db(f)
            );
        }
        assert!(measured_gain_db(11.5) < -70.0);
    }

    #[test]
    fn removes_sway_keeps_voice_band() {
        // 大きな 11.5Hz の揺れに小さな 1kHz を重ねると、通した後は 1kHz だけが残る。
        let n = FS as usize * 3;
        let sway = sine(11.5, 0.3, n);
        let tone = sine(1000.0, 0.01, n);
        let mut y: Vec<f32> = sway.iter().zip(&tone).map(|(a, b)| a + b).collect();
        hp().process(&mut y);
        let skip = FS as usize;
        let ratio_db = 20.0 * (rms(&y[skip..]) / rms(&tone[skip..])).log10();
        assert!(ratio_db.abs() < 0.1, "{ratio_db}");
    }

    #[test]
    fn dc_is_removed() {
        let mut y = vec![0.25f32; FS as usize];
        hp().process(&mut y);
        assert!(y[FS as usize / 2..].iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn impulse_decays() {
        let mut y = vec![0.0f32; FS as usize];
        y[0] = 1.0;
        hp().process(&mut y);
        assert!(y.iter().all(|v| v.is_finite()));
        assert!(y[FS as usize / 10..].iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn chunked_equals_batch() {
        let n = 16_000;
        let x: Vec<f32> = sine(11.5, 0.3, n)
            .iter()
            .zip(sine(440.0, 0.1, n))
            .map(|(a, b)| a + b)
            .collect();
        let mut batch = Vec::new();
        hp().process_into(&x, &mut batch);
        for chunk in [1, 7, 160, 1023] {
            let mut h = hp();
            let mut out = Vec::new();
            for c in x.chunks(chunk) {
                h.process_into(c, &mut out);
            }
            assert_eq!(out, batch, "chunk {chunk}");
        }
    }

    #[test]
    fn reset_restarts() {
        let x = sine(300.0, 0.2, 4000);
        let mut h = hp();
        let mut a = Vec::new();
        h.process_into(&x, &mut a);
        h.reset();
        let mut b = Vec::new();
        h.process_into(&x, &mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn bypass_and_invalid() {
        let off = HighPass::new(
            &HighPassConfig {
                cutoff_hz: 0.0,
                order: 4,
            },
            FS,
        )
        .unwrap();
        assert!(off.is_bypass());
        let mut x = sine(5.0, 0.3, 100);
        let orig = x.clone();
        let mut off = off;
        off.process(&mut x);
        assert_eq!(x, orig);
        for (c, o) in [
            (8000.0, 4),
            (100.0, 3),
            (100.0, 0),
            (-1.0, 4),
            (f32::NAN, 4),
        ] {
            assert!(
                HighPass::new(
                    &HighPassConfig {
                        cutoff_hz: c,
                        order: o
                    },
                    FS
                )
                .is_err(),
                "{c} {o}"
            );
        }
    }
}
