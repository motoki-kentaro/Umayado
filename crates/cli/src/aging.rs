//! 慣らし: 仮の厳しいしきい値で使い始め、使いながら聞いた部屋の音で、しきい値を一度だけ決め直す。
//!
//! 待ち受けの距離の計算をそのまま使うので、余分な計算はしない。部屋の音は、惜しい音のほかは残さない。
//! - 慣らしのあいだ、しきい値は自分からは動かない
//! - 声や物音のある時間が 30 分たまったら、calibrate と同じ式で決めて、終わる。静かな時間は数えない
//! - 惜しい音のすぐあとに名前が通ったら、惜しい音は言い直す前の呼びかけとみて、部屋の音に入れない
//! - 届かずにあきらめた本物の呼びかけは、部屋の音と区別できない。そのせいで厳しくなりすぎないよう、仮のしきい値より下げない
//! - 保存先の marks.tsv に「録音の名前<タブ>本物」か「録音の名前<タブ>違う」と書くと、いつでも反映する
//!
//! 状態は登録のフォルダの aging.json に置く。続きから始められ、登録し直すと初めからになる。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use umayado_core::Config;

use crate::calibrate::{FACTOR, MIN_MINUTES};
use crate::localtime;
use crate::wakeio::{self, Calibrated, Enrollment};

const STATE: &str = "aging.json";
/// 惜しい音のあと、この時間のうちに次の惜しい音か名前が来たら、言い直しが続いているとみる [秒]。
const RETRY_S: f64 = 10.0;
/// 名前が通ったとき、言い直しとしてさかのぼる長さ [秒]。
const RETRIES_S: f64 = 30.0;
/// 残しておく惜しい音の数。近いものから残す。
const KEEP: usize = 200;

/// 声や物音のある時間を数える。
pub struct SoundMeter {
    frame: usize,
    sum: f64,
    n: usize,
    db: Vec<f64>,
}

/// 1 コマ [秒] と、1 分のコマ数。
const FRAME_S: f64 = 0.25;
const FRAMES: usize = 240;
/// 1 分のうち、背景（下から 2 割）よりこれだけ大きいコマが、この割合あれば、音のある 1 分とみる。
const OVER_DB: f64 = 8.0;
const SHARE: f64 = 0.05;

impl SoundMeter {
    pub fn new(rate: u32) -> Self {
        Self {
            frame: (FRAME_S * rate as f64) as usize,
            sum: 0.0,
            n: 0,
            db: Vec::with_capacity(FRAMES),
        }
    }

    /// ハイパス後の音を渡す。音のある 1 分がたまるたびに 1 を返す。
    pub fn push(&mut self, x: &[f32]) -> u32 {
        let mut minutes = 0;
        for &v in x {
            self.sum += v as f64 * v as f64;
            self.n += 1;
            if self.n < self.frame {
                continue;
            }
            self.db
                .push(10.0 * (self.sum / self.n as f64).max(1e-12).log10());
            (self.sum, self.n) = (0.0, 0);
            if self.db.len() == FRAMES {
                minutes += has_sound(&mut self.db) as u32;
                self.db.clear();
            }
        }
        minutes
    }
}

fn has_sound(db: &mut [f64]) -> bool {
    db.sort_by(f64::total_cmp);
    let line = db[db.len() / 5] + OVER_DB;
    db.iter().filter(|&&d| d >= line).count() as f64 >= db.len() as f64 * SHARE
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Near {
    clip: String,
    distance: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct State {
    /// どの登録の慣らしか（enroll.json の created）。
    enrolled: String,
    /// 声や物音のあった時間 [分]。
    minutes: u32,
    /// そのあいだの惜しい音。近い順。
    near: Vec<Near>,
    /// 終えた時刻。
    done: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mark {
    Real,
    Wrong,
}

pub struct Aging {
    dir: PathBuf,
    out_dir: PathBuf,
    state: State,
    /// 言い直しかどうか、まだ分からない惜しい音（聞いた時刻 [秒] つき）。
    waiting: Vec<(f64, Near)>,
    marks: HashMap<String, Mark>,
    /// 前に読んだ marks.tsv の更新時刻。
    marked: Option<SystemTime>,
    /// 「違う」と印の付いた反応の、いちばん近い距離。
    wrong: Option<f64>,
    provisional: f64,
    max: f64,
    candidate: f64,
    /// 大きさの線（hear.wake_below_enroll_db）。0 なら使わない。
    quiet_below: f64,
}

/// 慣らしを始めるときの登録の値。
pub fn begin(cfg: &Config, dir: &Path) -> Result<f64> {
    let threshold = cfg.wake.provisional_threshold;
    write(
        cfg,
        dir,
        Calibrated {
            threshold,
            min_distance: threshold / FACTOR,
            factor: FACTOR,
            match_mode: cfg.wake.match_mode,
            minutes: 0.0,
            created: localtime::iso(SystemTime::now()),
            excluded: Vec::new(),
            aging: true,
        },
    )?;
    match std::fs::remove_file(dir.join(STATE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(threshold),
    }
}

fn write(cfg: &Config, dir: &Path, c: Calibrated) -> Result<()> {
    debug_assert_eq!(c.match_mode, cfg.wake.match_mode);
    let mut en = wakeio::load_enrollment(dir)?;
    en.calibrated = Some(c);
    wakeio::save_enrollment(dir, &en)
}

impl Aging {
    /// 慣らしで決める登録なら、続きから始める。部屋の音で先に決めた登録なら None。
    pub fn load(cfg: &Config, dir: &Path, out_dir: &Path, en: &Enrollment) -> Result<Option<Self>> {
        if !cfg.wake.use_calibrated || !en.calibrated.as_ref().is_some_and(|c| c.aging) {
            return Ok(None);
        }
        let p = dir.join(STATE);
        let old: Option<State> = match std::fs::read_to_string(&p) {
            Ok(t) => Some(
                serde_json::from_str(&t)
                    .with_context(|| format!("{} の形式が不正", p.display()))?,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("{} を読めない", p.display())),
        };
        let state = old
            .filter(|s| s.enrolled == en.created)
            .unwrap_or_else(|| State {
                enrolled: en.created.clone(),
                ..State::default()
            });
        Ok(Some(Self {
            dir: dir.to_path_buf(),
            out_dir: out_dir.to_path_buf(),
            state,
            waiting: Vec::new(),
            marks: HashMap::new(),
            marked: None,
            wrong: None,
            provisional: cfg.wake.provisional_threshold,
            max: cfg.wake.max_threshold,
            candidate: cfg.wake.candidate_threshold,
            quiet_below: cfg.hear.wake_below_enroll_db as f64,
        }))
    }

    pub fn describe(&self) -> String {
        match &self.state.done {
            None => format!(
                "慣らし中: 今は厳しめの仮のしきい値。声や物音のある時間が {} 分たまったら決め直す（今 {} 分）",
                MIN_MINUTES, self.state.minutes
            ),
            Some(t) => format!("しきい値は、慣らしで決めたもの（{t}）"),
        }
    }

    fn running(&self) -> bool {
        self.state.done.is_none()
    }

    /// 惜しい音を聞いた。
    pub fn near(&mut self, at_s: f64, clip: &str, distance: f64) {
        if self.running() {
            let clip = clip.to_string();
            self.waiting.push((at_s, Near { clip, distance }));
        }
    }

    /// 名前が通った。
    pub fn heard(&mut self, at_s: f64) {
        if self
            .waiting
            .last()
            .is_some_and(|(t, _)| at_s - t <= RETRY_S)
        {
            self.waiting.retain(|(t, _)| at_s - t > RETRIES_S);
        }
    }

    /// 音のある時間を足し、決める時なら決める。しきい値が変わったら、それを返す。
    pub fn update(
        &mut self,
        cfg: &Config,
        now_s: f64,
        minutes: u32,
        threshold: f64,
    ) -> Result<Option<f64>> {
        let before = self.state.clone();
        if self.running() {
            self.state.minutes += minutes;
            let over = self
                .waiting
                .last()
                .is_some_and(|(t, _)| now_s - t > RETRY_S);
            let (old, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting)
                .into_iter()
                .partition(|(t, _)| over || now_s - t > RETRIES_S);
            self.waiting = rest;
            self.state.near.extend(old.into_iter().map(|(_, n)| n));
            self.state
                .near
                .sort_by(|a, b| a.distance.total_cmp(&b.distance));
            self.state.near.truncate(KEEP);
            if self.state.minutes as f64 >= MIN_MINUTES && self.waiting.is_empty() {
                self.state.done = Some(localtime::iso(SystemTime::now()));
            }
        }
        let marks_changed = self.read_marks()?;
        let finished = self.state.done != before.done;
        let changed = self.state != before;
        let new = self.apply(cfg, threshold, finished, marks_changed)?;
        // 終えた印は、しきい値を書いたあとに残す。
        if changed {
            wakeio::write_atomic(
                &self.dir.join(STATE),
                &serde_json::to_string_pretty(&self.state)?,
            )?;
        }
        Ok(new)
    }

    /// 決める時か、印が変わった時に、しきい値を登録に書く。
    fn apply(
        &self,
        cfg: &Config,
        threshold: f64,
        finished: bool,
        marks_changed: bool,
    ) -> Result<Option<f64>> {
        if !finished && !marks_changed {
            return Ok(None);
        }
        let (min, new) = self.decide();
        // 保存した値を読み直すと、末尾の桁が変わることがある。
        let same = (new - threshold).abs() < 1e-9;
        if finished {
            println!("慣らしが終わった。しきい値 {threshold:.4} → {new:.4}");
            if new == self.provisional {
                println!("  近い音があったので、厳しめのままにする");
            }
            if new < self.max
                && let Some(n) = self.closest()
                && n.distance == min
            {
                println!(
                    "  いちばん近かった音は {}（距離 {min:.3}）。もし本物の呼びかけだったら、{} に「{}<タブ>本物」と書くと、しきい値を緩める",
                    n.clip,
                    self.out_dir.join("marks.tsv").display(),
                    n.clip
                );
            }
        } else if !same {
            println!("marks.tsv の印に合わせた。しきい値 {threshold:.4} → {new:.4}");
        }
        if !finished && same {
            return Ok(None);
        }
        let excluded = self
            .state
            .near
            .iter()
            .filter(|n| self.marks.get(&n.clip) == Some(&Mark::Real))
            .map(|n| n.clip.clone())
            .collect();
        write(
            cfg,
            &self.dir,
            Calibrated {
                threshold: new,
                min_distance: min,
                factor: FACTOR,
                match_mode: cfg.wake.match_mode,
                minutes: self.state.minutes as f64,
                created: localtime::iso(SystemTime::now()),
                excluded,
                aging: true,
            },
        )?;
        Ok(Some(new))
    }

    /// 本物の印のない惜しい音のうち、いちばん近いもの。
    fn closest(&self) -> Option<&Near> {
        let real = |n: &&Near| self.marks.get(&n.clip) != Some(&Mark::Real);
        self.state.near.iter().find(real)
    }

    /// いちばん近かった音の距離と、しきい値。
    fn decide(&self) -> (f64, f64) {
        let wrong = self.wrong.unwrap_or(f64::INFINITY);
        if self.running() {
            // 終わるまでは、「違う」の印があったときだけ厳しくする。
            let t = self.provisional.min(wrong * FACTOR);
            return (t / FACTOR, t);
        }
        // 惜しい音がなければ、どの音も、惜しいとみなす線より遠かった。
        let near = self.closest().map_or(self.candidate, |n| n.distance);
        let min = near.min(wrong);
        // 惜しい音には、届かなかった本物が混ざりうる。仮の線より厳しくするのは、「違う」の印だけ。
        let t = (near * FACTOR).max(self.provisional).min(wrong * FACTOR);
        (min, t.min(self.max))
    }

    /// marks.tsv が変わっていたら読む。書き間違いの行は、知らせて飛ばす。
    fn read_marks(&mut self) -> Result<bool> {
        let p = self.out_dir.join("marks.tsv");
        let at = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        if at == self.marked {
            return Ok(false);
        }
        self.marked = at;
        let text = match at {
            Some(_) => std::fs::read_to_string(&p)?,
            None => String::new(),
        };
        self.marks.clear();
        for l in text.lines().map(str::trim) {
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let mut w = l.split('\t');
            let (clip, mark) = (w.next().unwrap_or(""), w.next().unwrap_or("").trim());
            let m = match mark {
                "本物" | "real" => Mark::Real,
                "違う" | "false" => Mark::Wrong,
                _ => {
                    println!("marks.tsv の、分からない行を飛ばす（本物 か 違う）: {l}");
                    continue;
                }
            };
            self.marks.insert(clip.to_string(), m);
        }
        self.wrong = self.wrong_distance()?;
        Ok(true)
    }

    /// 「違う」と印の付いた反応の距離を、今の登録になってからの記録から探す。
    fn wrong_distance(&self) -> Result<Option<f64>> {
        let mut min: Option<f64> = None;
        if !self.marks.values().any(|m| *m == Mark::Wrong) {
            return Ok(None);
        }
        let p = self.out_dir.join("heard.jsonl");
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        for l in text.lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else {
                continue;
            };
            let (Some(clip), Some(ts), Some(d)) =
                (v["clip"].as_str(), v["ts"].as_str(), v["distance"].as_f64())
            else {
                continue;
            };
            // 今の大きさの線で防げる音なら、しきい値は厳しくしなくてよい。
            let quiet = self.quiet_below > 0.0
                && v["level_db"]
                    .as_f64()
                    .is_some_and(|l| l <= -self.quiet_below);
            if quiet {
                continue;
            }
            if ts >= self.state.enrolled.as_str() && self.marks.get(clip) == Some(&Mark::Wrong) {
                min = Some(min.map_or(d, |m| m.min(d)));
            }
        }
        Ok(min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Room {
        cfg: Config,
        dir: PathBuf,
        t: f64,
        now: f64,
    }

    impl Room {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("umayado-aging-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut cfg = Config::default();
            cfg.wake.use_calibrated = true;
            let en = Enrollment {
                name: "default".into(),
                phrase: "おーいMuse".into(),
                created: "2026-12-26T00:00:00+09:00".into(),
                sample_rate: 16_000,
                highpass_hz: 100.0,
                model_sha256: String::new(),
                takes: Vec::new(),
                calibrated: None,
            };
            wakeio::save_enrollment(&dir, &en).unwrap();
            let t = begin(&cfg, &dir).unwrap();
            Self {
                cfg,
                dir,
                t,
                now: 0.0,
            }
        }

        fn load(&self) -> Option<Aging> {
            let en = wakeio::load_enrollment(&self.dir).unwrap();
            Aging::load(&self.cfg, &self.dir, &self.dir, &en).unwrap()
        }

        /// 音のある時間を 1 分ずつ進める。
        fn pass(&mut self, a: &mut Aging, minutes: u32) {
            for _ in 0..minutes {
                self.now += 60.0;
                if let Some(t) = a.update(&self.cfg, self.now, 1, self.t).unwrap() {
                    self.t = t;
                }
            }
        }

        fn saved(&self) -> f64 {
            wakeio::load_enrollment(&self.dir)
                .unwrap()
                .calibrated
                .unwrap()
                .threshold
        }

        fn marks(&self, text: &str, at: u64) {
            let p = self.dir.join("marks.tsv");
            std::fs::write(&p, text).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at))
                .unwrap();
        }
    }

    impl Drop for Room {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn stays_strict_until_enough_sound_then_moves_once() {
        let mut r = Room::new("once");
        let strict = r.cfg.wake.provisional_threshold;
        let mut a = r.load().unwrap();
        r.pass(&mut a, 10);
        a.near(r.now, "x.wav", 0.09);
        // 途中で止めても、続きから。
        r.pass(&mut a, 1);
        let mut a = r.load().unwrap();
        r.pass(&mut a, 18);
        assert_eq!((r.t, r.saved()), (strict, strict));
        r.pass(&mut a, 1);
        assert!((r.t - 0.081).abs() < 1e-9);
        assert_eq!(r.saved(), r.t);
        // 終わったあとは、惜しい音があっても動かない。
        a.near(r.now, "y.wav", 0.07);
        r.pass(&mut a, 40);
        assert!((r.t - 0.081).abs() < 1e-9);
        assert_eq!(r.load().unwrap().state.minutes, 30);
    }

    #[test]
    fn a_retry_is_not_room_sound() {
        let mut r = Room::new("retry");
        let mut a = r.load().unwrap();
        a.near(5.0, "real.wav", 0.07);
        a.heard(9.0);
        // 二度目も届かず、三度目で通った。
        a.near(100.0, "real2.wav", 0.08);
        a.near(107.0, "real3.wav", 0.085);
        assert_eq!(a.update(&r.cfg, 112.0, 0, r.t).unwrap(), None);
        a.heard(114.0);
        a.near(200.0, "tv.wav", 0.095);
        a.heard(215.0);
        r.pass(&mut a, 30);
        assert!((r.t - 0.0855).abs() < 1e-9, "{}", r.t);
    }

    #[test]
    fn marks_move_the_threshold_at_any_time() {
        let mut r = Room::new("marks");
        let mut a = r.load().unwrap();
        a.near(0.0, "real.wav", 0.07);
        r.pass(&mut a, 30);
        // 届かなかった呼びかけかもしれないので、仮のしきい値のまま。
        assert_eq!(r.t, r.cfg.wake.provisional_threshold);
        r.marks("real.wav\t本物\n変な行\n", 100);
        r.pass(&mut a, 1);
        assert_eq!(r.t, r.cfg.wake.candidate_threshold * FACTOR);
        std::fs::write(
            r.dir.join("heard.jsonl"),
            "{\"clip\":\"tv.wav\",\"ts\":\"2026-12-26T01:00:00+09:00\",\"distance\":0.05,\"level_db\":-12.0}\n\
             {\"clip\":\"old.wav\",\"ts\":\"2026-12-01T01:00:00+09:00\",\"distance\":0.01}\n",
        )
        .unwrap();
        r.marks("real.wav\t本物\ntv.wav\t違う\nold.wav\t違う\n", 200);
        r.pass(&mut a, 1);
        assert!((r.t - 0.045).abs() < 1e-9);
        // 起動し直しても同じ。
        let mut a = r.load().unwrap();
        r.pass(&mut a, 1);
        assert!((r.saved() - 0.045).abs() < 1e-9);
        // 大きさの線で防げるようになったら、その印では厳しくしない。
        r.cfg.hear.wake_below_enroll_db = 10.0;
        let mut a = r.load().unwrap();
        r.pass(&mut a, 1);
        assert!((r.saved() - r.cfg.wake.candidate_threshold * FACTOR).abs() < 1e-9);
    }

    #[test]
    fn a_new_registration_starts_over() {
        let mut r = Room::new("again");
        let mut a = r.load().unwrap();
        r.pass(&mut a, 30);
        let mut en = wakeio::load_enrollment(&r.dir).unwrap();
        en.created = "2026-12-27T00:00:00+09:00".into();
        wakeio::save_enrollment(&r.dir, &en).unwrap();
        assert!(r.load().unwrap().running());
        // 部屋の音で先に決めた登録では、慣らさない。
        en.calibrated.as_mut().unwrap().aging = false;
        wakeio::save_enrollment(&r.dir, &en).unwrap();
        assert!(r.load().is_none());
    }

    #[test]
    fn only_minutes_with_sound_count() {
        let rate = 16_000;
        let minute = |loud: &dyn Fn(usize) -> bool| -> Vec<f32> {
            (0..rate * 60)
                .map(|i| {
                    let g = if loud(i / rate) { 0.05 } else { 0.001 };
                    if i % 2 == 0 { g } else { -g }
                })
                .collect()
        };
        let mut m = SoundMeter::new(rate as u32);
        assert_eq!(m.push(&minute(&|_| false)), 0);
        assert_eq!(m.push(&minute(&|s| s % 2 == 0)), 1);
        // ずっと同じ大きさの音（換気扇など）や、一度きりの物音は数えない。
        assert_eq!(m.push(&minute(&|_| true)), 0);
        assert_eq!(m.push(&minute(&|s| s == 3)), 0);
    }
}
