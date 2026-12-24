//! WAV の読み書き。

use std::path::Path;

use anyhow::{Context, Result, bail};

/// 読み込んだ WAV（インターリーブ f32、-1.0〜1.0）。
pub struct WavData {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl WavData {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels as usize
    }

    pub fn duration_secs(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

pub fn read_wav(path: &Path) -> Result<WavData> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("{} を開けない", path.display()))?;
    let spec = reader.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => {
            if spec.bits_per_sample != 32 {
                bail!("{} ビット浮動小数点の WAV には未対応", spec.bits_per_sample);
            }
            reader.samples::<f32>().collect::<Result<_, _>>()?
        }
        hound::SampleFormat::Int => {
            if !(8..=32).contains(&spec.bits_per_sample) {
                bail!("{} ビット整数の WAV には未対応", spec.bits_per_sample);
            }
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()?
        }
    };
    Ok(WavData {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        samples,
    })
}

/// 16 ビット整数のモノラル WAV 書き出し。
pub struct MonoWavWriter {
    inner: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    clipped: u64,
}

impl MonoWavWriter {
    pub fn create(path: &Path, sample_rate: u32) -> Result<Self> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let inner = hound::WavWriter::create(path, spec)
            .with_context(|| format!("{} を作れない", path.display()))?;
        Ok(Self { inner, clipped: 0 })
    }

    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        for &s in samples {
            if !(-1.0..=1.0).contains(&s) {
                self.clipped += 1;
            }
            let v = (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            self.inner.write_sample(v)?;
        }
        Ok(())
    }

    /// 範囲外で切り詰めたサンプル数。
    pub fn clipped(&self) -> u64 {
        self.clipped
    }

    pub fn finalize(self) -> Result<()> {
        self.inner.finalize()?;
        Ok(())
    }
}
