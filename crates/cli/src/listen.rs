//! listen（見張りモード）: マイクで常時待ち受け、名前を検出しても何も動かさない。
//! 時刻、スコア、前後の音声だけを専用フォルダに保存する。候補のしきい値までの惜しい音も「候補」として残す。
//!
//! 経路: ALSA 取り込み → SPSC → 16kHz モノラル → 履歴バッファ（生の音）
//!                                           └→ ハイパス → 名前検出（2 秒のバッファを 0.25 秒ずつ）
//! 保存先（既定 data/watch/）:
//!   clips/YYYYMMDD-HHMMSS[-c].wav  検出（-c なし）と候補（-c）の前後の生の音
//!   events.jsonl  検出だけ。~/wake/events.jsonl と同じ形（eventID, ts, text, clip）
//!   watch.jsonl   検出と候補。距離、参照、区間など
//!   stats.jsonl   一定間隔の CPU、メモリ、判定の遅れ、取りこぼし
//!   labeled/      ○×を付けたクリップ（labels.jsonl にあるもの）。自動では消さない
//! clips/ の保存は keep_days 日か max_bytes までにし、古いものから消す。~/wake には書かない。
//! 音声が残せないとき（履歴にない、書けない）も、検出と候補の記録は必ず書く。

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Result, bail};
use serde_json::json;
use umayado_audio::Conditioner;
use umayado_audio::capture::{self, Backend, BufferRequest};
use umayado_audio::wav::MonoWavWriter;
use umayado_core::config::CaptureBackend;
use umayado_core::wake::{Event, EventKind, Step};
use umayado_core::{Config, HighPass, History, spsc};

use crate::collect::names_card_by_number;
use crate::localtime;
use crate::wakeio;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub struct Args<'a> {
    pub device: &'a str,
    pub enroll: &'a Path,
    pub out_dir: Option<&'a Path>,
    /// 指定した秒数で止める（計測用）。
    pub seconds: Option<f64>,
}

/// 判定の遅れの分布（0.1ms 刻み、10 秒まで）。
struct Hist {
    bins: Vec<u32>,
    n: u64,
    max: f64,
}

impl Hist {
    fn new() -> Self {
        Self {
            bins: vec![0; 100_001],
            n: 0,
            max: 0.0,
        }
    }
    fn add(&mut self, ms: f64) {
        let i = ((ms * 10.0).round() as usize).min(self.bins.len() - 1);
        self.bins[i] += 1;
        self.n += 1;
        self.max = self.max.max(ms);
    }
    fn pct(&self, q: f64) -> f64 {
        if self.n == 0 {
            return f64::NAN;
        }
        let target = ((self.n as f64) * q).ceil().max(1.0) as u64;
        let mut acc = 0u64;
        for (i, &c) in self.bins.iter().enumerate() {
            acc += c as u64;
            if acc >= target {
                return i as f64 / 10.0;
            }
        }
        self.max
    }
}

struct Usage {
    cpu_s: f64,
}

fn usage() -> Usage {
    // SAFETY: getrusage は渡した構造体に書き込むだけ。
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    Usage {
        cpu_s: t(ru.ru_utime) + t(ru.ru_stime),
    }
}

fn rss_kb() -> Option<u64> {
    status_kb("VmRSS:")
}

/// 実メモリの最大（カーネルの記録 VmHWM）。
fn hwm_kb() -> Option<u64> {
    status_kb("VmHWM:")
}

fn status_kb(key: &str) -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines()
        .find(|l| l.starts_with(key))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// ○×を付けたクリップの名前（labels.jsonl の clip）。ファイルがなければ空。
fn labeled_names(labels: &Path) -> Result<HashSet<String>> {
    let text = match std::fs::read_to_string(labels) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v.get("clip")?.as_str().map(str::to_string))
        .collect())
}

/// 保存の整理: ○×を付けたクリップを labeled/ に移し、残りのうち keep_days より古いものを消し、
/// 合計が max_bytes を超えたら古いものから消す。labels.jsonl が読めないときは何も消さずにエラーを返す。
/// 返り値は（消した数、消したバイト数、clips/ の残りの合計バイト数）。
pub fn prune(out_dir: &Path, keep_days: f32, max_bytes: u64) -> Result<(usize, u64, u64)> {
    let clips = out_dir.join("clips");
    let kept = out_dir.join("labeled");
    let labeled = labeled_names(&out_dir.join("labels.jsonl"))?;
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    if clips.is_dir() {
        for e in std::fs::read_dir(clips)? {
            let e = e?;
            let p = e.path();
            if p.extension().is_none_or(|x| x != "wav") {
                continue;
            }
            if e.file_name().to_str().is_some_and(|n| labeled.contains(n)) {
                std::fs::create_dir_all(&kept)?;
                let to = kept.join(e.file_name());
                // 同じ名前がもうあれば上書きせず、clips/ に置いたまま残す。
                if !to.exists() {
                    std::fs::rename(&p, &to)?;
                }
                continue;
            }
            let m = e.metadata()?;
            files.push((m.modified()?, m.len(), p));
        }
    }
    files.sort();
    let now = SystemTime::now();
    let max_age = Duration::from_secs_f64(keep_days.max(0.0) as f64 * 86400.0);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    let (mut n, mut bytes) = (0usize, 0u64);
    for (t, len, p) in &files {
        let too_old = now.duration_since(*t).unwrap_or_default() > max_age;
        if too_old || total > max_bytes {
            std::fs::remove_file(p)?;
            total -= len;
            n += 1;
            bytes += len;
        } else {
            break; // 古い順に並んでいるので、ここから先は新しい
        }
    }
    Ok((n, bytes, total))
}

/// 待ち受け中の整理。失敗しても見張りは止めず、警告だけ出す。
fn prune_or_warn(out_dir: &Path, cfg: &Config) -> (usize, u64, Option<u64>) {
    match prune(out_dir, cfg.watch.keep_days, cfg.watch.max_bytes) {
        Ok((n, b, total)) => (n, b, Some(total)),
        Err(e) => {
            eprintln!("警告: 保存の整理に失敗: {e:#}");
            (0, 0, None)
        }
    }
}

/// 保存する音の区間（サンプル位置）。`max_len` を超えるときは古い側を削り、判定の瞬間の前後を必ず残す。
fn clip_range(ev: &Event, pre: u64, post: u64, max_len: u64) -> (u64, u64) {
    let end = ev.end + post;
    let start = ev
        .start
        .saturating_sub(pre)
        .max(end.saturating_sub(max_len));
    (start, end)
}

struct PendingSave {
    ev: Event,
    clip_start: u64,
    clip_end: u64,
    decided_wall: SystemTime,
    latency_ms: f64,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    if names_card_by_number(a.device) {
        bail!(
            "マイクはカード番号ではなく名前で指定する（例 alsa:hw:CARD=UACDemoV10,DEV=0）: {}",
            a.device
        );
    }
    let out_dir = a
        .out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&cfg.watch.out_dir));
    std::fs::create_dir_all(out_dir.join("clips"))?;
    let canon = out_dir.canonicalize()?;
    if let Some(home) = std::env::var_os("HOME") {
        let wake = Path::new(&home).join("wake");
        if canon.starts_with(&wake) {
            bail!("~/wake には書かない: {}", canon.display());
        }
    }
    let (n0, b0, total0) = prune(&out_dir, cfg.watch.keep_days, cfg.watch.max_bytes)?;

    let rate = cfg.features.sample_rate;
    let t_load = Instant::now();
    let (mut det, en, sha) = wakeio::build_detector(cfg, a.enroll)?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1e3;

    let dev = capture::find_input_device(Some(a.device))?;
    let format = capture::choose_format(&dev, rate)?;
    let ch = format.channels as usize;
    let to_frames = |ms: f32| (ms * format.sample_rate as f32 / 1000.0).round() as u32;
    let backend = match cfg.capture.backend {
        CaptureBackend::Alsa => Backend::Alsa,
        CaptureBackend::Cpal => Backend::Cpal,
    };
    let req = BufferRequest {
        period_frames: cfg.capture.period_ms.map(to_frames),
        buffer_frames: cfg.capture.buffer_ms.map(to_frames),
    };
    let spsc_samples = format.sample_rate as usize * ch * cfg.capture.spsc_ms as usize / 1000;
    let (producer, mut consumer) = spsc::channel::<f32>(spsc_samples);
    let mut cond = Conditioner::new(format.sample_rate, format.channels, rate)?;
    let mut hp = HighPass::new(&cfg.highpass, rate)?;
    let pre = (cfg.watch.pre_s as f64 * rate as f64) as u64;
    let post = (cfg.watch.post_s as f64 * rate as f64) as u64;
    // 候補の区間は長くなりうるので、保存する長さには上限を設ける。
    let max_clip = (30.0 * rate as f64) as u64;
    let mut history = History::new((45.0 * rate as f64) as usize);

    // SAFETY: シグナルハンドラーは AtomicBool に書くだけ。
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }

    let cap = capture::start_capture(&dev, format, backend, req, producer)?;
    let counters = cap.counters.clone();
    println!("見張りモード（検出しても何も動かさない）");
    println!(
        "  マイク {}、{} Hz / {} ch、経路 {:?}、周期 {:?} / バッファ {:?} フレーム（採用値）",
        a.device,
        format.sample_rate,
        format.channels,
        cap.backend,
        cap.actual.period_frames,
        cap.actual.buffer_frames
    );
    println!(
        "  登録 {}（{}）、モデル {}…、準備 {load_ms:.0} ms",
        en.name,
        en.takes
            .iter()
            .map(|t| t.style.as_str())
            .collect::<Vec<_>>()
            .join("・"),
        &sha[..12]
    );
    println!(
        "  しきい値 {}（検出）/ {}（候補）、ハイパス {} Hz、保存先 {}",
        cfg.wake.threshold,
        cfg.wake.candidate_threshold,
        cfg.highpass.cutoff_hz,
        out_dir.display()
    );
    println!(
        "  保存は {} 日か {:.1} GB まで（起動時の整理: {n0} 件 {:.1} MB を消した、残り {:.1} MB）",
        cfg.watch.keep_days,
        cfg.watch.max_bytes as f64 / (1u64 << 30) as f64,
        b0 as f64 / 1e6,
        total0 as f64 / 1e6
    );
    println!("  止めるときは Ctrl-C");

    let open = |name: &str| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(out_dir.join(name))
    };
    let mut events_log = open("events.jsonl")?;
    let mut watch_log = open("watch.jsonl")?;
    let mut stats_log = open("stats.jsonl")?;

    let started_wall = SystemTime::now();
    let started = Instant::now();
    let u0 = usage();
    let mut raw = vec![0.0f32; 8192];
    let (mut x16, mut xf) = (Vec::with_capacity(8192), Vec::with_capacity(8192));
    let (mut steps, mut events): (Vec<Step>, Vec<Event>) = (Vec::new(), Vec::new());
    let mut pending: VecDeque<PendingSave> = VecDeque::new();
    let mut lat_all = Hist::new();
    let mut lat_iv = Hist::new();
    let (mut n_det, mut n_cand, mut n_steps) = (0u64, 0u64, 0u64);
    let (mut iv_t, mut iv_cpu, mut iv_steps) = (Instant::now(), u0.cpu_s, 0u64);
    let mut min_dist_iv = f64::INFINITY;
    let mut used_names: VecDeque<String> = VecDeque::new();
    let stats_every = Duration::from_secs_f64(cfg.watch.stats_interval_s.max(1.0) as f64);

    let result: Result<()> = (|| {
        loop {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            if let Some(s) = a.seconds
                && started.elapsed().as_secs_f64() >= s
            {
                break;
            }
            if counters.device_lost.load(Ordering::Relaxed) {
                bail!("マイクが外れた");
            }
            let n = consumer.pop(&mut raw);
            if n == 0 {
                std::thread::sleep(Duration::from_millis(5));
            } else {
                let t_pop = Instant::now();
                let wall = SystemTime::now();
                x16.clear();
                cond.push(&raw[..n], &mut x16)?;
                history.push(&x16);
                xf.clear();
                hp.process_into(&x16, &mut xf);
                let before = steps.len();
                det.push(&xf, &mut steps, &mut events)?;
                let lat = t_pop.elapsed().as_secs_f64() * 1e3;
                let pos_now = det.position();
                let wall_of = |p: u64| {
                    wall.checked_sub(Duration::from_secs_f64(
                        pos_now.saturating_sub(p) as f64 / rate as f64,
                    ))
                    .unwrap_or(wall)
                };
                for s in &steps[before..] {
                    lat_all.add(lat);
                    lat_iv.add(lat);
                    min_dist_iv = min_dist_iv.min(s.distance);
                }
                n_steps += (steps.len() - before) as u64;
                iv_steps += (steps.len() - before) as u64;
                steps.clear();
                for ev in events.drain(..) {
                    let kind = if ev.kind == EventKind::Detection {
                        n_det += 1;
                        "検出"
                    } else {
                        n_cand += 1;
                        "候補"
                    };
                    let decided_wall = wall_of(ev.decided_at);
                    println!(
                        "{} {kind} 距離 {:.4}（参照 {}）",
                        localtime::hms(decided_wall),
                        ev.distance,
                        en.takes[ev.ref_index].style
                    );
                    let (clip_start, clip_end) = clip_range(&ev, pre, post, max_clip);
                    pending.push_back(PendingSave {
                        ev,
                        clip_start,
                        clip_end,
                        decided_wall,
                        latency_ms: lat,
                    });
                }
            }
            // 後ろの音がそろった保存を書く。
            while pending
                .front()
                .is_some_and(|p| p.clip_end <= history.total())
            {
                let p = pending.pop_front().unwrap();
                save(
                    cfg,
                    &out_dir,
                    &history,
                    &p,
                    &en,
                    &sha,
                    &mut used_names,
                    &mut events_log,
                    &mut watch_log,
                )?;
                prune_or_warn(&out_dir, cfg);
            }
            if iv_t.elapsed() >= stats_every {
                let u = usage();
                let dt = iv_t.elapsed().as_secs_f64();
                let (pn, pb, total) = prune_or_warn(&out_dir, cfg);
                let st = consumer.stats();
                let line = json!({
                    "ts": localtime::iso(SystemTime::now()),
                    "uptime_s": started.elapsed().as_secs_f64().round(),
                    "cpu_percent_of_one_core": (u.cpu_s - iv_cpu) / dt * 100.0,
                    "rss_kb": rss_kb(),
                    "max_rss_kb": hwm_kb(),
                    "steps": iv_steps,
                    "decision_ms_p50": lat_iv.pct(0.5),
                    "decision_ms_p95": lat_iv.pct(0.95),
                    "decision_ms_max": lat_iv.max,
                    "min_distance": if min_dist_iv.is_finite() { json!(min_dist_iv) } else { json!(null) },
                    "detections_total": n_det,
                    "candidates_total": n_cand,
                    "xruns": counters.xruns.load(Ordering::Relaxed),
                    "spsc_overruns": st.overrun_events,
                    "spsc_dropped_samples": st.dropped_samples,
                    "pruned_files": pn,
                    "pruned_bytes": pb,
                    "saved_bytes": total,
                });
                writeln!(stats_log, "{line}")?;
                println!(
                    "{} 状態: CPU {:.1}%（1 コア比）、RSS {} KB、判定 中央 {:.1} ms / 95% {:.1} ms、最小距離 {}、検出 {n_det} / 候補 {n_cand}、xrun {} / オーバーラン {}",
                    localtime::hms(SystemTime::now()),
                    (u.cpu_s - iv_cpu) / dt * 100.0,
                    rss_kb().unwrap_or(0),
                    lat_iv.pct(0.5),
                    lat_iv.pct(0.95),
                    if min_dist_iv.is_finite() {
                        format!("{min_dist_iv:.4}")
                    } else {
                        "-".into()
                    },
                    counters.xruns.load(Ordering::Relaxed),
                    st.overrun_events
                );
                iv_t = Instant::now();
                iv_cpu = u.cpu_s;
                iv_steps = 0;
                lat_iv = Hist::new();
                min_dist_iv = f64::INFINITY;
            }
        }
        Ok(())
    })();

    // 止めたときに続いていた候補と、後ろの音が足りない保存も書く（そろっている分だけ）。
    let mut tail = Vec::new();
    det.finish(&mut tail);
    for ev in tail {
        n_cand += 1;
        let wall = SystemTime::now();
        pending.push_back(PendingSave {
            ev,
            clip_start: clip_range(&ev, pre, post, max_clip).0,
            clip_end: history.total(),
            decided_wall: wall,
            latency_ms: f64::NAN,
        });
    }
    for mut p in pending.drain(..) {
        p.clip_end = p.clip_end.min(history.total());
        save(
            cfg,
            &out_dir,
            &history,
            &p,
            &en,
            &sha,
            &mut used_names,
            &mut events_log,
            &mut watch_log,
        )?;
    }
    drop(cap);
    let u = usage();
    let wall = started.elapsed().as_secs_f64();
    let st = consumer.stats();
    let audio_s = history.total() as f64 / rate as f64;
    println!();
    println!(
        "終了: {} から {:.1} 秒（音声 {audio_s:.1} 秒）",
        localtime::hms(started_wall),
        wall
    );
    println!(
        "  CPU {:.2} 秒 / {:.1} 秒 = 1 コアの {:.1}%、実メモリ 最大 {} KB（VmHWM）",
        u.cpu_s - u0.cpu_s,
        wall,
        (u.cpu_s - u0.cpu_s) / wall * 100.0,
        hwm_kb().unwrap_or(0)
    );
    println!(
        "  比較 {n_steps} 回、判定まで（窓の最後の音を受け取ってから）中央 {:.1} ms / 95% {:.1} ms / 99% {:.1} ms / 最大 {:.1} ms",
        lat_all.pct(0.5),
        lat_all.pct(0.95),
        lat_all.pct(0.99),
        lat_all.max
    );
    println!("  検出 {n_det}、候補 {n_cand}");
    println!(
        "  取りこぼし: xrun {} 回、SPSC オーバーラン {} 回（{} サンプル）",
        counters.xruns.load(Ordering::Relaxed),
        st.overrun_events,
        st.dropped_samples
    );
    result
}

#[allow(clippy::too_many_arguments)]
fn save(
    cfg: &Config,
    out_dir: &Path,
    history: &History,
    p: &PendingSave,
    en: &wakeio::Enrollment,
    sha: &str,
    used: &mut VecDeque<String>,
    events_log: &mut impl Write,
    watch_log: &mut impl Write,
) -> Result<()> {
    let rate = cfg.features.sample_rate as f64;
    let mut audio = Vec::new();
    let start = p.clip_start.max(history.oldest());
    let has_audio = history.copy_range(start, p.clip_end, &mut audio) && !audio.is_empty();
    let det = p.ev.kind == EventKind::Detection;
    let base = format!(
        "{}{}",
        localtime::compact(p.decided_wall),
        if det { "" } else { "-c" }
    );
    let mut name = format!("{base}.wav");
    let mut k = 2;
    while used.contains(&name)
        || ["clips", "labeled"]
            .iter()
            .any(|d| out_dir.join(d).join(&name).exists())
    {
        name = format!("{base}-{k}.wav");
        k += 1;
    }
    used.push_back(name.clone());
    if used.len() > 64 {
        used.pop_front();
    }
    // 音声が残せなくても、下の記録は必ず書く（clip は null）。
    let written = if has_audio {
        let path = out_dir.join("clips").join(&name);
        MonoWavWriter::create(&path, rate as u32).and_then(|mut w| {
            w.write(&audio)?;
            w.finalize()
        })
    } else {
        Err(anyhow::anyhow!(
            "保存する音が履歴にない（{start}..{}）",
            p.clip_end
        ))
    };
    let clip = match &written {
        Ok(_) => json!(name),
        Err(e) => {
            eprintln!("警告: 音声を保存できない。記録だけ残す: {e:#}");
            json!(null)
        }
    };
    let id = wakeio::uuid_v4()?;
    let ts = localtime::iso(p.decided_wall);
    if det {
        writeln!(
            events_log,
            "{}",
            json!({"eventID": id, "ts": ts, "text": en.phrase, "clip": clip})
        )?;
    }
    let rel = |s: u64| (s.saturating_sub(start)) as f64 / rate;
    writeln!(
        watch_log,
        "{}",
        json!({
            "eventID": id,
            "ts": ts,
            "text": format!("{} {:.4}", if det { "検出" } else { "候補" }, p.ev.distance),
            "clip": clip,
            "kind": if det { "detect" } else { "candidate" },
            "distance": p.ev.distance,
            "ref": en.takes[p.ev.ref_index].style,
            "threshold": cfg.wake.threshold,
            "candidate_threshold": cfg.wake.candidate_threshold,
            "event_in_clip_s": [rel(p.ev.start), rel(p.ev.end)],
            "event_s": (p.ev.end - p.ev.start) as f64 / rate,
            "clip_truncated": start > p.ev.start,
            "steps": p.ev.steps,
            "decision_latency_ms": if p.latency_ms.is_finite() { json!(p.latency_ms) } else { json!(null) },
            "model_sha256": sha,
            "enroll": en.name,
        })
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hist_percentiles() {
        let mut h = Hist::new();
        for v in 1..=100 {
            h.add(v as f64);
        }
        assert_eq!(h.pct(0.5), 50.0);
        assert_eq!(h.pct(0.95), 95.0);
        assert_eq!(h.max, 100.0);
    }

    #[test]
    fn prune_by_size_removes_oldest_first() {
        let out = test_dir("prune");
        let dir = out.join("clips");
        for (i, name) in ["a.wav", "b.wav", "c.wav"].iter().enumerate() {
            let p = dir.join(name);
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let t = SystemTime::now() - Duration::from_secs(1000 - i as u64 * 100);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        std::fs::write(dir.join("keep.txt"), b"x").unwrap();
        let (n, bytes, total) = prune(&out, 7.0, 250).unwrap();
        assert_eq!((n, bytes, total), (1, 100, 200));
        assert!(!dir.join("a.wav").exists() && dir.join("b.wav").exists());
        // 古すぎるもの（0 日）はすべて消える。wav 以外は触らない。
        let (n, _, total) = prune(&out, 0.0, u64::MAX).unwrap();
        assert_eq!((n, total), (2, 0));
        assert!(dir.join("keep.txt").exists());
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn prune_moves_labeled_clips_and_never_deletes_them() {
        let out = test_dir("labeled");
        for n in ["a.wav", "b.wav", "c.wav"] {
            std::fs::write(out.join("clips").join(n), n).unwrap();
        }
        // 壊れた行や、もうないクリップの行があってもよい。
        std::fs::write(
            out.join("labels.jsonl"),
            "{\"clip\":\"a.wav\",\"label\":\"real\"}\nbroken\n{\"clip\":\"zz.wav\"}\n{\"clip\":\"b.wav\",\"label\":\"false\"}\n",
        )
        .unwrap();
        // b.wav は labeled/ に同名の別物がある。上書きせず clips/ にも残す。
        std::fs::create_dir_all(out.join("labeled")).unwrap();
        std::fs::write(out.join("labeled/b.wav"), "old").unwrap();
        let (n, _, total) = prune(&out, 0.0, 0).unwrap();
        assert_eq!((n, total), (1, 0));
        assert_eq!(std::fs::read(out.join("labeled/a.wav")).unwrap(), b"a.wav");
        assert_eq!(std::fs::read(out.join("labeled/b.wav")).unwrap(), b"old");
        assert!(out.join("clips/b.wav").exists() && !out.join("clips/c.wav").exists());
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn prune_deletes_nothing_when_labels_are_unreadable() {
        let out = test_dir("badlabels");
        std::fs::write(out.join("clips/a.wav"), "a").unwrap();
        std::fs::create_dir_all(out.join("labels.jsonl")).unwrap(); // 読めない
        assert!(prune(&out, 0.0, 0).is_err());
        assert!(out.join("clips/a.wav").exists());
        std::fs::remove_dir_all(&out).unwrap();
    }

    const SR: u64 = 16_000;

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("umayado-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("clips")).unwrap();
        d
    }

    /// start 秒から始まり end 秒で判定した検出。
    fn detection(start: u64, end: u64) -> Event {
        Event {
            kind: EventKind::Detection,
            start: start * SR,
            end: end * SR,
            decided_at: end * SR,
            distance: 0.05,
            ref_index: 0,
            steps: 1,
            level_db: 0.0,
            quiet: false,
        }
    }

    fn lines(b: &[u8]) -> Vec<serde_json::Value> {
        std::str::from_utf8(b)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// 検出を保存し、（保存先、events の行、watch の行）を返す。履歴は listen と同じ 45 秒。
    fn save_after(name: &str, ev: Event, total_s: u64) -> (PathBuf, Vec<u8>, Vec<u8>) {
        let out = test_dir(name);
        let cfg = Config::default();
        let mut h = History::new(45 * SR as usize);
        // 音の値から時刻がわかるようにする（1 秒ごとに 0.001 増える）。
        for s in 0..total_s {
            h.push(&vec![s as f32 * 0.001; SR as usize]);
        }
        let (clip_start, clip_end) = clip_range(&ev, 2 * SR, 2 * SR, 30 * SR);
        let en = wakeio::Enrollment {
            name: "t".into(),
            phrase: "おーいMuse".into(),
            created: String::new(),
            sample_rate: SR as u32,
            highpass_hz: 100.0,
            model_sha256: String::new(),
            takes: vec![wakeio::Take {
                file: String::new(),
                style: "普通".into(),
                crop: [0, 1],
                source: String::new(),
            }],
            calibrated: None,
        };
        let p = PendingSave {
            ev,
            clip_start,
            clip_end,
            decided_wall: SystemTime::now(),
            latency_ms: 1.0,
        };
        let (mut e, mut w) = (Vec::new(), Vec::new());
        let mut used = VecDeque::new();
        save(&cfg, &out, &h, &p, &en, "sha", &mut used, &mut e, &mut w).unwrap();
        (out, e, w)
    }

    #[test]
    fn clip_range_keeps_the_decision() {
        // 短い区間は前後 2 秒を付けて、そのまま残す。
        assert_eq!(
            clip_range(&detection(10, 12), 2 * SR, 2 * SR, 30 * SR),
            (8 * SR, 14 * SR)
        );
        // 録り始めの直後でも負にならない。
        assert_eq!(clip_range(&detection(0, 1), 2 * SR, 2 * SR, 30 * SR).0, 0);
        // 100 秒続いた候補のあとの検出: 終わりから 30 秒を残す。
        assert_eq!(
            clip_range(&detection(10, 110), 2 * SR, 2 * SR, 30 * SR),
            (82 * SR, 112 * SR)
        );
    }

    #[test]
    fn long_candidate_then_detection_is_saved_with_the_decision() {
        // 以前は 28 秒を超えると判定の瞬間が切れ、73 秒を超えると記録ごと消えていた。
        for (name, end) in [("run2", 12u64), ("run40", 50), ("run100", 110)] {
            let (out, e, w) = save_after(name, detection(10, end), end + 2);
            let (e, w) = (lines(&e), lines(&w));
            assert_eq!((e.len(), w.len()), (1, 1));
            let wav = umayado_audio::wav::read_wav(
                &out.join("clips").join(e[0]["clip"].as_str().unwrap()),
            )
            .unwrap();
            let len = wav.samples.len() as u64;
            assert_eq!(len, ((end - 10 + 4) * SR).min(30 * SR));
            // 判定の直前と直後の 1 秒が入っている。
            for (back, sec) in [(3, end - 1), (2, end)] {
                let v = wav.samples[(len - back * SR) as usize + 100];
                assert!((v - sec as f32 * 0.001).abs() < 1e-4, "{name}: {v}");
            }
            // 記録上の終わりもクリップ内の判定の位置を指す。
            let t = w[0]["event_in_clip_s"][1].as_f64().unwrap();
            assert!((t - (len / SR - 2) as f64).abs() < 1e-9);
            assert_eq!(w[0]["event_s"].as_f64().unwrap(), (end - 10) as f64);
            assert_eq!(w[0]["clip_truncated"].as_bool().unwrap(), end > 12);
            std::fs::remove_dir_all(&out).unwrap();
        }
    }

    #[test]
    fn record_survives_missing_audio() {
        // 音が履歴から消えていても、記録は両方に残る。
        let (out, e, w) = save_after("noaudio", detection(10, 12), 200);
        let (e, w) = (lines(&e), lines(&w));
        assert_eq!((e.len(), w.len()), (1, 1));
        assert!(e[0]["clip"].is_null() && w[0]["clip"].is_null());
        assert_eq!(w[0]["kind"], "detect");
        std::fs::remove_dir_all(&out).unwrap();
    }
}
