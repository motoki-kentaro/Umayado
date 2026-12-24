//! calibrate: ふだんの音（テレビ、生活音）から、登録ごとのしきい値を決める。
//!
//! しきい値 = ふだんの音の中で登録音にいちばん近かった距離 × 0.9。結果は enroll.json に書く。
//! ふだんの音に本物の呼びかけが混ざっていると、しきい値が必要以上に低くなる。いちばん近かった所を
//! 時刻つきで出すので、聞いて本物だったら --exclude で除く。

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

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

/// 全部の窓の距離を、近い順に返す。
pub fn scan(cfg: &Config, enroll: &Path, wavs: &[PathBuf]) -> Result<Vec<Near>> {
    let mut cfg = cfg.clone();
    cfg.wake.use_calibrated = false;
    let rate = cfg.features.sample_rate;
    let next = Mutex::new(0usize);
    let found = Mutex::new(Vec::<Near>::new());
    let work = || -> Result<()> {
        let (mut det, _, _) = wakeio::build_detector(&cfg, enroll)?;
        det.set_reset_on_detect(false);
        loop {
            let i = {
                let mut n = next.lock().unwrap();
                *n += 1;
                *n - 1
            };
            let Some(p) = wavs.get(i) else {
                return Ok(());
            };
            let x = wakeio::read_mono(p, rate)?;
            let mut hp = HighPass::new(&cfg.highpass, rate)?;
            det.reset();
            let (mut buf, mut steps, mut ev) = (Vec::new(), Vec::new(), Vec::new());
            for c in x.chunks(rate as usize) {
                buf.clear();
                hp.process_into(c, &mut buf);
                det.push(&buf, &mut steps, &mut ev)?;
            }
            let mut out = found.lock().unwrap();
            for s in steps {
                out.push((s.distance, i, s.end as f64 / rate as f64));
            }
        }
    };
    // 見張り役などの邪魔をしないよう、2 つまで。
    std::thread::scope(|s| -> Result<()> {
        let hs: Vec<_> = (0..wavs.len().min(2)).map(|_| s.spawn(work)).collect();
        for h in hs {
            h.join().expect("計算のスレッドが落ちた")?;
        }
        Ok(())
    })?;
    let mut found = found.into_inner().unwrap();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(found)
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
