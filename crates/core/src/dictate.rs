//! 書き起こし（Kanaria v1.0 の RNN-T）。切り出した一言を、漢字まじりの文字にする。
//!
//! 音 → 音量合わせ → Kaldi 形式のログメル → エンコーダー → 言葉の後押しつきのビームサーチ
//! モデルはバイト列で受け取る（ファイルの読み込みは呼び出し側。コアはファイル I/O をしない）。

use std::collections::HashMap;
use std::f32::consts::PI;

use ort::session::Session;
use ort::value::Tensor;
use realfft::RealFftPlanner;
use serde::{Deserialize, Serialize};

use crate::embed::{EmbedError, session};

const RATE: usize = 16_000;
const WINDOW: usize = 400;
const HOP: usize = 160;
const FFT: usize = 512;
const MELS: usize = 80;
/// 前後に付ける無音と、両端をなだらかにする長さ [サンプル]。モデルの公式の例と同じ。
const PAD: usize = 5120;
const FADE: usize = 160;
/// 空白、不明、文頭と文末の印。文字としては出さない。
const SPECIAL: usize = 3;
/// これより長い音は書き起こさない [秒]。
pub const MAX_S: usize = 60;

/// 書き起こしの設定。**初めは無効。**
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DictationConfig {
    pub enabled: bool,
    /// モデルの置き場所（encoder.q8.onnx、decoder.onnx、joiner.onnx、tokens.txt）。
    pub model_dir: String,
    /// 推論のスレッド数。
    pub threads: usize,
    /// 聞き取りやすくする言葉。よく言う言葉だけを書く。
    pub words: Vec<String>,
    /// 後押しの強さ（1文字あたり）。0 なら後押ししない。強くすると、言っていない言葉まで出やすくなる。
    pub boost: f32,
    /// 同時に残す候補の数。
    pub beam: usize,
    /// 確信度（0〜1）がこれより低ければ、書き起こしを捨てる。
    pub min_confidence: f32,
}

impl Default for DictationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_dir: "models/kanaria".into(),
            threads: 2,
            words: Vec::new(),
            boost: 0.7,
            beam: 4,
            min_confidence: 0.3,
        }
    }
}

/// モデルの中身。
pub struct Model<'a> {
    pub encoder: &'a [u8],
    pub decoder: &'a [u8],
    pub joiner: &'a [u8],
    pub tokens: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transcript {
    pub text: String,
    /// 1文字あたりの確信度（0〜1）。後押しの分は含まない。正しい確率ではない。
    pub confidence: f32,
}

fn err(e: impl std::fmt::Display) -> EmbedError {
    EmbedError(format!("書き起こし: {e}"))
}

/// 後押しする言葉の表（Aho–Corasick）。言葉の文字が続くごとに点を足し、途中で外れたら足した分を引く。
struct Words {
    next: Vec<HashMap<usize, usize>>,
    fail: Vec<usize>,
    depth: Vec<usize>,
    end: Vec<bool>,
    boost: f32,
}

impl Words {
    fn new(words: &[Vec<usize>], boost: f32) -> Self {
        let mut w = Self {
            next: vec![HashMap::new()],
            fail: vec![0],
            depth: vec![0],
            end: vec![false],
            boost,
        };
        for word in words {
            let mut s = 0;
            for &t in word {
                s = match w.next[s].get(&t) {
                    Some(&n) => n,
                    None => {
                        let n = w.next.len();
                        w.next[s].insert(t, n);
                        w.next.push(HashMap::new());
                        w.fail.push(0);
                        w.depth.push(w.depth[s] + 1);
                        w.end.push(false);
                        n
                    }
                };
            }
            w.end[s] = s != 0;
        }
        let mut order: Vec<usize> = (1..w.next.len()).collect();
        order.sort_by_key(|&s| w.depth[s]);
        let mut parents = vec![(0, 0); w.next.len()];
        for (s, m) in w.next.iter().enumerate() {
            for (&t, &n) in m {
                parents[n] = (s, t);
            }
        }
        for n in order {
            let (s, t) = parents[n];
            if s != 0 {
                w.fail[n] = w.find(w.fail[s], t);
            }
        }
        w
    }

    fn find(&self, mut s: usize, t: usize) -> usize {
        loop {
            if let Some(&n) = self.next[s].get(&t) {
                return n;
            }
            if s == 0 {
                return 0;
            }
            s = self.fail[s];
        }
    }

    /// (次の状態, 足す点)。言葉が最後までそろったら、点を残して初めへ戻る。
    fn step(&self, s: usize, t: usize) -> (usize, f32) {
        let n = self.find(s, t);
        let gain = self.boost * (self.depth[n] as f32 - self.depth[s] as f32);
        (if self.end[n] { 0 } else { n }, gain)
    }

    /// 途中までの言葉に足してある点。最後に引く。
    fn pending(&self, s: usize) -> f32 {
        self.boost * self.depth[s] as f32
    }
}

#[derive(Clone)]
struct Hyp {
    tokens: Vec<usize>,
    /// 音の点（対数）と、後押しの点。
    score: f32,
    bonus: f32,
    state: usize,
}

impl Hyp {
    fn context(&self) -> [i64; 2] {
        match self.tokens[..] {
            [] => [-1, 0],
            [a] => [0, a as i64],
            [.., a, b] => [a as i64, b as i64],
        }
    }
}

fn log_add(a: f32, b: f32) -> f32 {
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    if lo == f32::NEG_INFINITY {
        hi
    } else {
        hi + (lo - hi).exp().ln_1p()
    }
}

pub struct Dictator {
    encoder: Session,
    decoder: Session,
    joiner: Session,
    tokens: Vec<String>,
    words: Words,
    beam: usize,
    predicted: HashMap<[i64; 2], Vec<f32>>,
}

impl Dictator {
    /// 先に `embed::load_runtime` を呼んでおく。
    pub fn new(model: &Model, cfg: &DictationConfig) -> Result<Self, EmbedError> {
        if !(1..=16).contains(&cfg.beam) || !(0.0..=5.0).contains(&cfg.boost) {
            return Err(err("beam は 1〜16、boost は 0〜5"));
        }
        let mut tokens = Vec::new();
        for (i, l) in model.tokens.lines().enumerate() {
            let (t, n) = l.rsplit_once(' ').ok_or_else(|| err("文字の表の形"))?;
            if n.parse() != Ok(i) {
                return Err(err("文字の表の順番"));
            }
            tokens.push(t.to_string());
        }
        let ids: HashMap<&str, usize> = tokens
            .iter()
            .enumerate()
            .map(|(i, t)| (t.as_str(), i))
            .collect();
        let mut words = Vec::new();
        for w in cfg.words.iter().filter(|_| cfg.boost > 0.0) {
            let mut v = Vec::new();
            for c in w.trim().chars() {
                let id = ids.get(c.to_string().as_str());
                v.push(*id.ok_or_else(|| {
                    err(format!(
                        "words の「{w}」に、モデルが知らない文字がある: {c}"
                    ))
                })?);
            }
            words.push(v);
        }
        Ok(Self {
            encoder: session(model.encoder, cfg.threads)?,
            decoder: session(model.decoder, 1)?,
            joiner: session(model.joiner, 1)?,
            words: Words::new(&words, cfg.boost),
            beam: cfg.beam,
            tokens,
            predicted: HashMap::new(),
        })
    }

    /// 16kHz モノラルの音を書き起こす。音がないときは空。
    pub fn transcribe(&mut self, samples: &[f32]) -> Result<Transcript, EmbedError> {
        if samples.len() > MAX_S * RATE {
            return Err(err(format!("{MAX_S} 秒より長い音は書き起こせない")));
        }
        let none = Transcript {
            text: String::new(),
            confidence: 0.0,
        };
        if samples.len() < RATE / 10 {
            return Ok(none);
        }
        let Some(x) = prepare(samples) else {
            return Ok(none);
        };
        let (frames, dim) = self.encode(&fbank(&x))?;
        self.search(&frames, dim)
    }

    fn encode(&mut self, mel: &[f32]) -> Result<(Vec<f32>, usize), EmbedError> {
        let n = mel.len() / MELS;
        let x = Tensor::from_array(([1usize, n, MELS], mel.to_vec())).map_err(err)?;
        let len = Tensor::from_array(([1usize], vec![n as i64])).map_err(err)?;
        let out = self
            .encoder
            .run(ort::inputs!["x" => x, "x_lens" => len])
            .map_err(err)?;
        let (shape, data) = out[0].try_extract_tensor::<f32>().map_err(err)?;
        let (_, lens) = out[1].try_extract_tensor::<i64>().map_err(err)?;
        if shape.len() != 3 || shape[0] != 1 || lens.len() != 1 {
            return Err(err("エンコーダーの出力の形が想定と違う"));
        }
        let dim = shape[2] as usize;
        let used = lens[0].clamp(0, shape[1]) as usize;
        Ok((data[..used * dim].to_vec(), dim))
    }

    fn predict(&mut self, c: [i64; 2]) -> Result<(), EmbedError> {
        if self.predicted.contains_key(&c) {
            return Ok(());
        }
        if self.predicted.len() > 4096 {
            self.predicted.clear();
        }
        let y = Tensor::from_array(([1usize, 2], c.to_vec())).map_err(err)?;
        let out = self.decoder.run(ort::inputs!["y" => y]).map_err(err)?;
        let (_, d) = out[0].try_extract_tensor::<f32>().map_err(err)?;
        self.predicted.insert(c, d.to_vec());
        Ok(())
    }

    fn search(&mut self, frames: &[f32], dim: usize) -> Result<Transcript, EmbedError> {
        let vocab = self.tokens.len();
        let mut beam = vec![Hyp {
            tokens: Vec::new(),
            score: 0.0,
            bonus: 0.0,
            state: 0,
        }];
        for frame in frames.chunks_exact(dim) {
            let n = beam.len();
            let (mut e, mut d) = (Vec::with_capacity(n * dim), Vec::with_capacity(n * dim));
            for h in &beam {
                // 途中で表を空にしても足りなくならないよう、使う直前に写す。
                self.predict(h.context())?;
                d.extend_from_slice(&self.predicted[&h.context()]);
                e.extend_from_slice(frame);
            }
            let e = Tensor::from_array(([n, dim], e)).map_err(err)?;
            let d = Tensor::from_array(([n, dim], d)).map_err(err)?;
            let out = self
                .joiner
                .run(ort::inputs!["encoder_out" => e, "decoder_out" => d])
                .map_err(err)?;
            let (_, logit) = out[0].try_extract_tensor::<f32>().map_err(err)?;
            if logit.len() != n * vocab {
                return Err(err("文字の表とモデルの大きさが違う"));
            }
            let mut next: Vec<Hyp> = Vec::new();
            let mut seen: HashMap<Vec<usize>, usize> = HashMap::new();
            let mut add = |h: Hyp| match seen.get(&h.tokens) {
                Some(&i) => next[i].score = log_add(next[i].score, h.score),
                None => {
                    seen.insert(h.tokens.clone(), next.len());
                    next.push(h);
                }
            };
            for (h, l) in beam.iter().zip(logit.chunks_exact(vocab)) {
                let max = l.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let total = max + l.iter().map(|v| (v - max).exp()).sum::<f32>().ln();
                let mut best: Vec<usize> = (0..vocab).collect();
                let k = (self.beam + 1).min(vocab - 1);
                best.select_nth_unstable_by(k, |&a, &b| l[b].total_cmp(&l[a]).then(a.cmp(&b)));
                best.truncate(k);
                // 後押しする言葉の続きと書き出しは、上位に入っていなくても候補にする。
                for s in [h.state, 0] {
                    best.extend(self.words.next[s].keys());
                }
                best.sort_unstable();
                best.dedup();
                add(Hyp {
                    score: h.score + l[0] - total,
                    ..h.clone()
                });
                for t in best.into_iter().filter(|&t| t >= SPECIAL) {
                    let (state, gain) = self.words.step(h.state, t);
                    let mut tokens = h.tokens.clone();
                    tokens.push(t);
                    add(Hyp {
                        tokens,
                        score: h.score + l[t] - total,
                        bonus: h.bonus + gain,
                        state,
                    });
                }
            }
            next.sort_by(|a, b| {
                (b.score + b.bonus)
                    .total_cmp(&(a.score + a.bonus))
                    .then_with(|| a.tokens.cmp(&b.tokens))
            });
            next.truncate(self.beam);
            beam = next;
        }
        // 1文字あたりの点で選ぶと、声のない音からも何か言葉が出てしまう。合計の点で選ぶ。
        let value = |h: &Hyp| h.score + h.bonus - self.words.pending(h.state);
        let best = beam
            .iter()
            .max_by(|a, b| value(a).total_cmp(&value(b)))
            .ok_or_else(|| err("候補がない"))?;
        let text: String = best
            .tokens
            .iter()
            .map(|&t| self.tokens[t].as_str())
            .collect();
        let confidence = if best.tokens.is_empty() {
            0.0
        } else {
            (best.score / best.tokens.len() as f32).exp()
        };
        Ok(Transcript {
            text: text.replace('▁', " ").trim().to_string(),
            confidence,
        })
    }
}

/// 前後に無音を付け、両端をなだらかにし、いちばん大きい所を 0.95 にそろえる。音がなければ None。
fn prepare(samples: &[f32]) -> Option<Vec<f32>> {
    let mut x = samples.to_vec();
    let n = x.len();
    for i in 0..FADE {
        let g = i as f32 / FADE as f32;
        x[i] *= g;
        x[n - 1 - i] *= (i + 1) as f32 / FADE as f32;
    }
    let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    if !peak.is_finite() || peak <= f32::EPSILON {
        return None;
    }
    let mut y = vec![0.0; n + 2 * PAD];
    for (a, b) in y[PAD..].iter_mut().zip(&x) {
        *a = b * 0.95 / peak;
    }
    Some(y)
}

/// Kaldi 形式のログメル（25ms 窓、10ms ずらし、80 次元、20〜7600Hz、povey 窓、端は折り返し）。
fn fbank(x: &[f32]) -> Vec<f32> {
    let n = x.len() as i64;
    let frames = (x.len() + HOP / 2) / HOP;
    let window: Vec<f32> = (0..WINDOW)
        .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f32 / (WINDOW - 1) as f32).cos()).powf(0.85))
        .collect();
    let mel = |f: f32| 1127.0 * (1.0 + f / 700.0).ln();
    let (lo, hi) = (mel(20.0), mel(7600.0));
    let step = (hi - lo) / (MELS + 1) as f32;
    let bank: Vec<Vec<(usize, f32)>> = (0..MELS)
        .map(|b| {
            let left = lo + b as f32 * step;
            (0..FFT / 2)
                .filter_map(|k| {
                    let m = mel(k as f32 * RATE as f32 / FFT as f32);
                    let w = ((m - left) / step).min((left + 2.0 * step - m) / step);
                    (w > 0.0).then_some((k, w))
                })
                .collect()
        })
        .collect();
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT);
    let mut spec = fft.make_output_vec();
    let mut out = Vec::with_capacity(frames * MELS);
    for f in 0..frames as i64 {
        let start = f * HOP as i64 + HOP as i64 / 2 - WINDOW as i64 / 2;
        let mut buf = vec![0.0f32; FFT];
        for (i, b) in buf[..WINDOW].iter_mut().enumerate() {
            let mut k = start + i as i64;
            while k < 0 || k >= n {
                k = if k < 0 { -k - 1 } else { 2 * n - 1 - k };
            }
            *b = x[k as usize];
        }
        let mean = buf[..WINDOW].iter().sum::<f32>() / WINDOW as f32;
        buf[..WINDOW].iter_mut().for_each(|v| *v -= mean);
        for i in (1..WINDOW).rev() {
            buf[i] -= 0.97 * buf[i - 1];
        }
        buf[0] -= 0.97 * buf[0];
        for (v, w) in buf.iter_mut().zip(&window) {
            *v *= w;
        }
        fft.process(&mut buf, &mut spec).expect("長さは合っている");
        for b in &bank {
            let e: f32 = b.iter().map(|&(k, w)| w * spec[k].norm_sqr()).sum();
            out.push(e.max(f32::EPSILON).ln());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boosts_only_whole_words() {
        // 消して = 5 6 7、照明 = 8 9
        let w = Words::new(&[vec![5, 6, 7], vec![8, 9]], 1.0);
        let run = |ts: &[usize]| {
            let (mut s, mut sum) = (0, 0.0);
            for &t in ts {
                let (n, g) = w.step(s, t);
                s = n;
                sum += g;
            }
            sum - w.pending(s)
        };
        assert_eq!(run(&[5, 6, 7]), 3.0);
        assert_eq!(run(&[5, 6]), 0.0);
        assert_eq!(run(&[5, 6, 9]), 0.0);
        assert_eq!(run(&[5, 8, 9]), 2.0);
        assert_eq!(run(&[8, 9, 5, 6, 7]), 5.0);
        assert_eq!(run(&[5, 5, 6, 7]), 3.0);
    }

    #[test]
    fn silence_has_nothing_to_read() {
        assert!(prepare(&vec![0.0; 16_000]).is_none());
        let y = prepare(&vec![0.01; 16_000]).unwrap();
        assert_eq!(y.len(), 16_000 + 2 * PAD);
        assert!((y.iter().copied().fold(0.0, f32::max) - 0.95).abs() < 1e-6);
    }

    #[test]
    fn tone_lands_in_the_right_band() {
        let x: Vec<f32> = (0..16_000)
            .map(|i| (2.0 * PI * 1000.0 * i as f32 / 16_000.0).sin())
            .collect();
        let m = fbank(&x);
        assert_eq!(m.len(), 100 * MELS);
        let f = &m[50 * MELS..51 * MELS];
        let peak = (0..MELS).max_by(|&a, &b| f[a].total_cmp(&f[b])).unwrap();
        let mel = |f: f32| 1127.0 * (1.0 + f / 700.0).ln();
        let want = (mel(1000.0) - mel(20.0)) / ((mel(7600.0) - mel(20.0)) / 81.0) - 1.0;
        assert!((peak as f32 - want).abs() <= 1.0, "{peak} {want}");
    }
}
