//! 名前検出: 埋め込み＋DTW で、登録した「呼びかけ＋名前」と比べる。
//!
//! local-wake 0.1.2 の listen() と同じ判定を、ストリームで行う:
//! - 2 秒のバッファを 0.25 秒ずつずらし、ずらすたびに埋め込みを計算して各参照と DTW で比べる
//! - 参照との最小距離がしきい値未満なら検出。検出したらバッファを 0 で埋める（同じ声で続けて検出しない）
//! - バッファと参照は、それぞれ音量を正規化してから埋め込む（RMS を -25dBFS に、増幅は最大 +30dB）
//!
//! 入力はハイパス後の連続した音（16kHz）。時刻は入力の先頭からのサンプル数で表す（コアは時計を持たない）。
//! しきい値（検出）と候補のしきい値の間の距離は「候補」として、連続する区間ごとに 1 件にまとめて返す。

use serde::{Deserialize, Serialize};

use crate::dtw::{Features, dtw_cosine_normalized};
use crate::embed::{EmbedError, Embedder, MIN_SAMPLES};

/// 窓と登録音の比べ方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    /// バッファ全体と登録音（末尾の余白つき）を比べる。
    #[default]
    Full,
    /// バッファの末尾から、登録音と同じ長さだけを比べる。登録音は末尾の余白（0.2 秒）を除いておく。
    /// 言い終わりを待たずに決まり、すぐ後に命令が続いても名前を見つけられる。
    RefLen,
}

/// 名前検出の設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WakeConfig {
    /// 埋め込みモデル（ONNX）のパス。Umayado には同梱しない（配布条件を確認できていないため）。
    pub model_path: String,
    /// モデルの SHA-256（16 進）。違うファイルなら起動しない。空なら確かめない。
    pub model_sha256: String,
    /// ONNX Runtime（libonnxruntime.so）のパス。
    pub runtime_path: String,
    /// その SHA-256。空なら、確かめてある公式 1.28.3 のものだけを受け付ける。
    pub runtime_sha256: String,
    /// 距離がこれ未満なら検出。
    pub threshold: f64,
    /// 距離がこれ未満（検出を除く）なら「候補」として残す。
    pub candidate_threshold: f64,
    /// バッファの長さ [秒]。
    pub buffer_s: f32,
    /// ずらし幅 [秒]。
    pub slide_s: f32,
    /// バッファと参照の音量を正規化するか。
    pub normalize: bool,
    /// 正規化後の RMS [dBFS]。
    pub norm_target_dbfs: f32,
    /// 正規化の増幅の上限 [dB]（無音を持ち上げすぎないため）。
    pub norm_max_gain_db: f32,
    /// 推論のスレッド数。
    pub intra_threads: usize,
    /// 窓と登録音の比べ方。
    pub match_mode: MatchMode,
    /// 登録ごとに calibrate で決めたしきい値を使う（threshold は使わない）。
    pub use_calibrated: bool,
    /// calibrate が決めるしきい値の上限。ふだんの音が静かすぎると、最小距離だけでは緩くなりすぎるため。
    pub max_threshold: f64,
    /// 慣らしが終わるまで使う、仮のしきい値（厳しめ）。
    pub provisional_threshold: f64,
}

impl Default for WakeConfig {
    fn default() -> Self {
        Self {
            model_path: "models/speech-embedding.onnx".into(),
            model_sha256: String::new(),
            runtime_path: "lib/libonnxruntime.so".into(),
            runtime_sha256: String::new(),
            threshold: 0.083,
            candidate_threshold: 0.103,
            buffer_s: 2.0,
            slide_s: 0.25,
            normalize: true,
            norm_target_dbfs: -25.0,
            norm_max_gain_db: 30.0,
            intra_threads: 1,
            match_mode: MatchMode::Full,
            use_calibrated: false,
            max_threshold: 0.093,
            provisional_threshold: 0.070,
        }
    }
}

#[derive(Debug)]
pub enum WakeError {
    Config(String),
    Embed(EmbedError),
}

impl std::fmt::Display for WakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WakeError::Config(m) => write!(f, "名前検出の設定が不正: {m}"),
            WakeError::Embed(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for WakeError {}

impl From<EmbedError> for WakeError {
    fn from(e: EmbedError) -> Self {
        WakeError::Embed(e)
    }
}

/// 音量の正規化（local-wake の実験と同じ）。RMS が 0 なら何もしない。
pub fn normalize(x: &mut [f32], target_dbfs: f32, max_gain_db: f32) {
    if x.is_empty() {
        return;
    }
    let r = (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt();
    if r <= 0.0 {
        return;
    }
    let target = 10f64.powf(target_dbfs as f64 / 20.0);
    let max_gain = 10f64.powf(max_gain_db as f64 / 20.0);
    let g = (target / r).min(max_gain);
    for v in x.iter_mut() {
        *v = (*v as f64 * g) as f32;
    }
}

/// 登録用のテイク（ハイパス後の連続した音）から、呼びかけの区間を選ぶ。
///
/// 声 = 10ms ごとの RMS が背景（20 パーセンタイル）より 10dB 以上大きいフレーム。
/// 0.2 秒以下の切れ目はつなぎ、音のエネルギー（パワーの合計）がいちばん大きい区間を、
/// 前 0.15 秒・後 0.2 秒の余白つきで返す（サンプル位置）。
/// 長さで選ぶと、短い名前のとき、声のあとに続く小さな物音のほうを選んでしまうことがある。
pub fn crop_reference(x: &[f32], sample_rate: u32) -> Option<(usize, usize)> {
    crop_reference_checked(x, sample_rate).map(|c| (c.start, c.end))
}

/// 登録音の末尾に付ける余白 [秒]。
pub const REF_TAIL_S: f64 = 0.2;

/// 切り出した区間（サンプル位置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub start: usize,
    pub end: usize,
    /// すぐ近くに同じくらい大きな区間がもう 1 つある。「おーい」のあとに間が空いて、
    /// 名前だけが切り出された疑いがあるので、登録には使わない。
    pub split: bool,
}

/// crop_reference と同じ区間に、切り出しに失敗した疑いを付けて返す。
/// 疑い: 選んだ区間から 0.7 秒以内に、エネルギーの差が 10dB 以内の別の区間がある。
pub fn crop_reference_checked(x: &[f32], sample_rate: u32) -> Option<Crop> {
    let h = (sample_rate / 100) as usize;
    if h == 0 || x.len() < h {
        return None;
    }
    let n = x.len() / h;
    let db: Vec<f64> = (0..n)
        .map(|i| {
            let f = &x[i * h..(i + 1) * h];
            let r = (f.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / h as f64).sqrt();
            20.0 * r.max(1e-12).log10()
        })
        .collect();
    let floor = percentile(&db, 20.0);
    let on: Vec<bool> = db.iter().map(|&d| d > floor + 10.0).collect();
    let mut segs: Vec<(usize, usize)> = Vec::new();
    let (mut s, mut e, mut gap) = (None::<usize>, 0usize, 0usize);
    for (i, &v) in on.iter().enumerate() {
        if v {
            if s.is_none() {
                s = Some(i);
            }
            gap = 0;
            e = i;
        } else if let Some(st) = s {
            gap += 1;
            if gap > 20 {
                segs.push((st, e));
                s = None;
            }
        }
    }
    if let Some(st) = s {
        segs.push((st, e));
    }
    // エネルギーが最も大きい区間（同じなら先のもの）。
    let energy =
        |(s, e): (usize, usize)| -> f64 { db[s..=e].iter().map(|d| 10f64.powf(d / 10.0)).sum() };
    let (s, e) = segs
        .iter()
        .copied()
        .fold(None, |best: Option<(usize, usize)>, c| match best {
            Some(b) if energy(b) >= energy(c) => Some(b),
            _ => Some(c),
        })?;
    let fs = sample_rate as f64;
    let frame_s = h as f64 / fs;
    let a = ((s as f64 * frame_s - 0.15) * fs).max(0.0) as usize;
    let b = ((((e + 1) as f64 * frame_s + REF_TAIL_S) * fs) as usize).min(x.len());
    let near = (0.7 / frame_s) as usize;
    let main = energy((s, e));
    let split = segs.iter().any(|&(s2, e2)| {
        let gap = if e2 < s {
            s - e2
        } else if s2 > e {
            s2 - e
        } else {
            return false; // 選んだ区間そのもの
        };
        gap <= near && energy((s2, e2)) >= main * 0.1
    });
    Some(Crop {
        start: a,
        end: b,
        split,
    })
}

/// 声の大きさ [dBFS]: 10ms ごとの RMS の、上から 1 割の所。音量の正規化の前の音で測る。
pub fn voice_level(x: &[f32], sample_rate: u32) -> f64 {
    let h = (sample_rate / 100).max(1) as usize;
    let mut db: Vec<f64> = x
        .chunks_exact(h)
        .map(|f| {
            let p = f.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / h as f64;
            10.0 * p.max(1e-12).log10()
        })
        .collect();
    db.sort_by(f64::total_cmp);
    db.get(db.len() * 9 / 10).copied().unwrap_or(-120.0)
}

/// 登録した声より小さすぎるか。`below` が 0 なら、いつも偽。
fn too_quiet(level_db: f64, below: f64) -> bool {
    below > 0.0 && level_db <= -below
}

/// numpy.percentile と同じ線形補間。
fn percentile(v: &[f64], q: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let pos = q / 100.0 * (s.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    s[lo] + (s[hi] - s[lo]) * (pos - lo as f64)
}

/// 切り出した参照を、埋め込みに必要な長さまで前後に 0 を足す（local-wake の実験と同じ）。
pub fn pad_reference(seg: &[f32]) -> Vec<f32> {
    if seg.len() >= MIN_SAMPLES {
        return seg.to_vec();
    }
    let p = MIN_SAMPLES - seg.len();
    let mut out = vec![0.0; p / 2];
    out.extend_from_slice(seg);
    out.resize(MIN_SAMPLES, 0.0);
    out
}

/// 1 回の比較の結果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    /// バッファの末尾（入力の先頭からのサンプル数、この位置は含まない）。
    pub end: u64,
    /// 参照との最小距離。
    pub distance: f64,
    /// 最小距離だった参照の番号。
    pub ref_index: usize,
    /// 比べた部分の声の大きさ。登録した声との差（小さいほうが負） [dB]。
    pub level_db: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// しきい値未満。判定した瞬間に返す。
    Detection,
    /// 候補のしきい値未満（検出には届かない）。距離が候補のしきい値以上に戻った時点で返す。
    Candidate,
}

/// 検出か候補。区間は、該当したバッファの和（サンプル位置）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    pub start: u64,
    pub end: u64,
    /// 判定したバッファの末尾（検出）か、区間の最後のバッファの末尾（候補）。
    pub decided_at: u64,
    pub distance: f64,
    pub ref_index: usize,
    /// 区間に含まれた比較の回数。
    pub steps: u32,
    /// いちばん近かった比較での、登録した声との大きさの差 [dB]。
    pub level_db: f64,
    /// しきい値には届いたが、音が小さすぎるので反応しなかった（候補のときだけ）。
    pub quiet: bool,
}

/// 登録した参照。
pub struct References {
    feats: Vec<Features>,
    /// 登録音の長さ [サンプル]。
    lens: Vec<usize>,
    /// 登録した声の大きさ（中央） [dBFS]。
    level: f64,
}

impl References {
    pub fn len(&self) -> usize {
        self.feats.len()
    }

    pub fn is_empty(&self) -> bool {
        self.feats.is_empty()
    }

    pub fn frames(&self) -> Vec<usize> {
        self.feats.iter().map(|f| f.len()).collect()
    }

    /// 登録した声の大きさ（各登録音の中央） [dBFS]。
    pub fn level(&self) -> f64 {
        self.level
    }
}

pub struct NameDetector {
    cfg: WakeConfig,
    rate: u32,
    /// 登録した声より、これ以上小さい音には反応しない [dB]。0 なら使わない。
    quiet_below: f64,
    embedder: Embedder,
    refs: References,
    buf: Vec<f32>,
    work: Vec<f32>,
    slide: usize,
    filled: usize,
    pos: u64,
    reset_on_detect: bool,
    run: Option<Event>,
}

impl NameDetector {
    pub fn new(cfg: WakeConfig, model: &[u8], sample_rate: u32) -> Result<Self, WakeError> {
        let n_buf = (cfg.buffer_s as f64 * sample_rate as f64) as usize;
        let slide = (cfg.slide_s as f64 * sample_rate as f64) as usize;
        if slide == 0 || n_buf < slide || n_buf < MIN_SAMPLES {
            return Err(WakeError::Config(format!(
                "バッファ {} 秒 / ずらし {} 秒",
                cfg.buffer_s, cfg.slide_s
            )));
        }
        if cfg.threshold.is_nan()
            || cfg.candidate_threshold.is_nan()
            || cfg.threshold > cfg.candidate_threshold
        {
            return Err(WakeError::Config(format!(
                "候補のしきい値 {} が検出のしきい値 {} より小さい",
                cfg.candidate_threshold, cfg.threshold
            )));
        }
        let embedder = Embedder::new(model, cfg.intra_threads.max(1))?;
        Ok(Self {
            cfg,
            rate: sample_rate,
            quiet_below: 0.0,
            embedder,
            refs: References {
                feats: Vec::new(),
                lens: Vec::new(),
                level: 0.0,
            },
            buf: vec![0.0; n_buf],
            work: Vec::with_capacity(n_buf),
            slide,
            filled: 0,
            pos: 0,
            reset_on_detect: true,
            run: None,
        })
    }

    pub fn config(&self) -> &WakeConfig {
        &self.cfg
    }

    /// 待ち受けを止めずに、検出のしきい値だけを変える。
    pub fn set_threshold(&mut self, t: f64) {
        self.cfg.threshold = t;
        self.cfg.candidate_threshold = self.cfg.candidate_threshold.max(t);
    }

    /// 登録した声より `db` 以上小さい音には、距離が近くても反応しない。0 なら使わない。
    /// 落とした分は、候補（`Event::quiet`）として残す。
    pub fn set_quiet_below(&mut self, db: f64) {
        self.quiet_below = db;
    }

    /// 検出したらバッファを 0 で埋めるか（既定 true）。false は距離の記録用。
    pub fn set_reset_on_detect(&mut self, on: bool) {
        self.reset_on_detect = on;
    }

    /// 参照の特徴量を作る（切り出し済み・ハイパス済みの音）。
    pub fn reference_features(&mut self, seg: &[f32]) -> Result<Features, WakeError> {
        let mut x = pad_reference(seg);
        if self.cfg.normalize {
            normalize(&mut x, self.cfg.norm_target_dbfs, self.cfg.norm_max_gain_db);
        }
        let f = self.embedder.embed(&x)?;
        if f.is_empty() {
            return Err(WakeError::Config("参照が短すぎる".into()));
        }
        Ok(f)
    }

    /// 参照を登録する（切り出し済み・ハイパス済みの音を複数）。
    pub fn set_references(&mut self, segs: &[Vec<f32>]) -> Result<(), WakeError> {
        let mut feats = Vec::with_capacity(segs.len());
        for s in segs {
            feats.push(self.reference_features(s)?);
        }
        if feats.is_empty() {
            return Err(WakeError::Config("参照がない".into()));
        }
        let mut level: Vec<f64> = segs.iter().map(|s| voice_level(s, self.rate)).collect();
        level.sort_by(f64::total_cmp);
        self.refs = References {
            feats,
            lens: segs.iter().map(Vec::len).collect(),
            level: percentile(&level, 50.0),
        };
        Ok(())
    }

    pub fn references(&self) -> &References {
        &self.refs
    }

    /// 任意の音と参照の最小距離（登録の確認用）。
    pub fn distance_to_refs(&mut self, x: &[f32]) -> Result<(f64, usize), WakeError> {
        let mut w = x.to_vec();
        if self.cfg.normalize {
            normalize(&mut w, self.cfg.norm_target_dbfs, self.cfg.norm_max_gain_db);
        }
        let f = self.embedder.embed(&w)?;
        Ok(self.min_distance(&f))
    }

    fn min_distance(&self, f: &Features) -> (f64, usize) {
        let mut best = (f64::INFINITY, 0);
        for (i, r) in self.refs.feats.iter().enumerate() {
            let d = match self.cfg.match_mode {
                MatchMode::Full => dtw_cosine_normalized(f, r),
                MatchMode::RefLen => dtw_cosine_normalized(&f.tail(r.len()), r),
            };
            if let Some(d) = d
                && d < best.0
            {
                best = (d, i);
            }
        }
        best
    }

    /// ハイパス後の音を渡す。比較のたびに `steps` に、確定した検出と候補を `events` に足す。
    pub fn push(
        &mut self,
        mut x: &[f32],
        steps: &mut Vec<Step>,
        events: &mut Vec<Event>,
    ) -> Result<(), WakeError> {
        if self.refs.is_empty() {
            return Err(WakeError::Config("参照が登録されていない".into()));
        }
        let n_buf = self.buf.len();
        while !x.is_empty() {
            let take = (self.slide - self.filled).min(x.len());
            // バッファの末尾 slide 個のうち、filled 以降に書く（ずらしは slide 個そろってから）。
            let base = n_buf - self.slide;
            self.buf[base + self.filled..base + self.filled + take].copy_from_slice(&x[..take]);
            self.filled += take;
            self.pos += take as u64;
            x = &x[take..];
            if self.filled < self.slide {
                continue;
            }
            self.filled = 0;
            let step = self.compare()?;
            steps.push(step);
            self.update(step, events);
            // 次の slide 個のために左へずらす。
            self.buf.copy_within(self.slide.., 0);
        }
        Ok(())
    }

    fn compare(&mut self) -> Result<Step, WakeError> {
        self.work.clear();
        self.work.extend_from_slice(&self.buf);
        if self.cfg.normalize {
            normalize(
                &mut self.work,
                self.cfg.norm_target_dbfs,
                self.cfg.norm_max_gain_db,
            );
        }
        let f = self.embedder.embed(&self.work)?;
        let (distance, ref_index) = self.min_distance(&f);
        // 登録音と同じ長さの、末尾の部分の大きさ。
        let from = self.buf.len() - self.refs.lens[ref_index].min(self.buf.len());
        let level_db = voice_level(&self.buf[from..], self.rate) - self.refs.level;
        Ok(Step {
            level_db,
            end: self.pos,
            distance,
            ref_index,
        })
    }

    fn update(&mut self, s: Step, events: &mut Vec<Event>) {
        let n_buf = self.buf.len() as u64;
        let start = s.end.saturating_sub(n_buf);
        if s.distance < self.cfg.candidate_threshold {
            let hit = s.distance < self.cfg.threshold;
            let quiet = too_quiet(s.level_db, self.quiet_below);
            let r = self.run.get_or_insert(Event {
                kind: EventKind::Candidate,
                start,
                end: s.end,
                decided_at: s.end,
                distance: s.distance,
                ref_index: s.ref_index,
                steps: 0,
                level_db: s.level_db,
                quiet: false,
            });
            r.end = s.end;
            r.decided_at = s.end;
            r.steps += 1;
            // 小さすぎて落とした比較のあとに、大きい声で届いたら、届いたほうの値を残す。
            if s.distance < r.distance || (hit && !quiet && r.quiet) {
                r.distance = s.distance;
                r.ref_index = s.ref_index;
                r.level_db = s.level_db;
            }
            r.quiet |= hit && quiet;
            if hit && !quiet {
                let mut ev = self.run.take().unwrap();
                ev.kind = EventKind::Detection;
                ev.quiet = false;
                events.push(ev);
                if self.reset_on_detect {
                    // 次のずらしの前に 0 で埋める（ずらした後も 0 のまま）。
                    self.buf.iter_mut().for_each(|v| *v = 0.0);
                }
            }
        } else if let Some(ev) = self.run.take() {
            events.push(ev);
        }
    }

    /// 状態を初めに戻す（参照は残す）。別の音を最初から流すとき。
    pub fn reset(&mut self) {
        self.buf.iter_mut().for_each(|v| *v = 0.0);
        self.filled = 0;
        self.pos = 0;
        self.run = None;
    }

    /// 入力の終わり。続いていた候補を返す。
    pub fn finish(&mut self, events: &mut Vec<Event>) {
        if let Some(ev) = self.run.take() {
            events.push(ev);
        }
    }

    /// 入力の先頭からのサンプル数。
    pub fn position(&self) -> u64 {
        self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_matches_definition() {
        let mut x = vec![0.01f32; 1000];
        normalize(&mut x, -25.0, 30.0);
        let r = (x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / 1000.0).sqrt();
        assert!((20.0 * r.log10() + 25.0).abs() < 1e-4);
        // 増幅の上限: -80dBFS の音は +30dB までしか上がらない。
        let mut q = vec![1e-4f32; 1000];
        normalize(&mut q, -25.0, 30.0);
        assert!((q[0] as f64 - 1e-4 * 10f64.powf(1.5)).abs() < 1e-7);
        let mut z = vec![0.0f32; 10];
        normalize(&mut z, -25.0, 30.0);
        assert!(z.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn level_is_the_loud_part_and_the_line_can_be_off() {
        // 声が 3 割、残りは静か。静かな部分の長さに引きずられない。
        let mut x = vec![0.0001f32; 16_000];
        x[..4_800].iter_mut().for_each(|v| *v = 0.01);
        assert!((voice_level(&x, 16_000) + 40.0).abs() < 1e-3);
        assert_eq!(voice_level(&[], 16_000), -120.0);
        assert!(!too_quiet(-50.0, 0.0));
        assert!(!too_quiet(-9.9, 10.0));
        assert!(too_quiet(-10.0, 10.0));
    }

    #[test]
    fn crop_prefers_loud_short_name_over_long_quiet_noise() {
        // 0.6 秒の声のあとに、背景より 14dB ほど大きいだけの物音が 1.5 秒続く。
        let sr = 16_000u32;
        let mut x: Vec<f32> = (0..sr as usize * 5)
            .map(|i| if i % 2 == 0 { 0.001 } else { -0.001 })
            .collect();
        for (a, b, g) in [(1.0, 1.6, 0.1f32), (2.5, 4.0, 0.007)] {
            let (lo, hi) = ((a * 16000.0) as usize, (b * 16000.0) as usize);
            for (i, v) in x.iter_mut().enumerate().take(hi).skip(lo) {
                *v = g * (i as f32 * 0.3).sin();
            }
        }
        let (a, b) = crop_reference(&x, sr).unwrap();
        assert!((a as f64 / 16000.0 - 0.85).abs() < 0.011, "{a}");
        assert!((b as f64 / 16000.0 - 1.8).abs() < 0.011, "{b}");
    }

    #[test]
    fn crop_finds_main_voiced_run() {
        let sr = 16_000u32;
        let mut x = vec![0.0f32; sr as usize * 4];
        // 背景（-60dBFS 相当の交互の値）、1.0〜1.2 秒に短い声、2.0〜3.0 秒に長い声。
        for (i, v) in x.iter_mut().enumerate() {
            *v = if i % 2 == 0 { 0.001 } else { -0.001 };
        }
        let tone = |x: &mut [f32], a: f64, b: f64| {
            let (lo, hi) = ((a * sr as f64) as usize, (b * sr as f64) as usize);
            for (i, v) in x.iter_mut().enumerate().take(hi).skip(lo) {
                *v = 0.1 * (i as f32 * 0.3).sin();
            }
        };
        tone(&mut x, 1.0, 1.2);
        tone(&mut x, 2.0, 3.0);
        let (a, b) = crop_reference(&x, sr).unwrap();
        assert!(((a as f64 / sr as f64) - 1.85).abs() < 0.011, "{a}");
        assert!(((b as f64 / sr as f64) - 3.2).abs() < 0.011, "{b}");
    }

    #[test]
    fn crop_reports_a_split_name() {
        let sr = 16_000u32;
        let tone = |x: &mut Vec<f32>, s: f64, a: f32| {
            let n = (s * sr as f64) as usize;
            x.extend((0..n).map(|i| a * if i % 2 == 0 { 1.0 } else { -1.0 }));
        };
        // 「おーい」0.7 秒、間、名前 0.8 秒。
        for (gap, second, split) in [(0.3, 0.03, true), (1.0, 0.03, false), (0.3, 0.003, false)] {
            let mut x = Vec::new();
            for (s, a) in [
                (1.0, 1e-4),
                (0.7, second),
                (gap, 1e-4),
                (0.8, 0.03),
                (1.0, 1e-4),
            ] {
                tone(&mut x, s, a);
            }
            let c = crop_reference_checked(&x, sr).unwrap();
            assert_eq!(c.split, split, "間 {gap} 秒、前の声 {second}");
        }
    }

    #[test]
    fn crop_joins_short_gaps() {
        let sr = 16_000u32;
        let mut x: Vec<f32> = (0..sr as usize * 4)
            .map(|i| if i % 2 == 0 { 0.001 } else { -0.001 })
            .collect();
        // 1.0〜1.5 と 1.65〜2.0（切れ目 0.15 秒）はつながる。
        for (a, b) in [(1.0, 1.5), (1.65, 2.0)] {
            let (lo, hi) = ((a * 16000.0) as usize, (b * 16000.0) as usize);
            for (i, v) in x.iter_mut().enumerate().take(hi).skip(lo) {
                *v = 0.1 * (i as f32 * 0.3).sin();
            }
        }
        let (a, b) = crop_reference(&x, sr).unwrap();
        assert!((a as f64 / 16000.0 - 0.85).abs() < 0.011);
        assert!((b as f64 / 16000.0 - 2.2).abs() < 0.011);
    }

    #[test]
    fn pad_centers_short_reference() {
        let p = pad_reference(&[1.0; 100]);
        assert_eq!(p.len(), MIN_SAMPLES);
        assert_eq!(p[(MIN_SAMPLES - 100) / 2], 1.0);
        assert_eq!(p[(MIN_SAMPLES - 100) / 2 - 1], 0.0);
        assert_eq!(
            pad_reference(&vec![0.5; MIN_SAMPLES + 3]).len(),
            MIN_SAMPLES + 3
        );
    }

    #[test]
    fn percentile_like_numpy() {
        // numpy.percentile([1, 2, 3, 4, 5], 20) == 1.8
        assert!((percentile(&[5.0, 1.0, 3.0, 2.0, 4.0], 20.0) - 1.8).abs() < 1e-12);
    }
}
