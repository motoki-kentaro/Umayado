//! detect: WAV に名前検出を掛ける（listen と同じ経路: 16kHz モノラル → ハイパス → 検出器）。
//!
//! ほかの実装との照合用に、各比較の距離（--trace）と
//! 検出・候補（--json）を書ける。ファイルごとに検出器の状態を初めに戻す。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;
use serde_json::json;
use umayado_core::wake::{Event, EventKind, Step};
use umayado_core::{Config, HighPass};

use crate::wakeio;

pub struct Args<'a> {
    pub wavs: &'a [PathBuf],
    pub enroll: &'a Path,
    pub trace: Option<&'a Path>,
    pub json: Option<&'a Path>,
    pub no_reset: bool,
    pub quiet: bool,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    let t_load = Instant::now();
    let (mut det, en, sha) = wakeio::build_detector(cfg, a.enroll)?;
    let load_time = t_load.elapsed();
    det.set_reset_on_detect(!a.no_reset);
    let rate = cfg.features.sample_rate as f64;
    println!(
        "登録 {}（{}）、参照のフレーム数 {:?}、モデル {}…、読み込み {:.0} ms",
        en.name,
        en.takes
            .iter()
            .map(|t| t.style.as_str())
            .collect::<Vec<_>>()
            .join("・"),
        det.references().frames(),
        &sha[..12],
        load_time.as_secs_f64() * 1e3
    );
    println!(
        "しきい値 {} / 候補 {}、バッファ {} 秒 / ずらし {} 秒、正規化 {}",
        cfg.wake.threshold,
        cfg.wake.candidate_threshold,
        cfg.wake.buffer_s,
        cfg.wake.slide_s,
        cfg.wake.normalize
    );
    let mut trace = BTreeMap::new();
    let mut results = Vec::new();
    let (mut total_steps, mut total_time, mut total_audio) = (0usize, 0.0f64, 0.0f64);
    let mut step_times: Vec<f64> = Vec::new();
    for p in a.wavs {
        let x = wakeio::read_mono(p, cfg.features.sample_rate)?;
        let mut hp = HighPass::new(&cfg.highpass, cfg.features.sample_rate)?;
        det.reset();
        let (mut steps, mut events): (Vec<Step>, Vec<Event>) = (Vec::new(), Vec::new());
        // マイクと同じく、20ms ずつ渡す。
        let chunk = (rate * 0.02) as usize;
        let mut buf = Vec::with_capacity(chunk);
        let t0 = Instant::now();
        for c in x.chunks(chunk) {
            buf.clear();
            hp.process_into(c, &mut buf);
            let before = steps.len();
            let ts = Instant::now();
            det.push(&buf, &mut steps, &mut events)?;
            if steps.len() > before {
                step_times.push(ts.elapsed().as_secs_f64() / (steps.len() - before) as f64);
            }
        }
        det.finish(&mut events);
        let dt = t0.elapsed().as_secs_f64();
        total_steps += steps.len();
        total_time += dt;
        total_audio += x.len() as f64 / rate;
        let n_det = events
            .iter()
            .filter(|e| e.kind == EventKind::Detection)
            .count();
        if !a.quiet {
            println!(
                "{}: {:.1} 秒、検出 {n_det}、候補 {}",
                p.display(),
                x.len() as f64 / rate,
                events.len() - n_det
            );
            for e in &events {
                println!(
                    "  {} {:7.2}〜{:7.2} 秒  距離 {:.4}（参照 {}）",
                    if e.kind == EventKind::Detection {
                        "検出"
                    } else {
                        "候補"
                    },
                    e.start as f64 / rate,
                    e.end as f64 / rate,
                    e.distance,
                    en.takes[e.ref_index].style
                );
            }
        }
        let key = p.display().to_string();
        trace.insert(
            key.clone(),
            steps
                .iter()
                .map(|s| json!([s.end as f64 / rate, s.distance]))
                .collect::<Vec<_>>(),
        );
        results.push(json!({
            "wav": key,
            "events": events.iter().map(|e| json!({
                "kind": if e.kind == EventKind::Detection { "detect" } else { "candidate" },
                "start": e.start as f64 / rate,
                "end": e.end as f64 / rate,
                "t": e.decided_at as f64 / rate,
                "distance": e.distance,
                "ref": en.takes[e.ref_index].style,
                "steps": e.steps,
                "level_db": e.level_db,
                "quiet": e.quiet,
            })).collect::<Vec<_>>(),
        }));
    }
    step_times.sort_by(|a, b| a.total_cmp(b));
    let pct = |q: f64| -> f64 {
        if step_times.is_empty() {
            return f64::NAN;
        }
        step_times[((step_times.len() - 1) as f64 * q).round() as usize] * 1e3
    };
    println!(
        "処理: 音声 {total_audio:.1} 秒に {total_time:.2} 秒（実時間比 {:.3}）、比較 {total_steps} 回、1 回 中央 {:.1} ms / 95% {:.1} ms / 最大 {:.1} ms",
        total_time / total_audio.max(1e-9),
        pct(0.5),
        pct(0.95),
        pct(1.0)
    );
    if let Some(t) = a.trace {
        std::fs::write(t, serde_json::to_string(&trace)?)?;
        println!("距離の記録: {}", t.display());
    }
    if let Some(j) = a.json {
        let doc = json!({
            "detector": "umayado-embedding",
            "params": {
                "threshold": cfg.wake.threshold,
                "candidate_threshold": cfg.wake.candidate_threshold,
                "buffer": cfg.wake.buffer_s,
                "slide": cfg.wake.slide_s,
                "normalize": cfg.wake.normalize,
                "reset_on_detect": !a.no_reset,
                "model_sha256": sha,
                "enroll": a.enroll.display().to_string(),
            },
            "results": results,
        });
        std::fs::write(j, serde_json::to_string_pretty(&doc)?)?;
        println!("検出の記録: {}", j.display());
    }
    Ok(())
}
