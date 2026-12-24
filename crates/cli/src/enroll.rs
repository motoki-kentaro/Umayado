//! enroll: 「呼びかけ＋名前」を 5 回（普通、離れた場所、だるそう、のばす、命令つき）録って登録する。
//! 命令つきのテイクは、名前の部分だけを使う。区間が 2 つに割れたテイクは、名前の一部しか
//! 切り出せていない疑いがあるので使わない（録り直す）。
//!
//! 保存先は data/enroll/<名前>/（take1〜5.wav と enroll.json）。テイクは生の音で残し、
//! 参照に使う区間は、テイク全体にハイパスを掛けた音で選ぶ（crop_reference）。

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use umayado_audio::capture;
use umayado_audio::wav::MonoWavWriter;
use umayado_core::Config;
use umayado_core::NameDetector;
use umayado_core::wake::{Crop, MatchMode, REF_TAIL_S, crop_reference_checked};

use crate::collect::{Recorder, analyze, names_card_by_number, prompt};
use crate::localtime;
use crate::wakeio::{self, Enrollment, Take};

pub const STYLES: [(&str, &str); 5] = [
    ("普通", "いつもの場所から、普通の声で"),
    ("離れた場所", "部屋の離れた場所（3m ほど）から"),
    ("だるそう", "いつもの場所から、だるそうに"),
    ("のばす", "いつもの場所から、最後をのばして"),
    (COMMAND, "いつもの場所から、間を空けず一息で"),
];
/// 名前のすぐ後に命令を続けて言うテイク。
const COMMAND: &str = "命令つき";
/// 命令つきのテイクで言う命令。
const COMMAND_TEXT: &str = "、照明点けて";

pub struct Args<'a> {
    pub name: &'a str,
    pub data_dir: &'a Path,
    pub device: Option<&'a str>,
    pub from_wav: &'a [PathBuf],
    pub phrase: &'a str,
    pub force: bool,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    let dir = wakeio::enroll_dir(a.data_dir, a.name);
    if dir.join("enroll.json").exists() && !a.force {
        bail!(
            "{} にはもう登録がある（作り直すなら --force）",
            dir.display()
        );
    }
    let (_, sha) = wakeio::load_model(cfg)?;
    let rate = cfg.features.sample_rate;
    let takes: Vec<(Vec<f32>, String)> = if !a.from_wav.is_empty() {
        // 3 本だけの登録（見張りモードの比較用）も作れる。
        if ![3, STYLES.len()].contains(&a.from_wav.len()) {
            bail!(
                "--from-wav は 3 本か {} 本（{}の順）",
                STYLES.len(),
                STYLES.map(|s| s.0).join("、")
            );
        }
        a.from_wav
            .iter()
            .map(|p| Ok((wakeio::read_mono(p, rate)?, format!("wav:{}", p.display()))))
            .collect::<Result<_>>()?
    } else {
        let dev_name = a
            .device
            .context("マイクを -d で名前指定する（または --from-wav）")?;
        if names_card_by_number(dev_name) {
            bail!(
                "マイクはカード番号ではなく名前で指定する（例 alsa:hw:CARD=UACDemoV10,DEV=0）: {dev_name}"
            );
        }
        let dev = capture::find_input_device(Some(dev_name))?;
        let (rec, desc) = Recorder::start(cfg, &dev)?;
        println!("取り込み {desc}");
        let mut ear = Ear::Mic(Box::new(rec));
        record_takes(cfg, &mut ear, &stdin_lines(), a.phrase, None)?
            .into_iter()
            .map(|x| (x, format!("mic:{dev_name}")))
            .collect()
    };
    save(cfg, a.name, a.data_dir, a.phrase, &takes, sha)
}

/// 録ったテイクから、参照の区間を選んで登録を書く。
pub fn save(
    cfg: &Config,
    name: &str,
    data_dir: &Path,
    phrase: &str,
    takes: &[(Vec<f32>, String)],
    sha: String,
) -> Result<()> {
    let dir = wakeio::enroll_dir(data_dir, name);
    let rate = cfg.features.sample_rate;

    std::fs::create_dir_all(&dir)?;
    let mut en = Enrollment {
        name: name.to_string(),
        phrase: phrase.to_string(),
        created: localtime::iso(SystemTime::now()),
        sample_rate: rate,
        highpass_hz: cfg.highpass.cutoff_hz,
        model_sha256: sha,
        takes: Vec::new(),
        calibrated: None,
    };
    for (i, ((x, source), (style, _))) in takes.iter().zip(STYLES).enumerate() {
        let hp = wakeio::highpassed(cfg, x)?;
        let Crop {
            start: s,
            end: mut e,
            split,
        } = crop_reference_checked(&hp, rate)
            .with_context(|| format!("{style} のテイクに声の区間が見つからない"))?;
        if split {
            bail!(
                "{style} のテイクは、声が 2 つに割れている（「おーい」と名前のあいだが空いた疑い）。別のテイクを使う"
            );
        }
        if *style == *COMMAND {
            e = name_end(cfg, &takes[..3], &hp, s)?.min(e);
        }
        let file = format!("take{}.wav", i + 1);
        let mut w = MonoWavWriter::create(&dir.join(&file), rate)?;
        w.write(x)?;
        w.finalize()?;
        println!(
            "  {style}: {:.2}〜{:.2} 秒（{:.2} 秒）を参照にする",
            s as f64 / rate as f64,
            e as f64 / rate as f64,
            (e - s) as f64 / rate as f64
        );
        en.takes.push(Take {
            file,
            style: style.to_string(),
            crop: [s, e],
            source: source.clone(),
        });
    }
    std::fs::write(dir.join("enroll.json"), serde_json::to_string_pretty(&en)?)?;

    check_takes(cfg, &dir, &en)?;
    println!("登録した: {}", dir.display());
    Ok(())
}

/// 登録の確認。1 本ずつ、ほかの登録音だけで聞き取れそうかを、待ち受けと同じ比べ方で調べて出す。
fn check_takes(cfg: &Config, dir: &Path, en: &Enrollment) -> Result<()> {
    let mut plain = cfg.clone();
    plain.wake.use_calibrated = false; // しきい値はこのあと calibrate で決める
    let (mut det, _, _) = wakeio::build_detector(&plain, dir)?;
    det.set_reset_on_detect(false);
    let segs = wakeio::reference_segments(cfg, dir, en)?;
    let rate = cfg.features.sample_rate;
    let limit = cfg.wake.max_threshold;
    println!("登録音どうしの近さ（小さいほど近い。目安は {limit} 未満）:");
    let mut far = false;
    for (i, t) in en.takes.iter().enumerate() {
        let mut others = segs.clone();
        others.remove(i);
        det.set_references(&others)?;
        det.reset();
        let mut x = wakeio::highpassed(cfg, &wakeio::read_mono(&dir.join(&t.file), rate)?)?;
        // 言い終わってすぐ止めた録音でも、名前の終わりまで比べる。
        x.extend(std::iter::repeat_n(0.0, rate as usize / 2));
        let (mut steps, mut events) = (Vec::new(), Vec::new());
        det.push(&x, &mut steps, &mut events)?;
        let d = steps.iter().fold(f64::INFINITY, |m, s| m.min(s.distance));
        let ok = d < limit;
        far |= !ok;
        println!(
            "  {} {}: ほかの {} 本との距離 {d:.3}",
            if ok { "○" } else { "△" },
            t.style,
            others.len()
        );
    }
    println!(
        "  {limit} は、しきい値の上限です。実際のしきい値は、このあと部屋の音から決まり、これより低くなることもあります。"
    );
    if far {
        println!(
            "  △ の言い方は、ほかの登録音からは聞き取れず、その 1 本だけが頼りです。言い方が違うだけなら、そのままでかまいません。"
        );
        println!("  言い間違いや物音に心当たりがあれば、録り直してください。");
    }
    Ok(())
}

/// 命令つきのテイクで、名前が終わる位置（余白つき）。先の 3 本との距離がいちばん小さい窓の末尾とする。
fn name_end(cfg: &Config, plain: &[(Vec<f32>, String)], hp: &[f32], from: usize) -> Result<usize> {
    let rate = cfg.features.sample_rate as usize;
    let tail = (REF_TAIL_S * rate as f64) as usize;
    let mut wake = cfg.wake.clone();
    wake.match_mode = MatchMode::RefLen;
    let (model, _) = wakeio::load_model(cfg)?;
    let mut det = NameDetector::new(wake, &model, rate as u32)?;
    let mut segs = Vec::new();
    for (x, _) in plain {
        let y = wakeio::highpassed(cfg, x)?;
        let c = crop_reference_checked(&y, rate as u32).context("声の区間が見つからない")?;
        segs.push(y[c.start..c.end - tail].to_vec());
    }
    det.set_references(&segs)?;
    let n = (cfg.wake.buffer_s * rate as f32) as usize;
    let mut best = (f64::INFINITY, hp.len());
    let mut w = vec![0.0; n];
    for end in (from + rate / 2..=hp.len()).step_by(rate / 20) {
        let a = end.saturating_sub(n);
        w.fill(0.0);
        w[n - (end - a)..].copy_from_slice(&hp[a..end]);
        let (d, _) = det.distance_to_refs(&w)?;
        if d < best.0 {
            best = (d, end);
        }
    }
    Ok((best.1 + tail).min(hp.len()))
}

/// 時間で自動の録音: 話す場所へ歩く時間と、録る時間 [秒]。
const TIMER_WAIT_S: u64 = 10;
const TIMER_RECORD_S: u64 = 8;

/// 画面から離れて録るときのために、時間で始めて時間で止める。キーの音も足音も入らない。
/// `begin` は直前 1 秒の音も拾うので、着いてから 1 秒は静かに待ってもらう。中断なら false。
fn timed(ear: &Ear, rx: &Receiver<String>) -> Result<bool> {
    println!(
        "  Enter のあと {TIMER_WAIT_S} 秒で録り始め、{TIMER_RECORD_S} 秒で止めます。画面は見なくて大丈夫です。"
    );
    println!(
        "  Enter を押したら話す場所へ行き、ゆっくり {} まで数えてから 1 回言ってください。言ったあとも、{TIMER_RECORD_S} 秒ほど動かずに待ちます。",
        TIMER_WAIT_S + 2
    );
    if prompt(rx, "  Enter で開始 ")? == "q" {
        return Ok(false);
    }
    println!("  {TIMER_WAIT_S} 秒待っています（q で中断）");
    if !pause(ear, rx, TIMER_WAIT_S)? {
        return Ok(false);
    }
    ear.begin();
    println!("  ● 録音中…（{TIMER_RECORD_S} 秒で自動で止まる）");
    pause(ear, rx, TIMER_RECORD_S)
}

/// 決めた秒数だけ待つ。q なら false。WAV から取るとき（試験用）は待たない。
fn pause(ear: &Ear, rx: &Receiver<String>, seconds: u64) -> Result<bool> {
    if matches!(ear, Ear::Wav(_)) {
        return Ok(true);
    }
    let until = Instant::now() + Duration::from_secs(seconds);
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(a) if a.trim().eq_ignore_ascii_case("q") => return Ok(false),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => bail!("入力が閉じた"),
        }
    }
    Ok(true)
}

/// テイクの取り口。WAV は試験用で、マイクと同じ手順を通す。
pub enum Ear {
    Mic(Box<Recorder>),
    Wav(std::collections::VecDeque<PathBuf>),
}

impl Ear {
    pub fn begin(&self) {
        if let Ear::Mic(r) = self {
            r.begin();
        }
    }

    /// 録音を終えて、音（16kHz モノラル）と生のピークを返す。
    pub fn end(&mut self, rate: u32) -> Result<(Vec<f32>, f32)> {
        match self {
            Ear::Mic(r) => {
                let x = r.end();
                if r.device_lost() {
                    bail!("マイクが外れた");
                }
                Ok(x)
            }
            Ear::Wav(q) => {
                let p = q.pop_front().context("試験用の WAV が足りない")?;
                let x = wakeio::read_mono(&p, rate)?;
                let peak = x.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
                Ok((x, peak))
            }
        }
    }
}

/// 標準入力を 1 行ずつ受け取る。
pub fn stdin_lines() -> Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if tx.send(line.unwrap_or_default()).is_err() {
                break;
            }
        }
    });
    rx
}

/// 5 本を順に録る。`keep` があれば、録れたテイクをそこに置き、次に呼んだときは続きから始める。
pub fn record_takes(
    cfg: &Config,
    ear: &mut Ear,
    rx: &Receiver<String>,
    phrase: &str,
    keep: Option<&Path>,
) -> Result<Vec<Vec<f32>>> {
    println!("操作: Enter=録音開始 / 録音中 Enter=停止 / 停止後 Enter=次へ・r=録り直し / q=中断");
    println!(
        "      t=時間で自動の録音（マイクと画面が離れていて、操作の音や足音が入るときに使う）"
    );
    let stopped = if keep.is_some() {
        "中断した（録れた分は残してある）"
    } else {
        "中断した（登録は保存していない）"
    };
    let rate = cfg.features.sample_rate;
    let mut out = Vec::new();
    for (i, (style, how)) in STYLES.iter().enumerate() {
        let kept = keep.map(|d| d.join(format!("take{}.wav", i + 1)));
        if let Some(p) = kept.as_deref().filter(|p| p.exists()) {
            println!("[{}/{}] {style}: 前に録った分を使う", i + 1, STYLES.len());
            out.push(wakeio::read_mono(p, rate)?);
            continue;
        }
        loop {
            println!();
            let cmd = if *style == COMMAND { COMMAND_TEXT } else { "" };
            println!(
                "[{}/{}] {style}: {how}「{phrase}{cmd}」",
                i + 1,
                STYLES.len()
            );
            match prompt(rx, "  Enter で録音開始 / t=時間で自動 ")?.as_str() {
                "q" => bail!("{stopped}"),
                "t" | "ｔ" => {
                    if !timed(ear, rx)? {
                        bail!("{stopped}");
                    }
                }
                _ => {
                    ear.begin();
                    prompt(rx, "  ● 録音中… 言い終わったら Enter ")?;
                }
            }
            let (x, raw_peak) = ear.end(rate)?;
            let lv = analyze(&x, raw_peak, rate, &cfg.highpass)?;
            let hp = wakeio::highpassed(cfg, &x)?;
            let crop = crop_reference_checked(&hp, rate);
            println!(
                "  {:.1} 秒、声 {:.1} dBFS / 背景 {:.1} dBFS（差 {:.1} dB）、ピーク {:.1} dBFS{}",
                x.len() as f64 / rate as f64,
                lv.loud_dbfs,
                lv.floor_dbfs,
                lv.loud_dbfs - lv.floor_dbfs,
                lv.raw_peak_dbfs,
                match crop {
                    Some(c) => format!(
                        "、声の区間 {:.2} 秒",
                        (c.end - c.start) as f64 / rate as f64
                    ),
                    None => "、声の区間が見つからない".into(),
                }
            );
            let mut warn = Vec::new();
            if lv.raw_peak_dbfs >= cfg.collect.clip_dbfs as f64 {
                warn.push("音割れ");
            }
            if lv.loud_dbfs - lv.floor_dbfs < cfg.collect.min_snr_db as f64 {
                warn.push("声が小さい");
            }
            if crop.is_none() {
                warn.push("声の区間なし");
            }
            let split = crop.is_some_and(|c| c.split);
            if split {
                warn.push("声が 2 つに割れている（「おーい」のあとを空けずに言う）");
            }
            if !warn.is_empty() {
                println!("  ⚠ {}", warn.join("、"));
            }
            let ans = prompt(rx, "  Enter=次へ / r=録り直し / q=中断 ")?;
            match ans.as_str() {
                "q" => bail!("{stopped}"),
                "r" => continue,
                _ if crop.is_none() || split => {
                    println!("  名前を切り出せないので録り直す");
                    continue;
                }
                _ => {
                    if let Some(p) = &kept {
                        // 書きかけを残さないよう、別名で書いてから置き換える。
                        let tmp = p.with_extension("tmp");
                        let mut w = MonoWavWriter::create(&tmp, rate)?;
                        w.write(&x)?;
                        w.finalize()?;
                        std::fs::rename(&tmp, p)?;
                    }
                    out.push(x);
                    break;
                }
            }
        }
    }
    if let Ear::Mic(rec) = ear
        && let (xr, ov) = rec.glitches()
        && (xr > 0 || ov > 0)
    {
        println!("取りこぼし: xrun {xr} 回、SPSC オーバーラン {ov} 回");
    }
    Ok(out)
}
