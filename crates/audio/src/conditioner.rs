//! 入力音声を処理系の形式（16kHz モノラル f32）に揃える。
//!
//! マイク入力も WAV 入力も必ずここを通す。コアから見て同じ経路にするため。
//! 渡し方（一度に何サンプル渡すか）が変わっても、出力はビット単位で同じになる。

use anyhow::{Context, Result, bail};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};

/// リサンプラーに一度に渡す入力フレーム数。
const RESAMPLE_CHUNK: usize = 1024;

pub struct Conditioner {
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    resampler: Option<Fft<f32>>,
    /// 前回の呼び出しで余った、フレームに満たないサンプル。
    partial: Vec<f32>,
    /// リサンプラー待ちのモノラル入力。
    mono: Vec<f32>,
    /// リサンプラーの出力先（事前確保）。
    resampled: Vec<f32>,
    /// リサンプラーの遅延のうち、まだ捨てていない出力フレーム数。
    delay_left: usize,
    in_frames: u64,
    out_frames: u64,
}

impl Conditioner {
    pub fn new(in_rate: u32, channels: u16, out_rate: u32) -> Result<Self> {
        if in_rate == 0 || out_rate == 0 || channels == 0 {
            bail!("不正な入力形式: {in_rate} Hz / {channels} ch → {out_rate} Hz");
        }
        let resampler = if in_rate == out_rate {
            None
        } else {
            Some(
                Fft::<f32>::new(
                    in_rate as usize,
                    out_rate as usize,
                    RESAMPLE_CHUNK,
                    1,
                    FixedSync::Input,
                )
                .with_context(|| format!("リサンプラーを作れない: {in_rate} → {out_rate} Hz"))?,
            )
        };
        let (resampled, delay_left) = match &resampler {
            Some(r) => (vec![0.0; r.output_frames_max()], r.output_delay()),
            None => (Vec::new(), 0),
        };
        Ok(Self {
            channels: channels as usize,
            in_rate,
            out_rate,
            resampler,
            partial: Vec::with_capacity(channels as usize),
            mono: Vec::with_capacity(RESAMPLE_CHUNK * 4),
            resampled,
            delay_left,
            in_frames: 0,
            out_frames: 0,
        })
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn is_resampling(&self) -> bool {
        self.resampler.is_some()
    }

    /// 受け取った入力フレーム数。
    pub fn in_frames(&self) -> u64 {
        self.in_frames
    }

    /// 出したフレーム数。
    pub fn out_frames(&self) -> u64 {
        self.out_frames
    }

    /// インターリーブされた入力を追加し、変換済みのモノラル出力を `out` の末尾に足す。
    /// 入力はフレームの途中で切れていてもよい。
    pub fn push(&mut self, interleaved: &[f32], out: &mut Vec<f32>) -> Result<()> {
        let ch = self.channels;
        let mut rest = interleaved;

        // 前回の端数を1フレーム分に埋める。
        if !self.partial.is_empty() {
            let need = ch - self.partial.len();
            let take = need.min(rest.len());
            self.partial.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.partial.len() == ch {
                let s = self.partial.iter().sum::<f32>() / ch as f32;
                self.partial.clear();
                self.accept_mono(&[s], out)?;
            }
        }

        let whole = rest.len() / ch * ch;
        let (frames, tail) = rest.split_at(whole);
        if ch == 1 {
            self.accept_mono(frames, out)?;
        } else {
            let start = self.mono.len();
            self.mono.extend(
                frames
                    .chunks_exact(ch)
                    .map(|f| f.iter().sum::<f32>() / ch as f32),
            );
            self.in_frames += (self.mono.len() - start) as u64;
            self.drain_resampler(out, false)?;
        }
        self.partial.extend_from_slice(tail);
        Ok(())
    }

    /// 入力の終わり。リサンプラーに残った分を吐き出し、
    /// 総出力が「入力長 × レート比」（四捨五入）ちょうどになるよう揃える。
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        self.partial.clear();
        if self.resampler.is_none() {
            return Ok(());
        }
        self.drain_resampler(out, true)
    }

    fn accept_mono(&mut self, mono: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.in_frames += mono.len() as u64;
        if self.resampler.is_none() {
            out.extend_from_slice(mono);
            self.out_frames += mono.len() as u64;
            return Ok(());
        }
        self.mono.extend_from_slice(mono);
        self.drain_resampler(out, false)
    }

    fn target_out_frames(&self) -> u64 {
        // 四捨五入した in_frames * out_rate / in_rate。
        (self.in_frames * self.out_rate as u64 * 2 + self.in_rate as u64)
            / (self.in_rate as u64 * 2)
    }

    fn drain_resampler(&mut self, out: &mut Vec<f32>, flush: bool) -> Result<()> {
        let target = if flush {
            self.target_out_frames()
        } else {
            u64::MAX
        };
        let Some(r) = self.resampler.as_mut() else {
            out.extend_from_slice(&self.mono);
            self.out_frames += self.mono.len() as u64;
            self.mono.clear();
            return Ok(());
        };
        let mut pos = 0;
        loop {
            let need = r.input_frames_next();
            let avail = self.mono.len() - pos;
            if avail < need && !(flush && self.out_frames < target) {
                break;
            }
            let take = avail.min(need);
            let indexing = Indexing {
                partial_len: (take < need).then_some(take),
                ..Default::default()
            };
            // partial_len を使うとき、入力バッファは take フレームあればよい。
            let input = InterleavedSlice::new(&self.mono[pos..pos + take], 1, take)
                .context("リサンプラー入力の大きさが不正")?;
            let out_cap = self.resampled.len();
            let mut output = InterleavedSlice::new_mut(&mut self.resampled, 1, out_cap)
                .context("リサンプラー出力の大きさが不正")?;
            let (_, produced) = r
                .process_into_buffer(&input, &mut output, Some(&indexing))
                .context("リサンプル失敗")?;
            pos += take;

            let mut chunk = &self.resampled[..produced];
            let skip = self.delay_left.min(chunk.len());
            self.delay_left -= skip;
            chunk = &chunk[skip..];
            let room = (target - self.out_frames).min(chunk.len() as u64) as usize;
            out.extend_from_slice(&chunk[..room]);
            self.out_frames += room as u64;
        }
        self.mono.drain(..pos);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sr: u32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin())
            .collect()
    }

    fn run(c: &mut Conditioner, input: &[f32], chunk: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for part in input.chunks(chunk) {
            c.push(part, &mut out).unwrap();
        }
        c.finish(&mut out).unwrap();
        out
    }

    #[test]
    fn passthrough_at_target_rate() {
        let input = sine(440.0, 16_000, 1000);
        let mut c = Conditioner::new(16_000, 1, 16_000).unwrap();
        assert!(!c.is_resampling());
        assert_eq!(run(&mut c, &input, 77), input);
    }

    #[test]
    fn stereo_downmix_averages_channels() {
        let mut c = Conditioner::new(16_000, 2, 16_000).unwrap();
        let input = [1.0, 0.0, 0.5, 0.5, -1.0, 0.0];
        // フレームの途中で切って渡す。
        let mut out = Vec::new();
        c.push(&input[..3], &mut out).unwrap();
        c.push(&input[3..], &mut out).unwrap();
        assert_eq!(out, vec![0.5, 0.5, -0.5]);
    }

    #[test]
    fn resampled_length_is_exact() {
        for (rate, n) in [
            (48_000u32, 48_000usize),
            (48_000, 12_345),
            (44_100, 44_100),
            (44_100, 777),
        ] {
            let mut c = Conditioner::new(rate, 1, 16_000).unwrap();
            let out = run(&mut c, &vec![0.0; n], 500);
            let expected = ((n as u64 * 16_000 * 2 + rate as u64) / (rate as u64 * 2)) as usize;
            assert_eq!(out.len(), expected, "{rate} Hz, {n} フレーム");
        }
    }

    #[test]
    fn resampled_sine_is_aligned_with_ideal() {
        // 遅延の切り捨てが正しければ、48kHz の正弦波を変換した結果は
        // 16kHz で直接作った正弦波と時間軸が揃う。
        let input = sine(1000.0, 48_000, 48_000);
        let ideal = sine(1000.0, 16_000, 16_000);
        let mut c = Conditioner::new(48_000, 1, 16_000).unwrap();
        let out = run(&mut c, &input, 480);
        assert_eq!(out.len(), ideal.len());
        // 両端は過渡応答があるので除く。
        let max_err = out[1000..15_000]
            .iter()
            .zip(&ideal[1000..15_000])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_err < 0.01, "最大誤差 {max_err}");
    }

    #[test]
    fn output_does_not_depend_on_chunking() {
        let mut input = sine(700.0, 48_000, 30_001);
        // ステレオにする（左右で違う信号）。
        input = input
            .iter()
            .enumerate()
            .flat_map(|(i, &s)| [s, (i as f32 * 0.001).sin() * 0.1])
            .collect();
        let mut c = Conditioner::new(48_000, 2, 16_000).unwrap();
        let reference = run(&mut c, &input, input.len());
        for chunk in [1usize, 3, 480, 1024, 2047, 9999] {
            let mut c = Conditioner::new(48_000, 2, 16_000).unwrap();
            let got = run(&mut c, &input, chunk);
            assert!(
                got.len() == reference.len()
                    && got
                        .iter()
                        .zip(&reference)
                        .all(|(a, b)| a.to_bits() == b.to_bits()),
                "chunk={chunk} で出力が変わった"
            );
        }
    }
}
