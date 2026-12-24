//! 録音補助（開発者専用）。台本を1文ずつ表示し、録った音声と条件を保存する。
//!
//! - Enter で録音開始、もう一度 Enter で停止。停止後に r=録り直し、Enter=保存して次へ
//! - 録音前に s=飛ばす、いつでも q=中断。同じ日に再び起動すると続きから始まる
//! - 前後に余白（既定1秒）を付ける。取り込みは起動中ずっと動かし、直前の余白は手元の小さな履歴から取る
//! - 保存先: data/collect/<用途>/<論理日付>/ の WAV と manifest.jsonl（1行1件）
//!
//! 用途は設定の tuning_dates で決まる（その日は調整用、ほかの日は最終評価用）。

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use umayado_audio::Conditioner;
use umayado_audio::capture::{self, Backend, BufferRequest};
use umayado_audio::wav::MonoWavWriter;
use umayado_core::config::CaptureBackend;
use umayado_core::spsc;
use umayado_core::{Config, HighPass, HighPassConfig};

use crate::localtime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 登録用（試験には使わない）
    Enroll,
    /// 本物の呼びかけ
    Wake,
    /// 紛らわしい言葉
    Confusable,
    /// 独り言
    Monologue,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Kind::Enroll => "enroll",
            Kind::Wake => "wake",
            Kind::Confusable => "confusable",
            Kind::Monologue => "monologue",
        }
    }
    fn ja(self) -> &'static str {
        match self {
            Kind::Enroll => "登録用",
            Kind::Wake => "本物",
            Kind::Confusable => "紛らわしい言葉",
            Kind::Monologue => "独り言",
        }
    }
}

struct Item {
    id: String,
    text: String,
    kind: Kind,
    distance: String,
    style: String,
    tv: bool,
}

fn script() -> Vec<Item> {
    let mut v = Vec::new();
    let a = [
        ("机", "普通", false),
        ("3m", "普通", false),
        ("机", "だるそう", false),
        ("机", "普通", true),
    ];
    let mut n = 0;
    for (distance, style, tv) in a {
        for _ in 0..5 {
            n += 1;
            v.push(Item {
                id: format!("A{n:02}"),
                text: "おーいMuse".into(),
                kind: Kind::Wake,
                distance: distance.into(),
                style: style.into(),
                tv,
            });
        }
    }
    let b = [
        "多いですね",
        "その上で多い",
        "おーい、みんな",
        "おーい、水とって",
        "Museの話だけど",
        "Museに聞いて",
        "ミュージック流して",
        "ニュース見た",
        "おい、見ろよ",
        "多い、ミュージシャン",
        "遠いニュース",
        "オーディション",
        "小泉氏",
        "大井町",
        "青い水",
        "おーい、お茶",
        "ムーミン",
        "ミュート",
        "スムーズだね",
        "おーい、ミュウ",
    ];
    for (i, text) in b.into_iter().enumerate() {
        v.push(Item {
            id: format!("B{:02}", i + 1),
            text: text.into(),
            kind: Kind::Confusable,
            distance: "机".into(),
            style: "普通".into(),
            tv: false,
        });
    }
    v.push(Item {
        id: "C01".into(),
        text: "（独り言を自由に）".into(),
        kind: Kind::Monologue,
        distance: "机".into(),
        style: "普通".into(),
        tv: false,
    });
    v
}

/// 台本を TSV から読む（ID、種類、距離、話し方、テレビ、言葉。`#` の行は飛ばす）。
fn parse_script(text: &str) -> Result<Vec<Item>> {
    let mut v: Vec<Item> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        let [id, kind, distance, style, tv, text] = f[..] else {
            bail!("台本の {} 行目: 項目が 6 つない", n + 1);
        };
        let kind = [Kind::Enroll, Kind::Wake, Kind::Confusable, Kind::Monologue]
            .into_iter()
            .find(|k| k.key() == kind)
            .with_context(|| format!("台本の {} 行目: 種類が違う: {kind}", n + 1))?;
        let tv = match tv {
            "あり" => true,
            "なし" => false,
            _ => bail!("台本の {} 行目: テレビは「あり」か「なし」", n + 1),
        };
        // ID は WAV のファイル名になる。
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
            bail!("台本の {} 行目: ID は英数字だけ: {id}", n + 1);
        }
        if v.iter().any(|i| i.id == id) {
            bail!("台本の {} 行目: ID が重なっている: {id}", n + 1);
        }
        v.push(Item {
            id: id.into(),
            text: text.into(),
            kind,
            distance: distance.into(),
            style: style.into(),
            tv,
        });
    }
    if v.is_empty() {
        bail!("台本が空");
    }
    Ok(v)
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn json_num(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.2}")
    } else {
        "null".into()
    }
}

/// manifest.jsonl の各行は `{"item":"A01","status":"kept",...` で始まる（この順で書く）。
fn load_progress(manifest: &Path) -> (HashSet<String>, HashSet<String>) {
    let mut kept = HashSet::new();
    let mut skipped = HashSet::new();
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return (kept, skipped);
    };
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("{\"item\":\"") else {
            continue;
        };
        let Some((item, rest)) = rest.split_once('"') else {
            continue;
        };
        if rest.starts_with(",\"status\":\"kept\"") {
            kept.insert(item.to_string());
            skipped.remove(item);
        } else if rest.starts_with(",\"status\":\"skipped\"") && !kept.contains(item) {
            skipped.insert(item.to_string());
        }
    }
    (kept, skipped)
}

#[derive(Debug)]
enum Phase {
    Idle,
    Recording,
    PostRoll { left: usize },
    Done,
}

struct Shared {
    phase: Phase,
    preroll: VecDeque<f32>,
    take: Vec<f32>,
    /// 録音中に観測したデバイスの生サンプルのピーク（0〜1）。
    raw_peak: f32,
}

pub(crate) struct Recorder {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<Result<()>>>,
    counters: Arc<capture::CaptureCounters>,
    overruns: Box<dyn Fn() -> u64 + Send>,
    pad: usize,
    _cap: capture::Capture,
}

impl Recorder {
    pub(crate) fn start(cfg: &Config, dev: &cpal::Device) -> Result<(Self, String)> {
        let target = cfg.capture.target_rate;
        let format = capture::choose_format(dev, target)?;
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
        let mut cond = Conditioner::new(format.sample_rate, format.channels, target)?;
        let cap = capture::start_capture(dev, format, backend, req, producer)?;
        let desc = format!(
            "{} Hz / {} ch / {:?}、経路 {:?}、周期 {:?} / バッファ {:?} フレーム（採用値）",
            format.sample_rate,
            format.channels,
            format.sample_format,
            cap.backend,
            cap.actual.period_frames,
            cap.actual.buffer_frames
        );
        let pad = (cfg.collect.pad_s * target as f32).round() as usize;
        let shared = Arc::new(Mutex::new(Shared {
            phase: Phase::Idle,
            preroll: VecDeque::with_capacity(pad + 1),
            take: Vec::new(),
            raw_peak: 0.0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let overrun_stats = Arc::new(Mutex::new(0u64));
        let (sh, st, ov) = (shared.clone(), stop.clone(), overrun_stats.clone());
        // 処理スレッド（取り込みコールバックではないので、ロックや確保をしてよい）。
        let worker = std::thread::spawn(move || -> Result<()> {
            let mut buf = vec![0.0f32; 8192];
            let mut out = Vec::with_capacity(8192);
            while !st.load(Ordering::Relaxed) {
                let n = consumer.pop(&mut buf);
                *ov.lock().unwrap() = consumer.stats().overrun_events;
                if n == 0 {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                out.clear();
                cond.push(&buf[..n], &mut out)?;
                let raw_peak = buf[..n].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
                let mut s = sh.lock().unwrap();
                if matches!(s.phase, Phase::Recording | Phase::PostRoll { .. }) {
                    s.raw_peak = s.raw_peak.max(raw_peak);
                }
                for &x in &out {
                    match s.phase {
                        Phase::Idle => {
                            if s.preroll.len() == pad {
                                s.preroll.pop_front();
                            }
                            s.preroll.push_back(x);
                        }
                        Phase::Recording => s.take.push(x),
                        Phase::PostRoll { left } => {
                            s.take.push(x);
                            s.phase = if left <= 1 {
                                Phase::Done
                            } else {
                                Phase::PostRoll { left: left - 1 }
                            };
                        }
                        Phase::Done => {}
                    }
                }
            }
            Ok(())
        });
        let counters = cap.counters.clone();
        Ok((
            Self {
                shared,
                stop,
                worker: Some(worker),
                counters,
                overruns: Box::new(move || *overrun_stats.lock().unwrap()),
                pad,
                _cap: cap,
            },
            desc,
        ))
    }

    pub(crate) fn begin(&self) {
        let mut s = self.shared.lock().unwrap();
        let pre: Vec<f32> = s.preroll.drain(..).collect();
        s.take = pre;
        s.raw_peak = 0.0;
        s.phase = Phase::Recording;
    }

    /// 停止を指示し、後ろの余白がたまるのを待って音声を返す。
    pub(crate) fn end(&self) -> (Vec<f32>, f32) {
        {
            let mut s = self.shared.lock().unwrap();
            s.phase = Phase::PostRoll {
                left: self.pad.max(1),
            };
        }
        loop {
            {
                let mut s = self.shared.lock().unwrap();
                if matches!(s.phase, Phase::Done) {
                    s.phase = Phase::Idle;
                    return (std::mem::take(&mut s.take), s.raw_peak);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn device_lost(&self) -> bool {
        self.counters.device_lost.load(Ordering::Relaxed)
    }

    pub(crate) fn glitches(&self) -> (u64, u64) {
        (
            self.counters.xruns.load(Ordering::Relaxed),
            (self.overruns)(),
        )
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

pub(crate) struct Level {
    pub(crate) peak_dbfs: f64,
    pub(crate) raw_peak_dbfs: f64,
    pub(crate) loud_dbfs: f64,
    pub(crate) floor_dbfs: f64,
}

fn db(x: f64) -> f64 {
    if x > 0.0 {
        20.0 * x.log10()
    } else {
        f64::NEG_INFINITY
    }
}

/// 声と背景のレベルを測る。RMS は特徴量と同じハイパスを掛けた音で測る
/// （約 11.5Hz の不可聴の揺れが RMS を支配するため）。ピークは掛ける前の音で見る。
pub(crate) fn analyze(x: &[f32], raw_peak: f32, rate: u32, hp: &HighPassConfig) -> Result<Level> {
    let mut filtered = x.to_vec();
    HighPass::new(hp, rate)?.process(&mut filtered);
    let win = (rate as usize / 4).max(1); // 250ms
    let mut rms: Vec<f64> = filtered
        .chunks(win / 2)
        .collect::<Vec<_>>()
        .windows(2)
        .map(|w| {
            let n = (w[0].len() + w[1].len()) as f64;
            let e: f64 = w[0]
                .iter()
                .chain(w[1])
                .map(|&s| (s as f64) * (s as f64))
                .sum();
            (e / n).sqrt()
        })
        .collect();
    let peak = x.iter().fold(0.0f32, |m, &s| m.max(s.abs())) as f64;
    let loud = rms.iter().cloned().fold(0.0, f64::max);
    rms.sort_by(|a, b| a.total_cmp(b));
    let floor = rms.get(rms.len() / 5).copied().unwrap_or(0.0);
    Ok(Level {
        peak_dbfs: db(peak),
        raw_peak_dbfs: db(raw_peak as f64),
        loud_dbfs: db(loud),
        floor_dbfs: db(floor),
    })
}

pub(crate) fn prompt(rx: &Receiver<String>, msg: &str) -> Result<String> {
    print!("{msg}");
    std::io::stdout().flush()?;
    rx.recv()
        .map(|s| s.trim().to_lowercase())
        .context("入力が閉じた")
}

/// カード番号による指定（`CARD=2`、`hw:2,0` など）か。番号は再起動で変わりうるので受け付けない。
pub(crate) fn names_card_by_number(device: &str) -> bool {
    let d = device.strip_prefix("alsa:").unwrap_or(device);
    let after_card = d
        .split("CARD=")
        .nth(1)
        .map(|r| r.split(',').next().unwrap_or(""));
    let plain = d
        .split_once(':')
        .map(|(_, r)| r.split(',').next().unwrap_or(""));
    [after_card, plain]
        .into_iter()
        .flatten()
        .any(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
}

pub fn run(
    cfg: &Config,
    device: &str,
    data_dir: &Path,
    script_file: Option<&Path>,
    for_tuning: bool,
) -> Result<()> {
    if names_card_by_number(device) {
        bail!(
            "マイクはカード番号ではなく名前で指定する（例 alsa:hw:CARD=UACDemoV10,DEV=0）: {device}"
        );
    }
    let now = SystemTime::now();
    let date = localtime::logical_date(now, cfg.collect.day_starts_hour);
    // 用途は日付で決まる。--tuning は、録る人がその回だけ調整用と決めるとき。
    let tuning = for_tuning || cfg.collect.tuning_dates.iter().any(|d| d == &date);
    let (split_key, split_ja) = if tuning {
        ("tuning", "調整用")
    } else {
        ("final", "最終評価用")
    };
    let dir: PathBuf = data_dir.join("collect").join(split_key).join(&date);
    std::fs::create_dir_all(&dir).with_context(|| format!("{} を作れない", dir.display()))?;
    let manifest = dir.join("manifest.jsonl");
    let items = match script_file {
        None => script(),
        Some(p) => parse_script(
            &std::fs::read_to_string(p).with_context(|| format!("{} を読めない", p.display()))?,
        )?,
    };
    let (kept, skipped) = load_progress(&manifest);

    let dev = capture::find_input_device(Some(device))?;
    let dev_name = dev.to_string();
    let dev_id = cpal::traits::DeviceTrait::id(&dev)
        .map(|i| i.to_string())
        .unwrap_or_default();
    let rate = cfg.capture.target_rate;

    println!("録音補助（開発者専用）");
    println!("  日付 {date}（{split_ja}）  保存先 {}", dir.display());
    if !tuning {
        println!("  ※最終評価用。方式としきい値を決めるまで、調整には使わない");
    }
    println!("  マイク {dev_name}（{dev_id}）");
    println!(
        "  進み具合: 保存済み {} / 飛ばし {} / 全 {}",
        kept.len(),
        skipped.len(),
        items.len()
    );
    if let Ok(l) = std::fs::read_to_string("/proc/loadavg") {
        println!("  Pi の負荷（loadavg）: {}", l.trim());
    }
    let pending: Vec<&Item> = items
        .iter()
        .filter(|i| !kept.contains(&i.id) && !skipped.contains(&i.id))
        .collect();
    if pending.is_empty() {
        println!(
            "この日の台本はすべて終わっている（飛ばした {} 件は残したまま）",
            skipped.len()
        );
        return Ok(());
    }

    let (rec, desc) = Recorder::start(cfg, &dev)?;
    println!("  取り込み {desc}");
    println!(
        "操作: Enter=録音開始 / 録音中 Enter=停止 / 停止後 Enter=保存して次へ・r=録り直し / s=飛ばす / q=中断"
    );

    // 標準入力は別スレッドで1行ずつ読む（独り言の自動停止で待ち時間を切るため）。
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if tx.send(line.unwrap_or_default()).is_err() {
                break;
            }
        }
    });

    let total = items.len();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&manifest)?;
    let clip_lin = 10f32.powf(cfg.collect.clip_dbfs / 20.0);

    // ファイルの台本は、1 画面に 1 文だけ出し、問題がなければ確認なしで保存する（操作を減らすため）。
    let simple = script_file.is_some();
    let mut last = String::new();
    let mut at = 0;
    'items: while at < pending.len() {
        let item = pending[at];
        let pos = items.iter().position(|i| i.id == item.id).unwrap() + 1;
        if simple {
            // 画面を消して、いちばん上から書く。
            print!("\x1b[2J\x1b[H");
            println!("[{pos}/{total}] {}  {last}", item.id);
            println!("\n\n\n      \x1b[1m{}\x1b[0m\n\n", item.text);
            println!("      {} ・ {}\n", item.distance, item.style);
            if item.tv {
                println!("      ★ テレビをつけて ★\n");
            }
        } else {
            println!();
            println!(
                "[{pos}/{total}] {}「{}」  距離: {} / 話し方: {} / テレビ: {}  （{}）",
                item.id,
                item.text,
                item.distance,
                item.style,
                if item.tv { "あり" } else { "なし" },
                item.kind.ja()
            );
        }
        loop {
            let a = prompt(
                &rx,
                if simple {
                    "  Enter=録音開始  b=1つ前を録り直す  s=飛ばす  q=中断 > "
                } else {
                    "  Enter=録音開始  s=飛ばす  q=中断 > "
                },
            )?;
            match a.as_str() {
                "b" if simple && at > 0 => {
                    at -= 1;
                    last.clear();
                    continue 'items;
                }
                "q" => {
                    println!("中断した。次回は同じ日なら続きから始まる");
                    return Ok(());
                }
                "s" => {
                    writeln!(
                        log,
                        "{{\"item\":{},\"status\":\"skipped\",\"at\":{}}}",
                        json_str(&item.id),
                        json_str(&localtime::iso(SystemTime::now()))
                    )?;
                    println!("  飛ばした");
                    break;
                }
                "" => {}
                _ => continue,
            }
            if rec.device_lost() {
                bail!("マイクが外れた");
            }
            let (x0, o0) = rec.glitches();
            let started = SystemTime::now();
            rec.begin();
            let t0 = Instant::now();
            if item.kind == Kind::Monologue {
                let limit = Duration::from_secs_f32(cfg.collect.monologue_s);
                println!(
                    "  ● 録音中（{:.0}秒で自動停止。Enter で早めに止める）",
                    cfg.collect.monologue_s
                );
                loop {
                    let left = limit.saturating_sub(t0.elapsed());
                    if left.is_zero() {
                        break;
                    }
                    match rx.recv_timeout(left.min(Duration::from_secs(30))) {
                        Ok(_) => break,
                        Err(RecvTimeoutError::Timeout) => {
                            let el = t0.elapsed().as_secs();
                            if el < limit.as_secs() {
                                println!("    {el} 秒経過");
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => bail!("入力が閉じた"),
                    }
                }
            } else {
                print!("  ● 録音中… Enter で停止 ");
                std::io::stdout().flush()?;
                rx.recv().context("入力が閉じた")?;
            }
            let (audio, raw_peak) = rec.end();
            let (x1, o1) = rec.glitches();
            let lv = analyze(&audio, raw_peak, rate, &cfg.highpass)?;
            let snr = lv.loud_dbfs - lv.floor_dbfs;
            let mut warn = Vec::new();
            if raw_peak >= clip_lin {
                warn.push("音割れ");
            }
            if lv.loud_dbfs < cfg.collect.low_loud_dbfs as f64
                || snr < cfg.collect.min_snr_db as f64
            {
                warn.push("音量不足");
            }
            if x1 > x0 || o1 > o0 {
                warn.push("取りこぼし");
            }
            let secs = audio.len() as f64 / rate as f64;
            println!(
                "  {:.1}秒（前後 {:.1}秒の余白込み）  ピーク {:.1} dBFS / 声 {:.1} dBFS / 背景 {:.1} dBFS（差 {:.1} dB）  {}",
                secs,
                cfg.collect.pad_s,
                lv.raw_peak_dbfs,
                lv.loud_dbfs,
                lv.floor_dbfs,
                snr,
                if warn.is_empty() {
                    "OK".to_string()
                } else {
                    format!("⚠ {}", warn.join("・"))
                }
            );
            let a = if simple && warn.is_empty() {
                String::new()
            } else {
                prompt(&rx, "  Enter=保存して次へ  r=録り直し  q=捨てて中断 > ")?
            };
            match a.as_str() {
                "r" => {
                    println!("  録り直す");
                    continue;
                }
                "q" => {
                    println!(
                        "中断した（この録音は保存していない）。次回は同じ日なら続きから始まる"
                    );
                    return Ok(());
                }
                _ => {}
            }
            let file = format!("{}.wav", item.id);
            let mut w = MonoWavWriter::create(&dir.join(&file), rate)?;
            w.write(&audio)?;
            w.finalize()?;
            writeln!(
                log,
                "{{\"item\":{},\"status\":\"kept\",\"file\":{},\"text\":{},\"kind\":{},\"distance\":{},\"style\":{},\"tv\":{},\"split\":{},\"recorded_at\":{},\"device\":{},\"device_id\":{},\"sample_rate\":{},\"pad_s\":{},\"duration_s\":{},\"peak_dbfs\":{},\"raw_peak_dbfs\":{},\"loud_dbfs\":{},\"floor_dbfs\":{},\"level_highpass_hz\":{},\"warnings\":[{}],\"xruns\":{},\"overruns\":{}}}",
                json_str(&item.id),
                json_str(&file),
                json_str(&item.text),
                json_str(item.kind.key()),
                json_str(&item.distance),
                json_str(&item.style),
                item.tv,
                json_str(split_key),
                json_str(&localtime::iso(started)),
                json_str(&dev_name),
                json_str(&dev_id),
                rate,
                json_num(cfg.collect.pad_s as f64),
                json_num(secs),
                json_num(lv.peak_dbfs),
                json_num(lv.raw_peak_dbfs),
                json_num(lv.loud_dbfs),
                json_num(lv.floor_dbfs),
                json_num(cfg.highpass.cutoff_hz as f64),
                warn.iter()
                    .map(|w| json_str(w))
                    .collect::<Vec<_>>()
                    .join(","),
                x1 - x0,
                o1 - o0
            )?;
            log.flush()?;
            println!("  保存: {file}");
            last = format!("（{} を保存した）", item.id);
            break;
        }
        at += 1;
    }
    println!();
    println!("台本の最後まで終わった");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_matches_plan() {
        let s = script();
        assert_eq!(s.iter().filter(|i| i.kind == Kind::Wake).count(), 20);
        assert_eq!(s.iter().filter(|i| i.kind == Kind::Wake && i.tv).count(), 5);
        assert_eq!(s.iter().filter(|i| i.distance == "3m").count(), 5);
        assert_eq!(s.iter().filter(|i| i.style == "だるそう").count(), 5);
        assert_eq!(s.iter().filter(|i| i.kind == Kind::Confusable).count(), 20);
        assert_eq!(s.iter().filter(|i| i.kind == Kind::Monologue).count(), 1);
        let ids: HashSet<_> = s.iter().map(|i| &i.id).collect();
        assert_eq!(ids.len(), s.len(), "ID が重複している");
    }

    #[test]
    fn reads_script_files() {
        let ok = "# メモ\nP01\twake\t机\t普通\tなし\tおーいMuse\n\nR01\tconfusable\t机\t普通\tあり\tおーい、待って\n";
        let v = parse_script(ok).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].kind == Kind::Wake && !v[0].tv && v[1].tv);
        for bad in [
            "",
            "P01\twake\t机\t普通\tなし",
            "P01\tx\t机\t普通\tなし\ta",
            "../a\twake\t机\t普通\tなし\ta",
            "P01\twake\t机\t普通\tなし\ta\nP01\twake\t机\t普通\tなし\tb",
        ] {
            assert!(parse_script(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_card_numbers() {
        assert!(names_card_by_number("alsa:hw:CARD=2,DEV=0"));
        assert!(names_card_by_number("hw:2,0"));
        assert!(names_card_by_number("plughw:3"));
        assert!(!names_card_by_number("alsa:hw:CARD=UACDemoV10,DEV=0"));
        assert!(!names_card_by_number("UACDemoV1.0"));
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_str("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(json_str("おーい、ミュウ"), "\"おーい、ミュウ\"");
    }

    #[test]
    fn progress_resumes() {
        let dir = std::env::temp_dir().join(format!("umayado-collect-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = dir.join("manifest.jsonl");
        std::fs::write(
            &m,
            "{\"item\":\"A01\",\"status\":\"kept\",\"file\":\"A01.wav\"}\n\
             {\"item\":\"A02\",\"status\":\"skipped\",\"at\":\"x\"}\n\
             {\"item\":\"A03\",\"status\":\"skipped\",\"at\":\"x\"}\n\
             {\"item\":\"A03\",\"status\":\"kept\",\"file\":\"A03.wav\"}\n",
        )
        .unwrap();
        let (kept, skipped) = load_progress(&m);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(kept.contains("A01") && kept.contains("A03"));
        assert!(skipped.contains("A02") && !skipped.contains("A03"));
    }

    #[test]
    fn level_analysis() {
        // 背景 -60 dBFS 相当のノイズに、0.5秒だけ 0.1 の正弦波（約 -23 dBFS RMS）。
        let rate = 16_000;
        let mut x: Vec<f32> = (0..rate * 3)
            .map(|i| if i % 2 == 0 { 0.001 } else { -0.001 })
            .collect();
        for (i, s) in x[rate..rate + rate / 2].iter_mut().enumerate() {
            *s = 0.1 * (i as f32 * 0.2).sin();
        }
        let lv = analyze(&x, 0.1, rate as u32, &HighPassConfig::default()).unwrap();
        assert!((lv.loud_dbfs - (-23.0)).abs() < 1.0, "{}", lv.loud_dbfs);
        assert!((lv.floor_dbfs - (-60.0)).abs() < 1.0, "{}", lv.floor_dbfs);
        assert!((lv.raw_peak_dbfs - (-20.0)).abs() < 0.1);
    }
}
