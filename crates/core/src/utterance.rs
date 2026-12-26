//! 続きの声の切り出し: 名前を検出したあとの一言が、どこで始まりどこで終わるかを決める。
//!
//! 入力は名前検出と同じハイパス後の音（位置は入力の先頭からのサンプル数）。返すのは区間だけで、
//! 音そのものは呼び出し側が履歴バッファの生の音から取り出す。時計は持たない。
//!
//! 声とみなすフレーム（10ms）: 背景（検出前の 20 パーセンタイル）より大きく、かつ、
//! 名前を呼んだ声より小さすぎないもの。後の条件は、テレビなど遠くの音を続きの声と取り違えないため。
//! 名前のあとに声が続かなければ捨てる（迷ったら無視する）。

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UtteranceConfig {
    /// 名前の検出からの最長 [秒]。超えたらそこで切る。
    pub max_s: f32,
    /// 名前の検出から、続きの声が始まるまで待つ長さ [秒]。
    pub start_timeout_s: f32,
    /// これだけ静かなら言い終わりとみなす [秒]。
    pub end_silence_s: f32,
    /// 言い終わりの後ろに付ける音 [秒]。
    pub tail_s: f32,
    /// 名前の前に付ける音 [秒]。
    pub lead_s: f32,
    /// 声とみなす、背景との差 [dB]。
    pub voice_over_floor_db: f32,
    /// 声とみなす、名前を呼んだ声との差の上限 [dB]。
    pub voice_below_name_db: f32,
    /// 言い終わりを決めるときだけ使う、名前を呼んだ声との差の上限 [dB]。これより小さい音（テレビなど）が
    /// 続いていても、言い終わりを延ばさない。始まりの判断は変えない。0 なら使わない。
    /// 設定ファイルでは [hear] に書く。
    #[serde(skip)]
    pub end_below_name_db: f32,
    /// 続きの声が始まったとみなすのに要る、大きめの音。名前を呼んだ声との差がこれより小さい音が、
    /// 合わせて start_near_s 要る [dB]。名前だけ呼んだあとのテレビの声を、続きと取り違えないため。0 なら使わない。
    /// 設定ファイルでは [hear] に書く。
    #[serde(skip)]
    pub start_below_name_db: f32,
    pub start_near_s: f32,
    /// これだけ静かなら、名前と続きのあいだの切れ目とみなす [秒]。
    pub gap_s: f32,
    /// 切れ目なしに続くとき、続きの声とみなす長さ [秒]。音の大きさの谷（dip_db）も要る。
    pub min_joined_s: f32,
    /// 声の大きさがこれだけ下がって、また戻ったら谷とみなす [dB]。言葉には子音の谷があり、
    /// のばした「まー」にはない。
    pub dip_db: f32,
    /// 谷がなくても、これだけ続けば続きの声とみなす [秒]。
    pub long_joined_s: f32,
    /// 切れ目のあとに始まるとき、続きの声とみなす長さ [秒]。
    pub min_after_gap_s: f32,
    /// これより短い音（キーを打つ音など）では、言い終わりを延ばさない [秒]。
    pub min_run_s: f32,
}

impl Default for UtteranceConfig {
    fn default() -> Self {
        Self {
            max_s: 15.0,
            start_timeout_s: 4.0,
            end_silence_s: 0.8,
            tail_s: 0.3,
            lead_s: 0.5,
            voice_over_floor_db: 8.0,
            voice_below_name_db: 20.0,
            end_below_name_db: 0.0,
            start_below_name_db: 0.0,
            start_near_s: 0.1,
            gap_s: 0.2,
            min_joined_s: 0.35,
            dip_db: 10.0,
            long_joined_s: 1.0,
            min_after_gap_s: 0.2,
            min_run_s: 0.05,
        }
    }
}

/// 名前を検出したあとの結果。位置は入力の先頭からのサンプル数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    /// 続きの声があった。[start, end) は名前から言い終わりまで（前後の余白つき）。
    Speech {
        start: u64,
        end: u64,
        /// 名前を検出した位置。
        name_at: u64,
        /// 最後に声があった位置。
        speech_end: u64,
        /// 言い終わりと決めた位置。
        decided_at: u64,
        /// 最長に達して切ったか。
        truncated: bool,
    },
    /// 続きの声がなかった。
    Nothing { name_at: u64, decided_at: u64 },
}

struct Active {
    name_at: u64,
    start: u64,
    first: u64,
    threshold_db: f64,
    /// まだ名前から切れ目なく続いているか。
    joined: bool,
    voiced: u32,
    /// 続いている声の長さ。
    run: u32,
    silence: u32,
    speech: bool,
    last_voiced: u64,
    /// 言い終わりだけに使う高めの線 [dB] と、それを超えた音の長さ、最後の位置。
    near_db: Option<f64>,
    near_run: u32,
    near_last: u64,
    /// 始まりの判断に使う線 [dB] と、それを超えた音の長さ。
    loud_db: Option<f64>,
    loud: u32,
    /// 谷を探すための、山と、山のあとの底 [dB]。
    peak: f64,
    bottom: f64,
    dip: bool,
}

/// 背景を見積もるために覚えておくフレーム数（10 秒）。
const RING: usize = 1000;

pub struct UtteranceCutter {
    cfg: UtteranceConfig,
    frame: usize,
    rate: f64,
    acc: f64,
    acc_n: usize,
    /// 終わったフレームの数。
    n: u64,
    db: VecDeque<f32>,
    active: Option<Active>,
}

impl UtteranceCutter {
    pub fn new(cfg: UtteranceConfig, sample_rate: u32) -> Self {
        Self {
            cfg,
            frame: (sample_rate / 100).max(1) as usize,
            rate: sample_rate as f64,
            acc: 0.0,
            acc_n: 0,
            n: 0,
            db: VecDeque::with_capacity(RING),
            active: None,
        }
    }

    /// 履歴バッファに要る長さ [秒]（名前の長さを除く）。
    pub fn history_s(&self) -> f32 {
        self.cfg.max_s + self.cfg.lead_s + self.cfg.end_silence_s + 1.0
    }

    /// 切り出し中で、続きの声が始まったと分かっているか。
    pub fn in_speech(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.speech)
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn reset(&mut self) {
        self.acc = 0.0;
        self.acc_n = 0;
        self.n = 0;
        self.db.clear();
        self.active = None;
    }

    /// ハイパス後の音を渡す。切り出しが決まったら `out` に足す。
    pub fn push(&mut self, x: &[f32], out: &mut Vec<Outcome>) {
        for &v in x {
            self.acc += v as f64 * v as f64;
            self.acc_n += 1;
            if self.acc_n < self.frame {
                continue;
            }
            let rms = (self.acc / self.frame as f64).sqrt().max(1e-6);
            self.acc = 0.0;
            self.acc_n = 0;
            if self.db.len() == RING {
                self.db.pop_front();
            }
            self.db.push_back((20.0 * rms.log10()) as f32);
            self.n += 1;
            self.step(self.n - 1, out);
        }
    }

    /// 名前を検出した。`name_at` は判定した窓の末尾、`name_len` は一致した登録音の長さ（サンプル）。
    /// すでに切り出し中なら何もしない（続きの声の中で名前を言っても、1 つの発話として扱う）。
    /// `name_at` より後ろの音をもう渡していてもよい。
    pub fn begin(&mut self, name_at: u64, name_len: u64, out: &mut Vec<Outcome>) {
        if self.active.is_some() {
            return;
        }
        let h = self.frame as u64;
        let oldest = self.n - self.db.len() as u64;
        let first = (name_at / h).clamp(oldest, self.n);
        let name_from = (name_at.saturating_sub(name_len) / h).clamp(oldest, first);
        let part = |a: u64, b: u64| -> Vec<f32> {
            (a..b)
                .map(|i| self.db[(i - oldest) as usize])
                .collect::<Vec<_>>()
        };
        // 背景は名前より前から。短すぎるときは名前も含める（20 パーセンタイルなので声には引きずられにくい）。
        let mut before = part(oldest, name_from);
        if before.len() < 50 {
            before = part(oldest, first);
        }
        before.sort_by(f32::total_cmp);
        let floor = before.get(before.len() / 5).copied().unwrap_or(-120.0) as f64;
        // 名前の声の大きさは、上から 1 割の所。
        let mut name = part(name_from, first);
        name.sort_by(f32::total_cmp);
        let level = name
            .get(name.len() * 9 / 10)
            .copied()
            .map_or(f64::NEG_INFINITY, f64::from);
        let lead = (self.cfg.lead_s as f64 * self.rate) as u64;
        let threshold_db = (floor + self.cfg.voice_over_floor_db as f64)
            .max(level - self.cfg.voice_below_name_db as f64);
        let line = |below: f32| (below > 0.0).then(|| (level - below as f64).max(threshold_db));
        self.active = Some(Active {
            name_at,
            start: name_at.saturating_sub(name_len + lead),
            first,
            threshold_db,
            near_db: line(self.cfg.end_below_name_db),
            near_run: 0,
            near_last: name_at,
            loud_db: line(self.cfg.start_below_name_db),
            loud: 0,
            joined: true,
            voiced: 0,
            run: 0,
            silence: 0,
            speech: false,
            last_voiced: name_at,
            peak: f64::NEG_INFINITY,
            bottom: f64::INFINITY,
            dip: false,
        });
        for k in first..self.n {
            self.step(k, out);
        }
    }

    fn frames(&self, s: f32) -> u32 {
        (s as f64 * self.rate / self.frame as f64).round() as u32
    }

    fn step(&mut self, k: u64, out: &mut Vec<Outcome>) {
        let gap = self.frames(self.cfg.gap_s);
        let min_joined = self.frames(self.cfg.min_joined_s);
        let long_joined = self.frames(self.cfg.long_joined_s);
        let min_run = self.frames(self.cfg.min_run_s).max(1);
        let need_loud = self.frames(self.cfg.start_near_s);
        let min_after = self.frames(self.cfg.min_after_gap_s);
        let end_silence = self.frames(self.cfg.end_silence_s);
        let timeout = self.frames(self.cfg.start_timeout_s) as u64;
        let max = self.frames(self.cfg.max_s) as u64;
        let oldest = self.n - self.db.len() as u64;
        let h = self.frame as u64;
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let i = (k - oldest) as usize;
        let voiced = self.db[i] as f64 > a.threshold_db;
        if voiced {
            a.voiced += 1;
            a.run += 1;
        } else {
            a.run = 0;
        }
        if a.run >= min_run {
            a.silence = 0;
            a.last_voiced = (k + 1) * h;
        } else {
            a.silence += 1;
        }
        if let Some(line) = a.near_db {
            a.near_run = if self.db[i] as f64 > line {
                a.near_run + 1
            } else {
                0
            };
            if a.near_run >= min_run {
                a.near_last = (k + 1) * h;
            }
        }
        a.loud += a.loud_db.is_some_and(|line| self.db[i] as f64 > line) as u32;
        // 谷: 30ms の平均で見る（1 フレームの揺れを数えない）。
        if i >= 2 {
            let v = (i - 2..=i).map(|j| self.db[j] as f64).sum::<f64>() / 3.0;
            let need = self.cfg.dip_db as f64;
            if v > a.peak {
                a.peak = v;
                a.bottom = v;
            } else {
                a.bottom = a.bottom.min(v);
                a.dip |= a.peak - a.bottom >= need && v - a.bottom >= need;
            }
        }
        if !a.speech {
            a.speech = if a.joined {
                (a.voiced >= min_joined && a.dip) || a.voiced >= long_joined
            } else {
                a.voiced >= min_after
            };
            a.speech &= a.loud_db.is_none() || a.loud >= need_loud;
            if !a.speech && a.silence >= gap {
                // 名前の残りか、短い物音。数え直す。
                a.joined = false;
                a.voiced = 0;
                a.loud = 0;
            }
        }
        if a.speech && a.near_db.is_some() {
            a.last_voiced = a.near_last;
            a.silence = (k + 1).saturating_sub(a.near_last / h) as u32;
        }
        let decided_at = (k + 1) * h;
        let elapsed = k + 1 - a.first;
        let done = if a.speech {
            a.silence >= end_silence || elapsed >= max
        } else {
            // 大きめの音を待っているときは、小さい音（テレビなど）が続いていても、待つのをやめる。
            let waiting = a.voiced == 0 || (a.loud_db.is_some() && a.loud == 0);
            (elapsed >= timeout && waiting) || elapsed >= max
        };
        if !done {
            return;
        }
        out.push(if a.speech {
            let tail = (self.cfg.tail_s as f64 * self.rate) as u64;
            Outcome::Speech {
                start: a.start,
                end: (a.last_voiced + tail).min(decided_at),
                name_at: a.name_at,
                speech_end: a.last_voiced,
                decided_at,
                truncated: a.silence < end_silence,
            }
        } else {
            Outcome::Nothing {
                name_at: a.name_at,
                decided_at,
            }
        });
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 16_000;

    /// (秒, 振幅) の並びから音を作る。
    fn sound(parts: &[(f64, f32)]) -> Vec<f32> {
        let mut x = Vec::new();
        for &(s, a) in parts {
            for i in 0..(s * SR as f64) as usize {
                x.push(a * if i % 2 == 0 { 1.0 } else { -1.0 });
            }
        }
        x
    }

    /// 名前が終わる時刻 `at` で検出したことにして流す。`late` は検出の知らせが遅れる長さ。
    fn cut(x: &[f32], at: f64, late: f64, chunk: usize) -> Vec<Outcome> {
        let mut c = UtteranceCutter::new(UtteranceConfig::default(), SR);
        let (mut out, mut pos, mut begun) = (Vec::new(), 0usize, false);
        for p in x.chunks(chunk) {
            c.push(p, &mut out);
            pos += p.len();
            if !begun && pos as f64 >= (at + late) * SR as f64 {
                c.begin((at * SR as f64) as u64, SR as u64, &mut out);
                begun = true;
            }
        }
        out
    }

    const QUIET: f32 = 0.0003;
    const VOICE: f32 = 0.03;
    fn s(v: u64) -> f64 {
        v as f64 / SR as f64
    }

    /// 声と雑音の差が小さい部屋では、言い終わりと始まりの線は、背景から決まる線より厳しくならない。
    #[test]
    fn lines_do_nothing_when_the_voice_is_close_to_the_noise() {
        // 背景 -50.5dB、名前 -35.4dB、命令 -41.4dB。
        let x = sound(&[
            (3.0, 0.003),
            (1.0, 0.017),
            (0.3, 0.003),
            (1.2, 0.0085),
            (3.0, 0.003),
        ]);
        let run = |end: f32, start: f32| {
            let cfg = UtteranceConfig {
                end_below_name_db: end,
                start_below_name_db: start,
                ..Default::default()
            };
            let (mut c, mut out) = (UtteranceCutter::new(cfg, SR), Vec::new());
            c.push(&x[..4 * SR as usize], &mut out);
            c.begin(4 * SR as u64, SR as u64, &mut out);
            c.push(&x[4 * SR as usize..], &mut out);
            out
        };
        let off = run(0.0, 0.0);
        assert!(matches!(off[..], [Outcome::Speech { .. }]), "{off:?}");
        assert_eq!(run(14.0, 10.0), off);
    }

    #[test]
    fn joined_command_is_cut_from_name_to_end() {
        // 名前 2〜3 秒、そのまま命令が 4.2 秒まで（途中に子音の谷）。
        let x = sound(&[
            (2.0, QUIET),
            (1.5, VOICE),
            (0.05, QUIET),
            (0.65, VOICE),
            (3.0, QUIET),
        ]);
        let a = cut(&x, 3.0, 0.0, 320);
        let [
            Outcome::Speech {
                start,
                end,
                speech_end,
                decided_at,
                truncated,
                ..
            },
        ] = a[..]
        else {
            panic!("{a:?}")
        };
        assert!((s(start) - 1.5).abs() < 0.02, "{}", s(start));
        assert!((s(speech_end) - 4.2).abs() < 0.02);
        assert!((s(end) - 4.5).abs() < 0.02);
        assert!((s(decided_at) - 5.0).abs() < 0.02);
        assert!(!truncated);
        // 渡し方の細かさと、知らせの遅れで結果は変わらない。
        assert_eq!(a, cut(&x, 3.0, 0.0, 77));
        assert_eq!(a, cut(&x, 3.0, 0.3, 320));
    }

    #[test]
    fn name_only_and_stretched_name_are_discarded() {
        for stretch in [0.0, 0.35, 0.8] {
            let x = sound(&[(2.0, QUIET), (1.0 + stretch, VOICE), (6.0, QUIET)]);
            let a = cut(&x, 3.0, 0.0, 320);
            assert!(matches!(a[..], [Outcome::Nothing { .. }]), "{a:?}");
        }
    }

    #[test]
    fn short_command_after_a_pause_is_kept_but_a_click_is_not() {
        let x = sound(&[
            (2.0, QUIET),
            (1.0, VOICE),
            (1.0, QUIET),
            (0.4, VOICE),
            (3.0, QUIET),
        ]);
        assert!(matches!(
            cut(&x, 3.0, 0.0, 320)[..],
            [Outcome::Speech { .. }]
        ));
        let x = sound(&[
            (2.0, QUIET),
            (1.0, VOICE),
            (1.0, QUIET),
            (0.05, VOICE),
            (6.0, QUIET),
        ]);
        assert!(matches!(
            cut(&x, 3.0, 0.0, 320)[..],
            [Outcome::Nothing { .. }]
        ));
    }

    #[test]
    fn far_sound_is_not_speech_and_long_speech_is_truncated() {
        // 名前より 30dB 小さい音（遠くのテレビ）が続いても、続きの声とみなさない。
        let x = sound(&[(2.0, 0.0001), (1.0, VOICE), (6.0, 0.00095)]);
        assert!(matches!(
            cut(&x, 3.0, 0.0, 320)[..],
            [Outcome::Nothing { .. }]
        ));
        let x = sound(&[(2.0, QUIET), (20.0, VOICE), (1.0, QUIET)]);
        let a = cut(&x, 3.0, 0.0, 320);
        let [
            Outcome::Speech {
                end,
                truncated: true,
                ..
            },
        ] = a[..]
        else {
            panic!("{a:?}")
        };
        assert!((s(end) - 18.0).abs() < 0.02);
    }

    #[test]
    fn key_click_after_the_end_does_not_extend_it() {
        let x = sound(&[
            (2.0, QUIET),
            (2.2, VOICE),
            (0.5, QUIET),
            (0.03, VOICE),
            (2.0, QUIET),
        ]);
        let a = cut(&x, 3.0, 0.0, 320);
        let [Outcome::Speech { speech_end, .. }] = a[..] else {
            panic!("{a:?}")
        };
        assert!((s(speech_end) - 4.2).abs() < 0.02, "{}", s(speech_end));
    }

    fn cut_with(cfg: UtteranceConfig, x: &[f32], chunk: usize, late: usize) -> Vec<Outcome> {
        let mut c = UtteranceCutter::new(cfg, SR);
        let (mut out, mut begun) = (Vec::new(), false);
        for (i, p) in x.chunks(chunk).enumerate() {
            c.push(p, &mut out);
            if !begun && (i + 1) * chunk >= 48_000 + late {
                c.begin(48_000, 16_000, &mut out);
                begun = true;
            }
        }
        out
    }

    #[test]
    fn quieter_sound_after_the_command_does_not_extend_it() {
        // 命令が 4.2 秒で終わり、名前より 17dB 小さいテレビが続く。
        let tv = VOICE * 0.14;
        let x = sound(&[
            (2.0, QUIET),
            (1.5, VOICE),
            (0.05, QUIET),
            (0.65, VOICE),
            (6.0, tv),
            (3.0, QUIET),
        ]);
        let end = |cfg: UtteranceConfig| {
            let a = cut_with(cfg.clone(), &x, 320, 0);
            assert_eq!(a, cut_with(cfg.clone(), &x, 77, 0));
            assert_eq!(a, cut_with(cfg, &x, 320, 4_800));
            let [Outcome::Speech { speech_end, .. }] = a[..] else {
                panic!("{a:?}")
            };
            s(speech_end)
        };
        assert!((end(UtteranceConfig::default()) - 10.2).abs() < 0.02);
        let on = UtteranceConfig {
            end_below_name_db: 14.0,
            ..Default::default()
        };
        assert!((end(on) - 4.2).abs() < 0.02);
    }

    #[test]
    fn quieter_sound_after_the_name_alone_is_not_a_command() {
        let on = UtteranceConfig {
            end_below_name_db: 14.0,
            start_below_name_db: 10.0,
            ..Default::default()
        };
        let x = |after: f32| {
            sound(&[
                (2.0, QUIET),
                (1.0, VOICE),
                (0.5, QUIET),
                (1.0, VOICE * after),
                (0.05, QUIET),
                (8.0, VOICE * 0.14),
                (3.0, QUIET),
            ])
        };
        // テレビ（17dB 下）だけなら続きとみなさず、待ち時間の 4 秒で終わる。
        let a = cut_with(on.clone(), &x(0.14), 320, 0);
        let [Outcome::Nothing { decided_at, .. }] = a[..] else {
            panic!("{a:?}")
        };
        assert!((s(decided_at) - 7.0).abs() < 0.02);
        assert!(matches!(
            cut_with(UtteranceConfig::default(), &x(0.14), 320, 0)[..],
            [Outcome::Speech { .. }]
        ));
        // 少し小さいだけ（6dB 下）の命令は、続きとみなす。
        assert!(matches!(
            cut_with(on, &x(0.5), 320, 0)[..],
            [Outcome::Speech { .. }]
        ));
    }

    #[test]
    fn detection_during_a_cut_is_ignored() {
        let x = sound(&[(2.0, QUIET), (2.2, VOICE), (3.0, QUIET)]);
        let mut c = UtteranceCutter::new(UtteranceConfig::default(), SR);
        let mut out = Vec::new();
        c.push(&x[..48_000], &mut out);
        c.begin(48_000, 16_000, &mut out);
        c.push(&x[48_000..56_000], &mut out);
        c.begin(56_000, 16_000, &mut out);
        c.push(&x[56_000..], &mut out);
        assert!(matches!(
            out[..],
            [Outcome::Speech {
                name_at: 48_000,
                ..
            }]
        ));
    }
}
