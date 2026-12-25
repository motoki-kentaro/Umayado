//! calibrate: ふだんの音（テレビ、生活音）から、登録ごとのしきい値を決める。
//!
//! しきい値 = ふだんの音の中で登録音にいちばん近かった距離 × 0.9。結果は enroll.json に書く。
//! ふだんの音に本物の呼びかけが混ざっていると、しきい値が必要以上に低くなる。いちばん近かった所を
//! 時刻つきで出すので、聞いて本物だったら --exclude で除く。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use umayado_core::{Config, HighPass};

use crate::localtime;
use crate::wakeio::{self, Calibrated};

/// 最小距離に掛ける余裕。
pub const FACTOR: f64 = 0.9;
/// これより短いふだんの音で決めたら注意を出す [分]。
pub const MIN_MINUTES: f64 = 30.0;

/// 「ファイル名:開始-終了」（秒）。
pub fn parse_span(s: &str) -> Result<(String, f64, f64)> {
    let (f, r) = s.rsplit_once(':').context("「ファイル名:開始-終了」の形")?;
    let (a, b) = r.split_once('-').context("「ファイル名:開始-終了」の形")?;
    let (a, b): (f64, f64) = (a.parse()?, b.parse()?);
    if a >= b {
        bail!("範囲が逆: {s}");
    }
    Ok((f.to_string(), a, b))
}

pub fn run(cfg: &Config, enroll: &Path, wavs: &[PathBuf], exclude: &[String]) -> Result<()> {
    let spans = exclude
        .iter()
        .map(|s| parse_span(s))
        .collect::<Result<Vec<_>>>()?;
    for (f, _, _) in &spans {
        if !wavs.iter().any(|w| w.ends_with(f)) {
            bail!("--exclude のファイルが入力にない: {f}");
        }
    }
    let all = scan(cfg, enroll, wavs)?;
    let found = without(cfg, &all, wavs, &spans);
    if found.is_empty() {
        bail!("調べる音がない");
    }
    let minutes = minutes(cfg, &found);
    println!("ふだんの音 {} 本、{minutes:.1} 分", wavs.len());
    println!("登録した名前に近かった所（聞いて本物の呼びかけなら --exclude で除く）:");
    let mut shown: Vec<&Near> = Vec::new();
    for f in &found {
        if shown.iter().any(|s| s.1 == f.1 && (s.2 - f.2).abs() < 3.0) {
            continue;
        }
        println!(
            "  距離 {:.4}  {}  {:.1}〜{:.1} 秒",
            f.0,
            wavs[f.1].display(),
            (f.2 - cfg.wake.buffer_s as f64).max(0.0),
            f.2
        );
        shown.push(f);
        if shown.len() == 5 {
            break;
        }
    }
    if minutes < MIN_MINUTES {
        println!("⚠ ふだんの音が {minutes:.1} 分しかない。{MIN_MINUTES} 分以上で決めるのがよい");
    }
    save(cfg, enroll, &found, exclude)?;
    Ok(())
}

/// （距離、ファイルの番号、窓の末尾 [秒]）
pub type Near = (f64, usize, f64);

pub fn minutes(cfg: &Config, found: &[Near]) -> f64 {
    found.len() as f64 * cfg.wake.slide_s as f64 / 60.0
}

/// 除く所に掛かる窓を外す。
pub fn without(
    cfg: &Config,
    all: &[Near],
    wavs: &[PathBuf],
    spans: &[(String, f64, f64)],
) -> Vec<Near> {
    let window = cfg.wake.buffer_s as f64;
    all.iter()
        .filter(|(_, i, t)| {
            !spans
                .iter()
                .any(|(f, a, b)| wavs[*i].ends_with(f) && t > a && t - window < *b)
        })
        .copied()
        .collect()
}

/// 計算の進み具合。遅い機械では 10 分を超えるので、止まっていないことと残りの目安を出す。
struct Progress {
    /// ファイルごとの大きさ（音の長さの代わり）と、済んだ割合。
    files: Vec<(f64, f64)>,
    /// 数え始めた時刻と、そのときに済んでいた割合。
    start: Instant,
    base: f64,
    /// 次に知らせる時刻。None なら知らせない（録りながら計算しているあいだ）。
    next: Option<Instant>,
}

/// 最初に知らせるまでと、その後の間隔。
const PROGRESS_FIRST: Duration = Duration::from_secs(10);
const PROGRESS_EVERY: Duration = Duration::from_secs(30);

impl Progress {
    fn done(&self) -> f64 {
        let total: f64 = self.files.iter().map(|f| f.0).sum();
        self.files.iter().map(|f| f.0 * f.1).sum::<f64>() / total
    }

    /// ここから先を知らせる。
    fn show(&mut self, now: Instant) {
        self.start = now;
        self.base = if self.files.is_empty() {
            0.0
        } else {
            self.done()
        };
        self.next = Some(now + PROGRESS_FIRST);
    }

    /// `i` 番のファイルが `part`（0〜1）まで済んだ。知らせる時なら、その 1 行を返す。
    fn update(&mut self, i: usize, part: f64, now: Instant) -> Option<String> {
        self.files[i].1 = part.min(1.0);
        if self.next.is_none_or(|t| now < t) {
            return None;
        }
        let done = self.done();
        if !(done > self.base && done < 1.0) {
            return None;
        }
        self.next = Some(now + PROGRESS_EVERY);
        let left = (now - self.start).as_secs_f64() * (1.0 - done) / (done - self.base);
        let left = if left < 60.0 {
            "1 分以内".to_string()
        } else {
            format!("約 {:.0} 分", left / 60.0)
        };
        Some(format!("  計算中 {:.0}%（残り {left}）", done * 100.0))
    }
}

struct Work {
    wavs: Vec<PathBuf>,
    /// 次に計算するファイル。
    next: usize,
    /// もう増えない。
    closed: bool,
    found: Vec<Near>,
    progress: Progress,
}

struct Shared {
    cfg: Config,
    enroll: PathBuf,
    work: Mutex<Work>,
    changed: Condvar,
}

impl Shared {
    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap()
    }
}

/// 全部の窓の距離を、裏で計算する。録りながらでも、録り終えたファイルから順に渡せる。
pub struct Scanner {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<Result<()>>>,
}

impl Scanner {
    pub fn start(cfg: &Config, enroll: &Path) -> Self {
        let mut cfg = cfg.clone();
        cfg.wake.use_calibrated = false;
        let mut s = Self {
            shared: Arc::new(Shared {
                cfg,
                enroll: enroll.to_path_buf(),
                work: Mutex::new(Work {
                    wavs: Vec::new(),
                    next: 0,
                    closed: false,
                    found: Vec::new(),
                    progress: Progress {
                        files: Vec::new(),
                        start: Instant::now(),
                        base: 0.0,
                        next: None,
                    },
                }),
                changed: Condvar::new(),
            }),
            workers: Vec::new(),
        };
        s.spawn();
        s
    }

    fn spawn(&mut self) {
        let shared = self.shared.clone();
        self.workers.push(std::thread::spawn(move || {
            // SAFETY: このスレッドの優先度を下げるだけ。録音や見張り役の邪魔をしない。失敗しても困らない。
            unsafe {
                let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
                libc::setpriority(libc::PRIO_PROCESS, tid, 10);
            }
            run_worker(&shared)
        }));
    }

    /// 書き終えたファイルを足す。
    pub fn push(&self, wav: PathBuf) {
        let size = std::fs::metadata(&wav).map_or(0.0, |m| m.len() as f64);
        let mut w = self.shared.work();
        w.wavs.push(wav);
        w.progress.files.push((size, 0.0));
        self.shared.changed.notify_all();
    }

    /// 残りを計算し終えるまで待ち、ファイルの一覧と、全部の窓を近い順に返す。
    pub fn finish(mut self) -> Result<(Vec<PathBuf>, Vec<Near>)> {
        let left = {
            let mut w = self.shared.work();
            w.closed = true;
            w.progress.show(Instant::now());
            self.shared.changed.notify_all();
            w.wavs.len() - w.next
        };
        // 見張り役などの邪魔をしないよう、2 つまで。
        if left > 1 {
            self.spawn();
        }
        for h in self.workers.drain(..) {
            h.join().expect("計算のスレッドが落ちた")?;
        }
        let mut w = self.shared.work();
        let mut found = std::mem::take(&mut w.found);
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok((std::mem::take(&mut w.wavs), found))
    }
}

fn run_worker(s: &Shared) -> Result<()> {
    let rate = s.cfg.features.sample_rate;
    let (mut det, _, _) = wakeio::build_detector(&s.cfg, &s.enroll)?;
    det.set_reset_on_detect(false);
    loop {
        let (i, p) = {
            let mut w = s.work();
            while w.next == w.wavs.len() && !w.closed {
                w = s.changed.wait(w).unwrap();
            }
            let i = w.next;
            let Some(p) = w.wavs.get(i).cloned() else {
                return Ok(());
            };
            w.next += 1;
            (i, p)
        };
        let x = wakeio::read_mono(&p, rate)?;
        let mut hp = HighPass::new(&s.cfg.highpass, rate)?;
        det.reset();
        let (mut buf, mut steps, mut ev) = (Vec::new(), Vec::new(), Vec::new());
        for (k, c) in x.chunks(rate as usize).enumerate() {
            buf.clear();
            hp.process_into(c, &mut buf);
            det.push(&buf, &mut steps, &mut ev)?;
            let part = ((k + 1) * rate as usize) as f64 / x.len() as f64;
            let line = s.work().progress.update(i, part, Instant::now());
            if let Some(l) = line {
                println!("{l}");
            }
        }
        s.work().found.extend(
            steps
                .iter()
                .map(|t| (t.distance, i, t.end as f64 / rate as f64)),
        );
    }
}

/// 全部の窓の距離を、近い順に返す。
pub fn scan(cfg: &Config, enroll: &Path, wavs: &[PathBuf]) -> Result<Vec<Near>> {
    let s = Scanner::start(cfg, enroll);
    for w in wavs {
        s.push(w.clone());
    }
    Ok(s.finish()?.1)
}

/// しきい値。最小距離 × 0.9。ただし設定の上限を超えない。
pub fn threshold(cfg: &Config, min: f64) -> f64 {
    (min * FACTOR).min(cfg.wake.max_threshold)
}

/// しきい値を決めて、登録に書く。`found` は近い順。
pub fn save(cfg: &Config, enroll: &Path, found: &[Near], exclude: &[String]) -> Result<f64> {
    let min = found.first().context("調べる音がない")?.0;
    let threshold = threshold(cfg, min);
    let mut en = wakeio::load_enrollment(enroll)?;
    en.calibrated = Some(Calibrated {
        threshold,
        min_distance: min,
        factor: FACTOR,
        match_mode: cfg.wake.match_mode,
        minutes: minutes(cfg, found),
        created: localtime::iso(SystemTime::now()),
        excluded: exclude.to_vec(),
    });
    let p = enroll.join("enroll.json");
    let tmp = enroll.join("enroll.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&en)?)?;
    std::fs::rename(&tmp, &p)?;
    println!(
        "しきい値 {threshold:.5}（最小距離 {min:.5} × {FACTOR}{}）を {} に書いた",
        if threshold < min * FACTOR {
            "、上限で止めた"
        } else {
            ""
        },
        p.display()
    );
    Ok(threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_is_capped() {
        let cfg = Config::default();
        assert!((threshold(&cfg, 0.1) - 0.09).abs() < 1e-12);
        // 静かな部屋（いちばん近い音でも遠い）では、上限で止める。
        assert_eq!(threshold(&cfg, 0.3), cfg.wake.max_threshold);
    }

    #[test]
    fn progress_shows_share_and_time_left() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut p = Progress {
            files: vec![(300.0, 0.0), (100.0, 0.0)],
            start: t0,
            base: 0.0,
            next: None,
        };
        // 録りながら計算しているあいだは、黙っている。
        assert_eq!(p.update(1, 0.0, at(60)), None);
        p.show(t0);
        assert_eq!(p.update(1, 0.5, at(5)), None);
        // 400 のうち 100 が済んだ。60 秒かかったので、残りは 3 分。
        assert_eq!(
            p.update(1, 1.0, at(60)).unwrap(),
            "  計算中 25%（残り 約 3 分）"
        );
        assert_eq!(p.update(0, 0.5, at(70)), None);
        assert_eq!(
            p.update(0, 0.9, at(100)).unwrap(),
            "  計算中 92%（残り 1 分以内）"
        );
        assert_eq!(p.update(0, 1.0, at(200)), None);

        // 録りながら半分済んでいたなら、残りは、そのあとの速さで見積もる。
        let mut p = Progress {
            files: vec![(100.0, 1.0), (100.0, 0.0)],
            start: t0,
            base: 0.0,
            next: None,
        };
        p.show(at(1000));
        assert_eq!(
            p.update(1, 0.25, at(1060)).unwrap(),
            "  計算中 62%（残り 約 3 分）"
        );
    }

    #[test]
    fn excluded_windows() {
        let cfg = Config::default();
        let wavs = vec![PathBuf::from("x/a.wav"), PathBuf::from("x/b.wav")];
        let all = [(0.01, 0, 5.0), (0.02, 1, 5.0), (0.03, 0, 9.0)];
        let got = without(&cfg, &all, &wavs, &[("a.wav".into(), 4.0, 6.0)]);
        assert_eq!(got, vec![(0.02, 1, 5.0), (0.03, 0, 9.0)]);
    }

    #[test]
    fn spans() {
        assert_eq!(
            parse_span("a.wav:1.5-3").unwrap(),
            ("a.wav".into(), 1.5, 3.0)
        );
        for bad in ["a.wav", "a.wav:3-1", "a.wav:x-2"] {
            assert!(parse_span(bad).is_err());
        }
    }
}
