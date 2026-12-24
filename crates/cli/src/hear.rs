//! hear: 名前を聞き取り、続きの一言を切り出して保存する。
//!
//! 経路: 16kHz モノラル → 履歴バッファ（生の音）
//!                     └→ ハイパス → 名前検出 → 続きの声の切り出し → 履歴から取り出して保存 → 出力先
//! マイクも WAV も `Hearing` に同じ形で渡すので、同じ音なら結果は同じになる。
//! 保存先（既定 data/heard/）:
//!   clips/YYYYMMDD-HHMMSS.wav  名前から言い終わりまでの生の音
//!   clips/…-c.wav              惜しい音（しきい値に少し届かなかった区間）
//!   clips/…-n.wav              名前だけで捨てたときの、名前の前後の音（耳で確かめる用。出力先には渡さない）
//!   heard.jsonl                1 行 1 件。続きがなくて捨てた呼びかけも記録する
//!   near.jsonl                 惜しい音の記録
//!   stats.jsonl                1 分ごとの取りこぼしの数（マイクのときだけ）

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::json;
use umayado_audio::Conditioner;
use umayado_audio::capture::{self, Backend, BufferRequest};
use umayado_audio::wav::MonoWavWriter;
use umayado_core::config::CaptureBackend;
use umayado_core::utterance::Outcome;
use umayado_core::wake::{Event, EventKind, Step};
use umayado_core::{Config, HighPass, History, NameDetector, UtteranceCutter, spsc};

use crate::collect::names_card_by_number;
use crate::hooks::Hooks;
use crate::{dictation, listen, localtime, wakeio};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub struct Args<'a> {
    pub device: Option<&'a str>,
    pub from_wav: &'a [PathBuf],
    pub enroll: &'a Path,
    pub out_dir: Option<&'a Path>,
    pub seconds: Option<f64>,
    pub wav_hooks: bool,
}

/// 1 回の呼びかけの結果。
pub struct Result1 {
    pub outcome: Outcome,
    pub distance: f64,
    pub ref_index: usize,
    /// 続きがあれば、名前から言い終わりまでの生の音。なければ、名前の前後の音（あとで耳で確かめる用）。
    pub audio: Vec<f32>,
}

/// 名前を聞いた、または惜しかった。
pub struct Found {
    pub at: u64,
    pub distance: f64,
    /// 惜しいときの、その区間の生の音。名前を聞いたときは None。
    pub near: Option<Vec<f32>>,
}

/// 名前検出と切り出しをつないだもの。
pub struct Hearing {
    det: NameDetector,
    hp: HighPass,
    cutter: UtteranceCutter,
    history: History,
    ref_len: Vec<u64>,
    rate: u64,
    /// 自分が鳴らした音かもしれない間。名前に反応しない。
    deaf: bool,
    /// 切り出し中の呼びかけ（距離、参照の番号）。
    current: Option<(f64, usize)>,
    hp_buf: Vec<f32>,
    steps: Vec<Step>,
    events: Vec<Event>,
    outs: Vec<Outcome>,
}

impl Hearing {
    pub fn new(cfg: &Config, enroll: &Path) -> Result<(Self, wakeio::Enrollment)> {
        let (det, en, _) = wakeio::build_detector(cfg, enroll)?;
        let rate = cfg.features.sample_rate;
        let ref_len: Vec<u64> = wakeio::reference_segments(cfg, enroll, &en)?
            .iter()
            .map(|s| s.len() as u64)
            .collect();
        let cutter = UtteranceCutter::new(cfg.utterance.clone(), rate);
        let longest = ref_len.iter().max().copied().unwrap_or(0) as usize;
        let cap = (cutter.history_s() as f64 * rate as f64) as usize + longest + rate as usize;
        Ok((
            Self {
                det,
                hp: HighPass::new(&cfg.highpass, rate)?,
                cutter,
                history: History::new(cap),
                ref_len,
                rate: rate as u64,
                deaf: false,
                current: None,
                hp_buf: Vec::new(),
                steps: Vec::new(),
                events: Vec::new(),
                outs: Vec::new(),
            },
            en,
        ))
    }

    /// 続きを話している途中か。
    pub fn in_speech(&self) -> bool {
        self.cutter.in_speech()
    }

    pub fn threshold(&self) -> f64 {
        self.det.config().threshold
    }

    /// 入力の先頭からのサンプル数。
    pub fn position(&self) -> u64 {
        self.history.total()
    }

    /// 16kHz モノラルの生の音を渡す。`found` に、聞いた名前と惜しい音を、`out` に結果を足す。
    pub fn push(
        &mut self,
        x: &[f32],
        found: &mut Vec<Found>,
        out: &mut Vec<Result1>,
    ) -> Result<()> {
        // 渡し方の細かさで結果が変わらないよう、10ms ずつ処理する。
        for x in x.chunks(160) {
            self.history.push(x);
            self.hp_buf.clear();
            self.hp.process_into(x, &mut self.hp_buf);
            self.cutter.push(&self.hp_buf, &mut self.outs);
            self.collect(out)?;
            self.det
                .push(&self.hp_buf, &mut self.steps, &mut self.events)?;
            self.steps.clear();
            for i in 0..self.events.len() {
                let ev = self.events[i];
                if self.cutter.is_active() || self.deaf {
                    continue;
                }
                let mut f = Found {
                    at: ev.decided_at,
                    distance: ev.distance,
                    near: None,
                };
                if ev.kind != EventKind::Detection {
                    let mut x = Vec::new();
                    let start = ev.start.max(self.history.oldest());
                    self.history.copy_range(start, ev.end, &mut x);
                    f.near = Some(x);
                    found.push(f);
                    continue;
                }
                found.push(f);
                self.current = Some((ev.distance, ev.ref_index));
                self.cutter
                    .begin(ev.decided_at, self.ref_len[ev.ref_index], &mut self.outs);
                self.collect(out)?;
            }
            self.events.clear();
        }
        Ok(())
    }

    fn collect(&mut self, out: &mut Vec<Result1>) -> Result<()> {
        for o in self.outs.drain(..) {
            let (distance, ref_index) = self.current.take().context("呼びかけの記録がない")?;
            let mut audio = Vec::new();
            let (start, end) = match o {
                Outcome::Speech { start, end, .. } => (start, end),
                Outcome::Nothing {
                    name_at,
                    decided_at,
                } => {
                    let before = self.ref_len[ref_index] + self.rate;
                    (name_at.saturating_sub(before), decided_at)
                }
            };
            if !self
                .history
                .copy_range(start.max(self.history.oldest()), end, &mut audio)
            {
                bail!("切り出す音が履歴にない（{start}..{end}）");
            }
            out.push(Result1 {
                outcome: o,
                distance,
                ref_index,
                audio,
            });
        }
        Ok(())
    }
}

/// 距離から conf を作る。距離 0 で 1、しきい値ちょうどで 0.5。確率ではない。
fn confidence(distance: f64, threshold: f64) -> f64 {
    (1.0 - distance / (2.0 * threshold)).clamp(0.0, 1.0)
}

/// 結果を保存し、フックに知らせる。
struct Writer<'a> {
    cfg: &'a Config,
    out_dir: PathBuf,
    log: std::fs::File,
    hooks: Hooks,
    /// 同じ呼びかけから出たできごとを結ぶ ID。
    call: String,
    /// speech_start を知らせたか。
    speaking: bool,
    threshold: f64,
    en: wakeio::Enrollment,
    used: VecDeque<String>,
    /// WAV から聞き取った分もフックに知らせるか（試験用）。
    wav_hooks: bool,
}

fn absolute(p: &Path) -> String {
    std::path::absolute(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .display()
        .to_string()
}

fn seconds(n: usize, cfg: &Config) -> f64 {
    n as f64 / cfg.features.sample_rate as f64
}

impl Writer<'_> {
    /// まだ使っていないファイル名（YYYYMMDD-HHMMSS〔-番号〕〔suffix〕.wav）。
    fn clip_name(&mut self, t: SystemTime, suffix: &str) -> String {
        let base = localtime::compact(t);
        let mut name = format!("{base}{suffix}.wav");
        let mut k = 2;
        while self.used.contains(&name) || self.out_dir.join("clips").join(&name).exists() {
            name = format!("{base}-{k}{suffix}.wav");
            k += 1;
        }
        self.used.push_back(name.clone());
        if self.used.len() > 64 {
            self.used.pop_front();
        }
        name
    }

    fn save(&self, name: &str, x: &[f32]) -> Result<PathBuf> {
        let path = self.out_dir.join("clips").join(name);
        let mut w = MonoWavWriter::create(&path, self.cfg.features.sample_rate)?;
        w.write(x)?;
        w.finalize()?;
        Ok(path)
    }

    /// 呼びかけのできごとを、フックに知らせる。
    fn fire(
        &mut self,
        name: &str,
        t: SystemTime,
        source: Option<&str>,
        mut body: serde_json::Value,
    ) {
        if source.is_some() && !self.wav_hooks {
            return;
        }
        body["name"] = json!(self.en.phrase);
        // text は、書き起こし（transcript）では書き起こした文字、ほかでは呼び名。
        body["text"] = json!(self.en.phrase);
        body["threshold"] = json!(self.threshold);
        self.hooks.fire(name, t, body);
    }

    fn append(&self, file: &str, line: &serde_json::Value) -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.out_dir.join(file))?;
        writeln!(f, "{line}")?;
        Ok(())
    }

    /// 聞いた名前を表示する。惜しい音は保存もする。
    fn found(&mut self, f: &Found, t: SystemTime, source: Option<&str>) -> Result<()> {
        let hms = localtime::hms(t);
        let (d, th) = (f.distance, self.threshold);
        let Some(x) = &f.near else {
            println!("{hms} 聞こえた（距離 {d:.3}、しきい値 {th:.3}）");
            self.call = wakeio::uuid_v7(t)?;
            self.speaking = false;
            let body = json!({"callID": self.call, "distance": d, "conf": confidence(d, th)});
            self.fire("wake", t, source, body);
            return Ok(());
        };
        let name = self.clip_name(t, "-c");
        let path = self.save(&name, x)?;
        println!("{hms} 惜しい（距離 {d:.3}、しきい値 {th:.3}）。反応はしない");
        self.append(
            "near.jsonl",
            &json!({
                "ts": localtime::iso(t), "distance": d, "threshold": th, "clip": name,
                "source": source, "at_s": f.at as f64 / self.cfg.features.sample_rate as f64,
            }),
        )?;
        let body = json!({
            "callID": wakeio::uuid_v7(t)?, "distance": d, "conf": confidence(d, th),
            "clip": name, "path": absolute(&path), "length_s": seconds(x.len(), self.cfg),
        });
        self.fire("near", t, source, body);
        Ok(())
    }

    fn write(&mut self, r: &Result1, decided: SystemTime, source: Option<&str>) -> Result<()> {
        let rate = self.cfg.features.sample_rate;
        let sec = |v: u64| v as f64 / rate as f64;
        let ts = localtime::iso(decided);
        let conf = confidence(r.distance, self.threshold);
        let mut line = json!({
            "ts": ts,
            "conf": (conf * 1000.0).round() / 1000.0,
            "distance": r.distance,
            "threshold": self.threshold,
            "ref": self.en.takes[r.ref_index].style,
            "phrase": self.en.phrase,
            "source": source,
            "clip": null,
        });
        match r.outcome {
            Outcome::Nothing { name_at, .. } => {
                let name = self.clip_name(decided, "-n");
                let path = self.save(&name, &r.audio)?;
                let body = json!({
                    "callID": self.call, "distance": r.distance, "conf": conf,
                    "clip": name, "path": absolute(&path), "length_s": seconds(r.audio.len(), self.cfg),
                });
                self.fire("name_only", decided, source, body);
                line["result"] = json!("nothing");
                line["clip"] = json!(name);
                line["name_at_s"] = json!(sec(name_at));
                println!("{}   名前だけなので破棄", localtime::hms(decided));
            }
            Outcome::Speech {
                start,
                end,
                name_at,
                speech_end,
                decided_at,
                truncated,
            } => {
                let name = self.clip_name(decided, "");
                let path = self.save(&name, &r.audio)?;
                line["result"] = json!("speech");
                line["clip"] = json!(name);
                line["length_s"] = json!(sec(end - start));
                line["start_s"] = json!(sec(start));
                line["end_s"] = json!(sec(end));
                line["name_at_s"] = json!(sec(name_at));
                line["speech_end_s"] = json!(sec(speech_end));
                line["decided_at_s"] = json!(sec(decided_at));
                line["truncated"] = json!(truncated);
                println!(
                    "{}   切り出して保存（{:.1}秒{}）{name}",
                    localtime::hms(decided),
                    sec(end - start),
                    if truncated {
                        "、最長で切った"
                    } else {
                        ""
                    }
                );
                // 保存してから知らせる。フックが失敗しても、音は残っている。
                let body = json!({
                    "callID": self.call, "distance": r.distance, "conf": conf,
                    "clip": name, "path": absolute(&path), "length_s": sec(end - start),
                    "speech_s": sec(speech_end.saturating_sub(name_at)), "truncated": truncated,
                });
                self.fire("utterance", decided, source, body);
            }
        }
        writeln!(self.log, "{line}")?;
        Ok(())
    }

    fn prune(&self) {
        let h = &self.cfg.hear;
        if let Err(e) = listen::prune(&self.out_dir, h.keep_days, h.max_bytes) {
            eprintln!("警告: 保存の整理に失敗: {e:#}");
        }
    }
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    let out_dir = a
        .out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&cfg.hear.out_dir));
    std::fs::create_dir_all(out_dir.join("clips"))?;
    let canon = out_dir.canonicalize()?;
    if let Some(home) = std::env::var_os("HOME")
        && canon.starts_with(Path::new(&home).join("wake"))
    {
        bail!("~/wake には書かない: {}", canon.display());
    }
    let (mut hearing, en) = Hearing::new(cfg, a.enroll)?;
    let mut hooks = Hooks::new(&cfg.hook, &out_dir)?;
    if cfg.dictation.enabled {
        println!("書き起こしのモデルを読んでいます…");
        hooks.add_dictation(dictation::worker(cfg)?)?;
    }
    println!(
        "名前「{}」（登録 {} 本）、しきい値 {:.4}、保存先 {}",
        en.phrase,
        en.takes.len(),
        hearing.threshold(),
        out_dir.display()
    );
    for l in hooks.describe() {
        println!("{l}");
    }
    let mut w = Writer {
        cfg,
        log: std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(out_dir.join("heard.jsonl"))?,
        out_dir,
        hooks,
        call: String::new(),
        speaking: false,
        wav_hooks: a.wav_hooks,
        threshold: hearing.threshold(),
        en,
        used: VecDeque::new(),
    };
    w.prune();
    match a.device {
        Some(d) => from_mic(cfg, d, a.enroll, a.seconds, &mut hearing, &mut w),
        None => {
            for p in a.from_wav {
                let (mut h, _) = Hearing::new(cfg, a.enroll)?;
                let mut x = wakeio::read_mono(p, cfg.features.sample_rate)?;
                // ファイルが途中で終わっても決着がつくよう、待ち時間の分だけ無音を足す。
                let pad = cfg
                    .utterance
                    .start_timeout_s
                    .max(cfg.utterance.end_silence_s)
                    + 0.5;
                x.extend(std::iter::repeat_n(
                    0.0,
                    (pad * cfg.features.sample_rate as f32) as usize,
                ));
                println!("{}", p.display());
                let (mut found, mut out) = (Vec::new(), Vec::new());
                h.push(&x, &mut found, &mut out)?;
                let source = p.display().to_string();
                for f in &found {
                    w.found(f, SystemTime::now(), Some(&source))?;
                }
                for r in &out {
                    w.write(r, SystemTime::now(), Some(&source))?;
                }
                w.hooks.poll(SystemTime::now());
            }
            w.hooks.finish(Duration::from_secs(120));
            Ok(())
        }
    }
}

/// マイクを開く。
fn open(
    cfg: &Config,
    device: &str,
) -> Result<(capture::Capture, spsc::Consumer<f32>, Conditioner)> {
    let rate = cfg.features.sample_rate;
    let dev = capture::find_input_device(Some(device))?;
    let format = capture::choose_format(&dev, rate)?;
    let to_frames = |ms: f32| (ms * format.sample_rate as f32 / 1000.0).round() as u32;
    let backend = match cfg.capture.backend {
        CaptureBackend::Alsa => Backend::Alsa,
        CaptureBackend::Cpal => Backend::Cpal,
    };
    let req = BufferRequest {
        period_frames: cfg.capture.period_ms.map(to_frames),
        buffer_frames: cfg.capture.buffer_ms.map(to_frames),
    };
    let n = format.sample_rate as usize * format.channels as usize * cfg.capture.spsc_ms as usize
        / 1000;
    let (producer, consumer) = spsc::channel::<f32>(n);
    let cond = Conditioner::new(format.sample_rate, format.channels, rate)?;
    let cap = capture::start_capture(&dev, format, backend, req, producer)?;
    Ok((cap, consumer, cond))
}

fn from_mic(
    cfg: &Config,
    device: &str,
    enroll: &Path,
    limit_s: Option<f64>,
    hearing: &mut Hearing,
    w: &mut Writer,
) -> Result<()> {
    if names_card_by_number(device) {
        bail!(
            "マイクはカード番号ではなく名前で指定する（例 alsa:hw:CARD=UACDemoV10,DEV=0）: {device}"
        );
    }
    // SAFETY: シグナルハンドラーは AtomicBool に書くだけ。
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    let (mut cap, mut consumer, mut cond) = open(cfg, device)?;
    println!("聞き取り中（止めるときは Ctrl-C）");
    let started = Instant::now();
    let over = || {
        STOP.load(Ordering::SeqCst) || limit_s.is_some_and(|s| started.elapsed().as_secs_f64() >= s)
    };
    w.hooks.poll_switches(SystemTime::now(), true);
    w.hooks.fire(
        "ready",
        SystemTime::now(),
        json!({"device": device, "name": w.en.phrase}),
    );
    let (mut last_stats, mut last_poll) = (started, started);
    let mut raw = vec![0.0f32; 8192];
    let mut x16 = Vec::with_capacity(8192);
    let (mut found, mut out) = (Vec::new(), Vec::new());
    // つなぎ直す前のマイクの分（音の長さ [秒]、xrun、オーバーラン、落としたサンプル）と、知らせた取りこぼし。
    let (mut past, mut told) = ((0.0f64, 0u64, 0u64, 0u64), 0u64);
    let totals = |past: (f64, u64, u64, u64),
                  h: &Hearing,
                  cap: &capture::Capture,
                  c: &spsc::Consumer<f32>| {
        let st = c.stats();
        (
            past.0 + h.position() as f64 / cfg.features.sample_rate as f64,
            past.1 + cap.counters.xruns.load(Ordering::Relaxed),
            past.2 + st.overrun_events,
            past.3 + st.dropped_samples,
        )
    };
    while !over() {
        w.hooks.poll(SystemTime::now());
        if cap.counters.device_lost.load(Ordering::Relaxed) {
            println!(
                "{} マイクが外れた。つながるまで待つ",
                localtime::hms(SystemTime::now())
            );
            w.hooks
                .fire("mic_lost", SystemTime::now(), json!({"device": device}));
            past = totals(past, hearing, &cap, &consumer);
            drop(cap);
            let again = loop {
                if over() {
                    break None;
                }
                w.hooks.poll(SystemTime::now());
                std::thread::sleep(Duration::from_millis(200));
                if last_poll.elapsed() < Duration::from_secs(3) {
                    continue;
                }
                last_poll = Instant::now();
                if let Ok(x) = open(cfg, device) {
                    break Some(x);
                }
            };
            // 途切れた音をつなげて聞かないよう、初めから作り直す。
            *hearing = Hearing::new(cfg, enroll)?.0;
            let Some(x) = again else {
                w.hooks
                    .fire("stopping", SystemTime::now(), json!({"reason": "mic_lost"}));
                w.hooks.finish(Duration::from_secs(10));
                bail!("マイクが外れたまま終わった");
            };
            (cap, consumer, cond) = x;
            println!(
                "{} マイクが戻った。聞き取り中",
                localtime::hms(SystemTime::now())
            );
            w.hooks
                .fire("mic_back", SystemTime::now(), json!({"device": device}));
            continue;
        }
        if last_poll.elapsed() >= Duration::from_secs(1) {
            last_poll = Instant::now();
            let now = SystemTime::now();
            w.hooks.poll_switches(now, false);
            let t = totals(past, hearing, &cap, &consumer);
            if t.1 + t.2 > told {
                told = t.1 + t.2;
                println!(
                    "{} 音を取りこぼした（xrun {} 回、オーバーラン {} 回）",
                    localtime::hms(now),
                    t.1,
                    t.2
                );
                w.hooks.fire(
                    "audio_lost",
                    now,
                    json!({"xruns": t.1, "overruns": t.2, "dropped_samples": t.3}),
                );
            }
        }
        if last_stats.elapsed() >= Duration::from_secs(60) {
            last_stats = Instant::now();
            let now = SystemTime::now();
            let t = totals(past, hearing, &cap, &consumer);
            w.append(
                "stats.jsonl",
                &json!({
                    "ts": localtime::iso(now), "audio_s": t.0, "xruns": t.1,
                    "spsc_overruns": t.2, "spsc_dropped_samples": t.3,
                }),
            )?;
            w.hooks.fire(
                "heartbeat",
                now,
                json!({"audio_s": t.0, "xruns": t.1, "overruns": t.2, "dropped_samples": t.3}),
            );
            w.prune();
        }
        let n = consumer.pop(&mut raw);
        if n == 0 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        x16.clear();
        cond.push(&raw[..n], &mut x16)?;
        hearing.deaf = w.hooks.is_muted();
        hearing.push(&x16, &mut found, &mut out)?;
        for f in found.drain(..) {
            w.found(&f, SystemTime::now(), None)?;
        }
        if hearing.in_speech() && !w.speaking {
            w.speaking = true;
            let body = json!({"callID": w.call});
            w.fire("speech_start", SystemTime::now(), None, body);
        }
        for r in out.drain(..) {
            w.write(&r, SystemTime::now(), None)?;
            w.prune();
        }
    }
    let t = totals(past, hearing, &cap, &consumer);
    w.hooks
        .fire("stopping", SystemTime::now(), json!({"reason": "stop"}));
    w.hooks.finish(Duration::from_secs(10));
    println!(
        "終了: 音声 {:.1} 秒、xrun {} 回、SPSC オーバーラン {} 回（{} サンプル）",
        t.0, t.1, t.2, t.3
    );
    Ok(())
}
