use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use umayado_audio::Conditioner;
use umayado_audio::capture::{self, CaptureFormat};
use umayado_audio::wav::{MonoWavWriter, read_wav};
use umayado_core::config::CaptureBackend;
use umayado_core::{Config, FrontEnd, HighPass, spsc};

mod aging;
mod calibrate;
mod collect;
mod detect;
mod dictation;
mod enroll;
mod hear;
mod hooks;
mod levels;
mod listen;
mod loadmon;
mod localtime;
mod setup;
mod wakeio;

#[derive(Parser)]
#[command(
    name = "umayado",
    version,
    about = "自分で付けた名前で呼ばれたことを聞き取る、日本語の音声エンジン"
)]
struct Cli {
    /// 設定ファイル（TOML）。省略時は ./umayado.toml があれば読み、なければ初期値。
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// 設定、登録、記録を置くフォルダ。ここへ移ってから動く（setup の省略時は ~/.local/share/umayado）
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 入力デバイスと対応フォーマットを一覧表示する
    Devices,
    /// マイクから録音し、16kHz モノラルの WAV に保存する
    Record {
        /// 録音する秒数
        #[arg(short, long)]
        seconds: f64,
        /// 出力 WAV
        #[arg(short, long)]
        out: PathBuf,
        /// デバイス名か ID の一部。省略時は既定の入力デバイス
        #[arg(short, long)]
        device: Option<String>,
        /// 負荷の記録（CSV）。省略時は出力 WAV と同じ場所に .load.csv
        #[arg(long)]
        load_log: Option<PathBuf>,
    },
    /// 録音補助（開発者専用）。台本を1文ずつ録り、条件と一緒に data/collect に保存する
    Collect {
        /// デバイスの名前か ID（カード番号ではなく名前で指定する。例 alsa:hw:CARD=UACDemoV10,DEV=0）
        #[arg(short, long)]
        device: String,
        /// 保存先の data ディレクトリ
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        /// 台本（TSV: ID、種類、距離、話し方、テレビ、言葉）。省略時は「おーいMuse」の 41 件
        #[arg(long)]
        script: Option<PathBuf>,
        /// この回は調整用として保存する（最終評価には使えなくなる）
        #[arg(long)]
        tuning: bool,
    },
    /// 初めての設定。マイク、名前、登録、しきい値、試し、常駐までを順に案内する（途中でやめても続きから）
    Setup {
        /// この段階からやり直す（前の登録は消さずに残す）
        #[arg(long, value_enum)]
        redo: Option<setup::Step>,
        /// すぐ使い始めずに、先に部屋の音をこの長さ [分] だけ聞いて、しきい値を決める（--redo calibrate なら、省くと 30）
        #[arg(long)]
        minutes: Option<u32>,
        /// 試験用: マイクの代わりに、このフォルダの mic/ ambient/ try/ の WAV を名前順に使う
        #[arg(long, hide = true)]
        test_wavs: Option<PathBuf>,
    },
    /// 「呼びかけ＋名前」を 5 回（普通、離れた場所、だるそう、のばす、命令つき）録って登録する
    Enroll {
        /// デバイスの名前か ID（カード番号ではなく名前で指定する）
        #[arg(short, long)]
        device: Option<String>,
        /// 登録の名前（data/enroll/<名前>/ に保存）
        #[arg(long, default_value = "default")]
        name: String,
        /// 録る代わりに WAV から登録する（普通、離れた場所、だるそう、のばす、命令つきの順に 5 本。前の 3 本だけでもよい）
        #[arg(long, num_args = 3..=5)]
        from_wav: Vec<PathBuf>,
        /// 登録する言葉
        #[arg(long, default_value = "おーいMuse")]
        phrase: String,
        /// 既存の登録を作り直す
        #[arg(long)]
        force: bool,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
    },
    /// 見張りモード: マイクで常時待ち受け、検出しても何も動かさず、時刻・スコア・前後の音だけを保存する
    Listen {
        /// デバイスの名前か ID（カード番号ではなく名前で指定する）
        #[arg(short, long)]
        device: String,
        /// 登録の名前
        #[arg(long, default_value = "default")]
        name: String,
        /// 保存先（省略時は設定の watch.out_dir）
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// 指定した秒数で止める（計測用）
        #[arg(long)]
        seconds: Option<f64>,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
    },
    /// WAV に名前検出を掛ける（listen と同じ経路。Python 版との照合用に距離と検出を書ける）
    Detect {
        #[arg(required = true)]
        wavs: Vec<PathBuf>,
        /// 登録の名前
        #[arg(long, default_value = "default")]
        name: String,
        /// 各比較の距離を JSON に書く
        #[arg(long)]
        trace: Option<PathBuf>,
        /// 検出と候補を JSON に書く
        #[arg(long)]
        json: Option<PathBuf>,
        /// 検出してもバッファを 0 で埋めない（距離の記録用）
        #[arg(long)]
        no_reset: bool,
        /// ファイルごとの結果を出さない
        #[arg(long)]
        quiet: bool,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
    },
    /// ふだんの音（テレビ、生活音）の WAV から、登録ごとのしきい値を決めて登録に書く
    Calibrate {
        #[arg(required = true)]
        wavs: Vec<PathBuf>,
        /// 登録の名前
        #[arg(long, default_value = "default")]
        name: String,
        /// 本物の呼びかけなど、除く所（「ファイル名:開始-終了」、秒。複数可）
        #[arg(long)]
        exclude: Vec<String>,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
    },
    /// 名前を聞き取り、続きの一言を切り出して保存する。何も言わなければ捨てる
    Hear {
        /// デバイスの名前か ID（カード番号ではなく名前で指定する）。省略時は設定の hear.device
        #[arg(short, long)]
        device: Option<String>,
        /// マイクの代わりに WAV から聞き取る（同じ経路。ファイルごとに状態を初めに戻す）
        #[arg(long, num_args = 1.., conflicts_with = "device")]
        from_wav: Vec<PathBuf>,
        /// 登録の名前。省略時は設定の hear.name
        #[arg(long)]
        name: Option<String>,
        /// 保存先（省略時は設定の hear.out_dir）
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// 指定した秒数で止める（計測用）
        #[arg(long)]
        seconds: Option<f64>,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        /// 試験用: WAV から聞き取った分もフックに知らせる
        #[arg(long, requires = "from_wav")]
        wav_hooks: bool,
    },
    /// 大きさの線（hear の *_below_*_db）を決めるための表を出す。録音を読むだけで、設定は変えない。手順は docs/tuning.md
    Levels {
        /// 登録の名前。省略時は設定の hear.name
        #[arg(long)]
        name: Option<String>,
        /// hear の保存先（省略時は設定の hear.out_dir）
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// 本物の呼びかけだけが入った録音（複数可）
        #[arg(long, num_args = 1..)]
        real: Vec<PathBuf>,
        /// 呼びかけの入っていない、ふだんの部屋の録音（複数可）
        #[arg(long, num_args = 1..)]
        room: Vec<PathBuf>,
        /// 本物かどうかの印（1行に「録音の名前<タブ>本物」か「違う」）。省略時は保存先の marks.tsv
        #[arg(long)]
        marks: Option<PathBuf>,
        /// 機械が読める形（JSON）で出す
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
    },
    /// WAV を書き起こして表示する（書き起こしのモデルを入れてから。どこへも送らない）
    Transcribe {
        /// 入力 WAV（複数可）
        #[arg(required = true)]
        wavs: Vec<PathBuf>,
    },
    /// WAV に特徴量と同じハイパスを掛け、16kHz モノラル 16bit の WAV に書く（評価実験用）。
    /// ファイル全体を連続した音として掛ける
    Highpass {
        /// 入力 WAV（複数可）
        #[arg(required = true)]
        wavs: Vec<PathBuf>,
        /// 出力先ディレクトリ（ファイル名は入力と同じ）
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// WAV からハイパスとログメルを計算し、フレーム数・処理時間・実時間比を表示する
    Features {
        /// 入力 WAV
        wav: PathBuf,
        /// 一度に渡すサンプル数（16kHz 換算）。省略時は一括
        #[arg(long)]
        chunk: Option<usize>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Cmd::Setup {
        redo,
        minutes,
        test_wavs,
    } = &cli.cmd
    {
        if cli.config.is_some() {
            bail!("setup では --config を使えない（--home で置き場所を選ぶ）");
        }
        return setup::run(cli.home.as_deref(), *redo, *minutes, test_wavs.as_deref());
    }
    if let Some(h) = &cli.home {
        std::env::set_current_dir(h)
            .with_context(|| format!("{} に入れない（先に umayado setup）", h.display()))?;
    }
    let cfg = load_config(cli.config.as_deref())?;
    match cli.cmd {
        Cmd::Setup { .. } => unreachable!("上で処理した"),
        Cmd::Devices => devices(),
        Cmd::Record {
            seconds,
            out,
            device,
            load_log,
        } => {
            let load_log = load_log.unwrap_or_else(|| out.with_extension("load.csv"));
            record(&cfg, seconds, &out, device.as_deref(), &load_log)
        }
        Cmd::Features { wav, chunk } => features(&cfg, &wav, chunk),
        Cmd::Calibrate {
            wavs,
            name,
            exclude,
            data_dir,
        } => calibrate::run(&cfg, &wakeio::enroll_dir(&data_dir, &name), &wavs, &exclude),
        Cmd::Hear {
            device,
            from_wav,
            name,
            out_dir,
            seconds,
            data_dir,
            wav_hooks,
        } => {
            let device = device
                .or_else(|| Some(cfg.hear.device.clone()).filter(|d| !d.is_empty()))
                .filter(|_| from_wav.is_empty());
            if device.is_none() && from_wav.is_empty() {
                bail!("マイクが決まっていない（-d で指定するか、設定の hear.device に書く）");
            }
            let name = name.unwrap_or_else(|| cfg.hear.name.clone());
            hear::run(
                &cfg,
                hear::Args {
                    device: device.as_deref(),
                    from_wav: &from_wav,
                    enroll: &wakeio::enroll_dir(&data_dir, &name),
                    out_dir: out_dir.as_deref(),
                    seconds,
                    wav_hooks,
                },
            )
        }
        Cmd::Levels {
            name,
            out_dir,
            real,
            room,
            marks,
            json,
            data_dir,
        } => levels::run(
            &cfg,
            levels::Args {
                enroll: &wakeio::enroll_dir(&data_dir, name.as_deref().unwrap_or(&cfg.hear.name)),
                out_dir: out_dir.as_deref(),
                real: &real,
                room: &room,
                marks: marks.as_deref(),
                json,
            },
        ),
        Cmd::Transcribe { wavs } => dictation::run(&cfg, &wavs),
        Cmd::Highpass { wavs, out_dir } => highpass(&cfg, &wavs, &out_dir),
        Cmd::Enroll {
            device,
            name,
            from_wav,
            phrase,
            force,
            data_dir,
        } => enroll::run(
            &cfg,
            enroll::Args {
                name: &name,
                data_dir: &data_dir,
                device: device.as_deref(),
                from_wav: &from_wav,
                phrase: &phrase,
                force,
            },
        ),
        Cmd::Listen {
            device,
            name,
            out_dir,
            seconds,
            data_dir,
        } => listen::run(
            &cfg,
            listen::Args {
                device: &device,
                enroll: &wakeio::enroll_dir(&data_dir, &name),
                out_dir: out_dir.as_deref(),
                seconds,
            },
        ),
        Cmd::Detect {
            wavs,
            name,
            trace,
            json,
            no_reset,
            quiet,
            data_dir,
        } => detect::run(
            &cfg,
            detect::Args {
                wavs: &wavs,
                enroll: &wakeio::enroll_dir(&data_dir, &name),
                trace: trace.as_deref(),
                json: json.as_deref(),
                no_reset,
                quiet,
            },
        ),
        Cmd::Collect {
            device,
            data_dir,
            script,
            tuning,
        } => collect::run(&cfg, &device, &data_dir, script.as_deref(), tuning),
    }
}

fn load_config(path: Option<&Path>) -> Result<Config> {
    let default_path = Path::new("umayado.toml");
    let path = match path {
        Some(p) => p,
        None if default_path.exists() => default_path,
        None => {
            eprintln!("設定: 初期値（umayado.toml なし）");
            return Ok(Config::default());
        }
    };
    let text =
        std::fs::read_to_string(path).with_context(|| format!("{} を読めない", path.display()))?;
    let cfg: Config =
        toml::from_str(&text).with_context(|| format!("{} の形式が不正", path.display()))?;
    eprintln!("設定: {}", path.display());
    Ok(cfg)
}

fn devices() -> Result<()> {
    let list = capture::list_input_devices()?;
    if list.is_empty() {
        println!("入力デバイスがない");
        return Ok(());
    }
    for d in list {
        let mark = if d.is_default { " [既定]" } else { "" };
        println!("{}{}", d.name, mark);
        println!("  ID: {}", d.id);
        match d.formats {
            Ok(formats) => {
                // プラグインデバイスはチャンネル数ごとに大量の行を返すので、
                // レートと形式が同じものはチャンネル数の範囲にまとめる。
                let mut groups: Vec<(String, String, Vec<u16>)> = Vec::new();
                for f in formats {
                    let rate = if f.min_rate == f.max_rate {
                        format!("{} Hz", f.min_rate)
                    } else {
                        format!("{}-{} Hz", f.min_rate, f.max_rate)
                    };
                    let fmt = format!("{:?}", f.sample_format);
                    match groups.iter_mut().find(|(r, s, _)| *r == rate && *s == fmt) {
                        Some((_, _, chs)) => chs.push(f.channels),
                        None => groups.push((rate, fmt, vec![f.channels])),
                    }
                }
                for (rate, fmt, mut chs) in groups {
                    chs.sort_unstable();
                    chs.dedup();
                    let ch = match (chs.first(), chs.last()) {
                        (Some(a), Some(b)) if a == b => format!("{a}"),
                        (Some(a), Some(b)) => format!("{a}-{b}"),
                        _ => "?".into(),
                    };
                    println!("    {ch:>4} ch  {rate:<16} {fmt}");
                }
            }
            Err(e) => println!("    対応形式を取得できない: {e}"),
        }
    }
    Ok(())
}

/// プロセス全体（全スレッド）の CPU 時間。
fn cpu_time() -> Duration {
    // SAFETY: getrusage は渡した構造体に書き込むだけ。
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    if rc != 0 {
        return Duration::ZERO;
    }
    let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

fn dbfs(x: f64) -> f64 {
    if x > 0.0 {
        20.0 * x.log10()
    } else {
        f64::NEG_INFINITY
    }
}

fn record(
    cfg: &Config,
    seconds: f64,
    out: &Path,
    device: Option<&str>,
    load_log: &Path,
) -> Result<()> {
    if !seconds.is_finite() || seconds <= 0.0 {
        bail!("秒数は正の値で指定する");
    }
    let target_rate = cfg.capture.target_rate;
    let dev = capture::find_input_device(device)?;
    let format: CaptureFormat = capture::choose_format(&dev, target_rate)?;
    let ch = format.channels as usize;

    let spsc_samples = format.sample_rate as usize * ch * cfg.capture.spsc_ms as usize / 1000;
    let (producer, mut consumer) = spsc::channel::<f32>(spsc_samples);
    let mut cond = Conditioner::new(format.sample_rate, format.channels, target_rate)?;
    let mut writer = MonoWavWriter::create(out, target_rate)?;

    eprintln!("デバイス: {dev}");
    eprintln!(
        "取り込み形式: {} Hz / {} ch / {:?}{}",
        format.sample_rate,
        format.channels,
        format.sample_format,
        if cond.is_resampling() {
            format!("（{target_rate} Hz にリサンプル）")
        } else {
            String::new()
        }
    );
    eprintln!(
        "SPSC バッファ: {} サンプル（{:.0} ms）",
        consumer.capacity(),
        consumer.capacity() as f64 / (format.sample_rate as f64 * ch as f64) * 1000.0
    );

    let need_samples = (seconds * format.sample_rate as f64).round() as u64 * ch as u64;
    let mut buf = vec![0.0f32; 8192];
    let mut converted = Vec::with_capacity(8192);
    let mut consumed = 0u64;
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f64;
    let mut written = 0u64;

    let mut write_out = |converted: &mut Vec<f32>, writer: &mut MonoWavWriter| -> Result<()> {
        for &s in converted.iter() {
            peak = peak.max(s.abs());
            sum_sq += (s as f64) * (s as f64);
        }
        written += converted.len() as u64;
        writer.write(converted)?;
        converted.clear();
        Ok(())
    };

    let to_frames = |ms: f32| (ms * format.sample_rate as f32 / 1000.0).round() as u32;
    let backend = match cfg.capture.backend {
        CaptureBackend::Alsa => capture::Backend::Alsa,
        CaptureBackend::Cpal => capture::Backend::Cpal,
    };
    let req = capture::BufferRequest {
        period_frames: cfg.capture.period_ms.map(to_frames),
        buffer_frames: cfg.capture.buffer_ms.map(to_frames),
    };

    let cpu0 = cpu_time();
    let t0 = Instant::now();
    let start_wall = std::time::SystemTime::now();
    let cap = capture::start_capture(&dev, format, backend, req, producer)?;
    let counters = cap.counters.clone();
    let monitor = loadmon::LoadMonitor::start(counters.clone());
    let ms = |frames: u64| frames as f64 * 1000.0 / format.sample_rate as f64;
    let fmt_req = |v: Option<u32>| {
        v.map_or("指定なし".into(), |f| {
            format!("{f} フレーム（{:.1} ms）", ms(f as u64))
        })
    };
    let fmt_act = |v: Option<u64>| {
        v.map_or("不明".into(), |f| {
            format!("{f} フレーム（{:.1} ms）", ms(f))
        })
    };
    eprintln!(
        "経路: {:?}  開始 {}",
        cap.backend,
        localtime::hms(start_wall)
    );
    eprintln!(
        "  周期: 要求 {} → 採用 {}",
        fmt_req(req.period_frames),
        fmt_act(cap.actual.period_frames)
    );
    eprintln!(
        "  バッファ: 要求 {} → 採用 {}",
        fmt_req(req.buffer_frames),
        fmt_act(cap.actual.buffer_frames)
    );
    let actual = cap.actual;
    let backend_used = cap.backend;
    let mut next_report = 10u64;
    // 時計との比較は、最初のデータが届いた時点から数える（起動にかかる時間を除くため）。
    let mut first_data: Option<(Instant, u64)> = None;

    while consumed < need_samples {
        let n = consumer.pop(&mut buf);
        if n == 0 {
            if cap.counters.device_lost.load(Ordering::Relaxed) {
                bail!("録音中にデバイスが外れた");
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        if first_data.is_none() {
            first_data = Some((Instant::now(), n as u64));
        }
        let take = (n as u64).min(need_samples - consumed) as usize;
        cond.push(&buf[..take], &mut converted)?;
        write_out(&mut converted, &mut writer)?;
        consumed += take as u64;

        let elapsed = t0.elapsed().as_secs();
        if elapsed >= next_report {
            eprintln!(
                "  {elapsed} 秒経過  オーバーラン {} 回",
                consumer.stats().overrun_events + cap.counters.xruns.load(Ordering::Relaxed)
            );
            next_report += 10;
        }
    }
    let wall = t0.elapsed();
    let cpu = cpu_time().saturating_sub(cpu0);
    let t_end = Instant::now();
    // 一時停止に対応しないデバイス（dsnoop など）があるので、drop して止める。
    drop(cap);
    let (loads, tops) = monitor.finish();
    write_load_log(load_log, &loads)?;

    cond.finish(&mut converted)?;
    write_out(&mut converted, &mut writer)?;
    let clipped = writer.clipped();
    writer.finalize()?;

    let c = &*counters;
    let st = consumer.stats();
    let xruns = c.xruns.load(Ordering::Relaxed);
    let received = c.samples.load(Ordering::Relaxed);
    let expected_by_clock = first_data.map_or(0.0, |(t, n0)| {
        n0 as f64 + (t_end - t).as_secs_f64() * format.sample_rate as f64 * ch as f64
    });
    let cpu_pct = cpu.as_secs_f64() / wall.as_secs_f64() * 100.0;
    let ncpu = std::thread::available_parallelism().map_or(1, |n| n.get());
    let rms = (sum_sq / written.max(1) as f64).sqrt();

    println!("保存: {}", out.display());
    println!(
        "  長さ: {:.2} 秒（{} サンプル @ {} Hz）",
        written as f64 / target_rate as f64,
        written,
        target_rate
    );
    println!(
        "  レベル: ピーク {:.1} dBFS / RMS {:.1} dBFS",
        dbfs(peak as f64),
        dbfs(rms)
    );
    if clipped > 0 {
        println!("  クリップ: {clipped} サンプル");
    }
    println!("取りこぼし:");
    println!(
        "  SPSC オーバーラン: {} 回（{} サンプル破棄）  最大充填 {}/{}",
        st.overrun_events, st.dropped_samples, st.max_fill, st.capacity
    );
    println!(
        "  経路: {:?}  周期 {} / バッファ {}（採用値）",
        backend_used,
        fmt_act(actual.period_frames),
        fmt_act(actual.buffer_frames)
    );
    println!("  デバイス xrun: {xruns} 回");
    for t in c.xrun_times_ms() {
        let wall = start_wall + Duration::from_millis(t);
        let load = loadmon::nearest(&loads, t).map_or("負荷の記録なし".into(), |l| {
            format!(
                "CPU {:.0}% / iowait {:.0}% / load1 {:.2} / PSI cpu {} io {}",
                l.cpu_busy,
                l.iowait,
                l.load1,
                l.psi_cpu.map_or("-".into(), |v| format!("{v:.2}")),
                l.psi_io.map_or("-".into(), |v| format!("{v:.2}"))
            )
        });
        println!(
            "    {:8.3} 秒（{}）  {load}",
            t as f64 / 1000.0,
            localtime::hms(wall)
        );
    }
    if xruns as usize > capture::XRUN_LOG_LEN {
        println!("    （時刻は最初の {} 回分のみ）", capture::XRUN_LOG_LEN);
    }
    for snap in &tops {
        println!(
            "  xrun 直後の上位プロセス（{:.1} 秒）:",
            snap.t_ms as f64 / 1000.0
        );
        for line in snap.text.lines() {
            println!("    {line}");
        }
    }
    println!(
        "  コールバック: {} 回（最大 {} サンプル/回）",
        c.callbacks.load(Ordering::Relaxed),
        c.max_callback_samples.load(Ordering::Relaxed)
    );
    println!(
        "  受信サンプル: {} / 時計からの期待値 {:.0}（差 {:+.0}。数周期分の遅れとデバイスのクロック誤差を含む）",
        received,
        expected_by_clock,
        received as f64 - expected_by_clock
    );
    let other = c.other_errors.load(Ordering::Relaxed);
    if other > 0 {
        println!(
            "  その他のエラー: {other} 回（最後: {}）",
            c.last_error_name().unwrap_or("?")
        );
    }
    if !loads.is_empty() {
        let busy: Vec<f32> = loads
            .iter()
            .map(|l| l.cpu_busy)
            .filter(|v| v.is_finite())
            .collect();
        let avg = busy.iter().sum::<f32>() / busy.len().max(1) as f32;
        let max = busy.iter().cloned().fold(0.0f32, f32::max);
        println!(
            "Pi 全体の負荷: CPU 平均 {avg:.1}% / 最大 {max:.1}%（1秒ごと {} 点、{}）",
            loads.len(),
            load_log.display()
        );
    }
    println!(
        "CPU: {:.3} 秒 / 経過 {:.2} 秒 = 1コアの {:.2}%（{} コア全体の {:.2}%）",
        cpu.as_secs_f64(),
        wall.as_secs_f64(),
        cpu_pct,
        ncpu,
        cpu_pct / ncpu as f64
    );
    if st.overrun_events > 0 || xruns > 0 {
        println!(
            "警告: 取りこぼしあり（SPSC {} 回 / xrun {} 回）",
            st.overrun_events, xruns
        );
    }
    Ok(())
}

fn write_load_log(path: &Path, loads: &[loadmon::LoadSample]) -> Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(
        std::fs::File::create(path).with_context(|| format!("{} を作れない", path.display()))?,
    );
    writeln!(
        f,
        "t_s,cpu_busy_pct,iowait_pct,load1,psi_cpu_avg10,psi_io_avg10"
    )?;
    for l in loads {
        writeln!(
            f,
            "{:.3},{:.1},{:.1},{:.2},{},{}",
            l.t_ms as f64 / 1000.0,
            l.cpu_busy,
            l.iowait,
            l.load1,
            l.psi_cpu.map_or(String::new(), |v| format!("{v:.2}")),
            l.psi_io.map_or(String::new(), |v| format!("{v:.2}"))
        )?;
    }
    Ok(())
}

fn features(cfg: &Config, path: &Path, chunk: Option<usize>) -> Result<()> {
    let t_read = Instant::now();
    let wav = read_wav(path)?;
    let read_time = t_read.elapsed();

    let target_rate = cfg.features.sample_rate;
    let t_cond = Instant::now();
    let mut cond = Conditioner::new(wav.sample_rate, wav.channels, target_rate)?;
    let mut mono =
        Vec::with_capacity(wav.frames() * target_rate as usize / wav.sample_rate as usize + 1);
    cond.push(&wav.samples, &mut mono)?;
    cond.finish(&mut mono)?;
    let cond_time = t_cond.elapsed();

    let mut fe = FrontEnd::new(&cfg.highpass, cfg.features.clone())?;
    let n_mels = fe.mel().n_mels();
    let mut feats = Vec::with_capacity(fe.mel().frame_count(mono.len()) * n_mels);
    let chunk = chunk.unwrap_or(mono.len()).max(1);
    let t_mel = Instant::now();
    for part in mono.chunks(chunk) {
        fe.push(part, &mut feats);
    }
    let mel = fe.mel();
    let mel_time = t_mel.elapsed();

    let frames = feats.len() / n_mels;
    let audio_secs = mono.len() as f64 / target_rate as f64;
    let rtf = mel_time.as_secs_f64() / audio_secs;

    println!("入力: {}", path.display());
    println!(
        "  {} Hz / {} ch / {:.2} 秒{}",
        wav.sample_rate,
        wav.channels,
        wav.duration_secs(),
        if cond.is_resampling() {
            format!(" → {target_rate} Hz にリサンプル")
        } else {
            String::new()
        }
    );
    if fe.highpass().is_bypass() {
        println!("ハイパス: なし");
    } else {
        println!(
            "ハイパス: {} Hz・{} 次（11.5Hz で {:.0} dB）",
            cfg.highpass.cutoff_hz,
            cfg.highpass.order,
            fe.highpass().gain_db(11.5)
        );
    }
    println!(
        "ログメル: 窓 {} / ずらし {} サンプル, FFT {}, {} 次元",
        mel.window_len(),
        mel.hop_len(),
        mel.n_fft(),
        n_mels
    );
    println!("  フレーム数: {frames}");
    if chunk < mono.len() {
        println!("  入力の区切り: {chunk} サンプルずつ");
    }
    if frames > 0 {
        let (mn, mx) = feats
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &v| {
                (a.min(v), b.max(v))
            });
        let mean = feats.iter().map(|&v| v as f64).sum::<f64>() / feats.len() as f64;
        println!("  値の範囲: 最小 {mn:.2} / 平均 {mean:.2} / 最大 {mx:.2}");
    }
    println!("処理時間:");
    println!("  WAV 読み込み: {:.2} ms", read_time.as_secs_f64() * 1e3);
    println!(
        "  変換（混合・リサンプル）: {:.2} ms",
        cond_time.as_secs_f64() * 1e3
    );
    println!(
        "  ハイパス＋ログメル: {:.2} ms（{:.1} µs/フレーム）",
        mel_time.as_secs_f64() * 1e3,
        mel_time.as_secs_f64() * 1e6 / frames.max(1) as f64
    );
    println!(
        "  実時間比（ハイパス＋ログメル）: {rtf:.5}（{:.0} 倍速）",
        1.0 / rtf
    );
    Ok(())
}

fn highpass(cfg: &Config, wavs: &[PathBuf], out_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    let rate = cfg.features.sample_rate;
    for path in wavs {
        let wav = read_wav(path)?;
        let mut cond = Conditioner::new(wav.sample_rate, wav.channels, rate)?;
        let mut mono = Vec::new();
        cond.push(&wav.samples, &mut mono)?;
        cond.finish(&mut mono)?;
        HighPass::new(&cfg.highpass, rate)?.process(&mut mono);
        let name = path.file_name().context("ファイル名がない")?;
        let out = out_dir.join(name);
        if out.canonicalize().ok() == path.canonicalize().ok() {
            bail!("入力と出力が同じファイル: {}", path.display());
        }
        let mut w = MonoWavWriter::create(&out, rate)?;
        w.write(&mono)?;
        let clipped = w.clipped();
        w.finalize()?;
        if clipped > 0 {
            eprintln!("警告: {} で {clipped} サンプルが飽和", out.display());
        }
    }
    println!(
        "{} 件に {} Hz・{} 次のハイパスを掛けて {} に書いた",
        wavs.len(),
        cfg.highpass.cutoff_hz,
        cfg.highpass.order,
        out_dir.display()
    );
    Ok(())
}
