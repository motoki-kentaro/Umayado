//! setup: 初めての設定を順に案内する。
//!
//! モデル → マイク → 名前 → 登録（5 本） → 部屋の音からしきい値 → 試し → 常駐。
//! 済んだ段階は setup.json に残し、途中でやめても同じコマンドで続きから始まる。
//! 置き場所（既定 ~/.local/share/umayado）の外に書くのは、常駐を選んだときの systemd の設定だけ。

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use umayado_audio::capture;
use umayado_audio::wav::MonoWavWriter;
use umayado_core::Config;
use umayado_core::utterance::Outcome;

use crate::calibrate::Scanner;
use crate::collect::{Recorder, analyze, names_card_by_number};
use crate::enroll::{self, Ear};
use crate::hear::Hearing;
use crate::wakeio::write_atomic;
use crate::{aging, calibrate, localtime, wakeio};

const NAME: &str = "default";
const CONFIG: &str = "umayado.toml";
const DATA: &str = "data";
const PARTIAL: &str = "data/enroll/partial";
const AMBIENT: &str = "data/ambient";
/// これより短い呼び名は、似た音に反応しやすいとみて注意する [拍]（仮の値）。
const MIN_MORAE: usize = 6;
/// マイクの確かめで、声が届いたとみなす背景との差 [dB]。部屋の音だけで 11 dB 出たことがある（仮の値）。
const MIN_VOICE_DB: f64 = 15.0;
/// 部屋の音を区切る長さ [秒]。中断したときに失うのは、最後の 1 つだけ。
const SEGMENT_S: u64 = 60;
const MODEL_URL: &str = "https://raw.githubusercontent.com/st-matskevich/local-wake/v0.1.2/lwake/models/speech-embedding.onnx";

const TEMPLATE: &str = r#"# Umayado の設定（umayado setup が作った）。書かなかった項目は初期値になる。

[wake]
model_path = "models/speech-embedding.onnx"
model_sha256 = "0140c2b1455c016783f9b859e16f47b5187c69079503cd053f406b86f9094560"
match_mode = "reflen"     # 登録した声と同じ長さだけを比べる
use_calibrated = true     # しきい値は、部屋の音から決めたものを使う

[hear]
device = ""
name = "default"
out_dir = "data/heard"    # 聞き取った声の保存先
keep_days = 7.0           # これより古い声は消す
max_bytes = 1073741824    # 合計 1GB を超えたら古いものから消す

# フック（聞き取ったあとに動かすもの）は、ここに [[hook]] で足す。
# 書かなければ、何も起動せず、どこへも送らない。
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Step {
    /// マイクを選ぶ
    Mic,
    /// 名前を決める
    Name,
    /// 声を登録する
    Enroll,
    /// 部屋の音からしきい値を決める
    Calibrate,
    /// 試しに呼ぶ
    Try,
    /// 常駐させる
    Service,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    device: Option<String>,
    phrase: Option<String>,
    enrolled: bool,
    calibrated: bool,
    tried: bool,
    /// 常駐させるかを決めた（させない、も含む）。
    service: bool,
}

impl State {
    fn load() -> Result<Self> {
        match std::fs::read_to_string("setup.json") {
            Ok(t) => serde_json::from_str(&t).context("setup.json の形式が不正"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).context("setup.json を読めない"),
        }
    }

    fn save(&self) -> Result<()> {
        write_atomic(
            Path::new("setup.json"),
            &serde_json::to_string_pretty(self)?,
        )
    }

    /// この段階と、それに頼る後の段階を、まだの状態に戻す。
    fn reset_from(&mut self, step: Step) {
        self.service = false;
        if step <= Step::Try {
            self.tried = false;
        }
        if step <= Step::Calibrate {
            self.calibrated = false;
        }
        if step <= Step::Enroll {
            self.enrolled = false;
        }
        if step == Step::Name {
            self.phrase = None;
        }
        if step == Step::Mic {
            self.device = None;
        }
    }
}

/// 質問する。q なら中断。
fn ask(rx: &Receiver<String>, msg: &str) -> Result<String> {
    print!("{msg}");
    std::io::stdout().flush()?;
    let a = rx.recv().context("入力が閉じた")?.trim().to_string();
    if a.eq_ignore_ascii_case("q") || a == "ｑ" {
        bail!("中断した。同じコマンドで続きから始まる");
    }
    Ok(a)
}

/// はい・いいえ。Enter だけなら「いいえ」。
fn yes(rx: &Receiver<String>, msg: &str) -> Result<bool> {
    let a = ask(rx, &format!("{msg} [y/N] "))?.to_lowercase();
    Ok(matches!(a.as_str(), "y" | "yes" | "ｙ" | "はい"))
}

pub fn run(
    home: Option<&Path>,
    redo: Option<Step>,
    minutes: Option<u32>,
    test_wavs: Option<&Path>,
) -> Result<()> {
    if minutes == Some(0) {
        bail!("--minutes は 1 以上");
    }
    let home = match home {
        Some(h) => h.to_path_buf(),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME がない")?)
            .join(".local/share/umayado"),
    };
    let test = test_wavs
        .map(|d| d.canonicalize().context("--test-wavs のフォルダがない"))
        .transpose()?;
    // 声を置くので、本人だけが読めるようにする（すでにあるフォルダの権限は変えない）。
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)
        .with_context(|| format!("{} を作れない", home.display()))?;
    let home = home.canonicalize()?;
    std::env::set_current_dir(&home)?;
    std::fs::create_dir_all("models")?;
    if !Path::new(CONFIG).exists() {
        write_atomic(Path::new(CONFIG), TEMPLATE)?;
    }
    let mut st = State::load()?;
    if let Some(s) = redo {
        st.reset_from(s);
        st.save()?;
        if s <= Step::Enroll {
            set_aside(Path::new(PARTIAL))?;
        }
        if s <= Step::Calibrate {
            set_aside(Path::new(AMBIENT))?;
        }
    }
    println!(
        "厩戸（うまやど）の設定をします。どこでも q で中断でき、同じコマンドで続きから始まります。"
    );
    println!("置き場所: {}", home.display());
    println!("声や部屋の音は、このフォルダの中だけに置きます。どこへも送りません。");
    let rx = enroll::stdin_lines();
    let cfg = crate::load_config(Some(Path::new(CONFIG)))?;
    model(&cfg, &rx)?;

    let mut ears = Ears {
        cfg: &cfg,
        test,
        device: String::new(),
    };
    println!("\n[1/6] マイク");
    if st.device.is_none() {
        let d = pick_mic(&cfg, &rx, &mut ears)?;
        let text = std::fs::read_to_string(CONFIG)?;
        write_atomic(
            Path::new(CONFIG),
            &set_key(
                &text,
                "hear",
                "device",
                &toml::Value::from(d.as_str()).to_string(),
            )?,
        )?;
        st.device = Some(d);
        st.save()?;
    }
    ears.device = st.device.clone().unwrap();
    println!("  ✓ {}", ears.device);

    println!("\n[2/6] 名前");
    if st.phrase.is_none() {
        st.phrase = Some(pick_name(&rx)?);
        st.save()?;
    }
    let phrase = st.phrase.clone().unwrap();
    println!("  ✓ 「{phrase}」");

    println!("\n[3/6] 声の登録");
    let dir = wakeio::enroll_dir(Path::new(DATA), NAME);
    if !st.enrolled {
        register(&cfg, &rx, &mut ears, &phrase, &dir)?;
        st.enrolled = true;
        st.save()?;
    }
    println!("  ✓ 登録済み");

    println!("\n[4/6] しきい値（どこまで似ていたら反応するか）");
    if !st.calibrated {
        // 録りかけの部屋の音があれば、その続き。
        let listen = minutes.is_some() || redo == Some(Step::Calibrate) || !segments()?.is_empty();
        if !listen {
            start_now(&cfg, &dir)?;
        } else {
            let minutes = minutes.unwrap_or(calibrate::MIN_MINUTES as u32);
            let scanner = listen_room(&cfg, &rx, &mut ears, minutes, &dir)?;
            decide_threshold(&cfg, &rx, &dir, scanner)?;
        }
        st.calibrated = true;
        st.save()?;
    }
    println!("  ✓ 決定済み");

    println!("\n[5/6] 試しに呼ぶ");
    if !st.tried {
        try_out(&cfg, &rx, &mut ears, &phrase, &dir)?;
        st.tried = true;
        st.save()?;
    }
    println!("  ✓ 確認済み");

    println!("\n[6/6] 常駐");
    if !st.service {
        service(&rx, &home)?;
        st.service = true;
        st.save()?;
    }
    println!("\n設定が終わりました。");
    println!("  手で動かす: {}", hear_command(&home)?);
    println!("  設定: {}", home.join(CONFIG).display());
    println!("  やり直す: setup に --redo mic / name / enroll / calibrate / try / service");
    println!("  聞き取ったあとに何かを動かすには、設定に [[hook]] を足します（docs/hooks.md）。");
    println!("  今はフックを足すまで、声を切り出して保存するだけです。");
    Ok(())
}

/// 消さずに、日時を付けて脇へよける。
fn set_aside(p: &Path) -> Result<()> {
    if !p.exists() {
        return Ok(());
    }
    let base = format!("{}.{}", p.display(), localtime::compact(SystemTime::now()));
    let mut to = PathBuf::from(&base);
    let mut k = 2;
    while to.exists() {
        to = PathBuf::from(format!("{base}-{k}"));
        k += 1;
    }
    std::fs::rename(p, &to)?;
    println!("前の {} は {} に残した", p.display(), to.display());
    Ok(())
}

/// 計算の部品とモデルがあり、ハッシュが合うまで進まない。自動では取りに行かない。
fn model(cfg: &Config, rx: &Receiver<String>) -> Result<()> {
    if let Err(e) = wakeio::load_runtime(cfg) {
        bail!("{e:#}\n厩戸のフォルダで ./install.sh をもう一度実行すると、取り方を案内します");
    }
    loop {
        let e = match wakeio::load_model(cfg) {
            Ok(_) => return Ok(()),
            Err(e) => e,
        };
        println!("\n声を数値に変えるモデル（2.4MB）が使えません: {e}");
        println!("厩戸には同梱していません。別の端末で、次を実行してください。");
        println!(
            "  curl -fL -o '{}' {MODEL_URL}",
            std::path::absolute(&cfg.wake.model_path)?.display()
        );
        println!(
            "（Google の speech_embedding を、local-wake が ONNX に変えたもの。取ったあと、中身を SHA-256 で確かめます）"
        );
        ask(rx, "  置いたら Enter ")?;
    }
}

/// 音の取り口。試験では WAV を使う。
struct Ears<'a> {
    cfg: &'a Config,
    test: Option<PathBuf>,
    device: String,
}

impl Ears<'_> {
    fn open(&self, kind: &str) -> Result<Ear> {
        if let Some(d) = &self.test {
            let mut v: Vec<PathBuf> = std::fs::read_dir(d.join(kind))
                .with_context(|| format!("試験用の {kind}/ がない"))?
                .map(|e| Ok(e?.path()))
                .collect::<Result<_>>()?;
            v.sort();
            return Ok(Ear::Wav(VecDeque::from(v)));
        }
        let hint = "マイクを開けない。ほかのプログラムが使っていないか確かめる（常駐中の厩戸なら systemctl --user stop umayado で止まる）";
        let dev = capture::find_input_device(Some(&self.device)).context(hint)?;
        let (rec, _) = Recorder::start(self.cfg, &dev).context(hint)?;
        Ok(Ear::Mic(Box::new(rec)))
    }
}

/// PipeWire や PulseAudio を通す入口。スマホをマイクにするなど、機械に直接つながっていない音はここから取る。
const SOUND_SERVERS: [&str; 2] = ["alsa:pipewire", "alsa:pulse"];

/// 選べる入口を、出す順に並べる。直接つながったマイクが先で、PipeWire などは最後に 1 つだけ。
fn mic_choices(ids: &[&str]) -> Vec<usize> {
    // 番号の指定は再起動で変わるので出さない。
    let mut v: Vec<usize> = (0..ids.len())
        .filter(|&i| ids[i].starts_with("alsa:hw:") && !names_card_by_number(ids[i]))
        .collect();
    v.extend(
        SOUND_SERVERS
            .iter()
            .find_map(|s| ids.iter().position(|id| id == s)),
    );
    v
}

fn pick_mic(cfg: &Config, rx: &Receiver<String>, ears: &mut Ears) -> Result<String> {
    if ears.test.is_some() {
        return Ok("alsa:null".into());
    }
    loop {
        let all = capture::list_input_devices()?;
        let ids: Vec<&str> = all.iter().map(|d| d.id.as_str()).collect();
        let list: Vec<_> = mic_choices(&ids).into_iter().map(|i| &all[i]).collect();
        if list.is_empty() {
            ask(rx, "  マイクが見つからない。つないだら Enter ")?;
            continue;
        }
        let server = |id: &str| SOUND_SERVERS.contains(&id);
        let direct = list.iter().any(|d| !server(&d.id));
        if !direct {
            println!("  直接つながったマイクは見つかりません。USB マイクなら、つないでから r。");
        }
        for (i, d) in list.iter().enumerate() {
            println!("  {}. {}（{}）", i + 1, d.name, d.id);
            if server(&d.id) {
                println!(
                    "     … パソコンの音の設定で「既定の入力」にしてあるマイク。スマホをマイクにしているときなどに使う"
                );
            }
        }
        // 直接つながったマイクがないときは、つなぎ忘れかもしれないので、Enter だけでは決めない。
        let a = ask(
            rx,
            if direct {
                "  使うマイクの番号（Enter=1 / r=探し直す） "
            } else {
                "  使うマイクの番号（r=探し直す） "
            },
        )?;
        if a.eq_ignore_ascii_case("r") || (a.is_empty() && !direct) {
            continue;
        }
        let i = if a.is_empty() {
            Some(1)
        } else {
            a.parse::<usize>().ok()
        };
        let Some(d) = i.and_then(|i| i.checked_sub(1)).and_then(|i| list.get(i)) else {
            println!("  番号で選んでください。");
            continue;
        };
        ears.device = d.id.clone();
        let mut ear = match ears.open("") {
            Ok(e) => e,
            Err(e) => {
                println!("  使えない: {e:#}");
                continue;
            }
        };
        ask(
            rx,
            "  音を確かめます。Enter を押してから、普段の声で 3 秒ほど話してください ",
        )?;
        ear.begin();
        std::thread::sleep(Duration::from_secs(4));
        let (x, peak) = ear.end(cfg.features.sample_rate)?;
        let lv = analyze(&x, peak, cfg.features.sample_rate, &cfg.highpass)?;
        let snr = lv.loud_dbfs - lv.floor_dbfs;
        println!("  声 {:.0} dBFS、背景との差 {snr:.0} dB", lv.loud_dbfs);
        if lv.raw_peak_dbfs >= cfg.collect.clip_dbfs as f64 {
            println!("  ⚠ 音が割れています。マイクの音量を下げるか、離してください。");
        } else if snr.is_nan() || snr < MIN_VOICE_DB {
            println!("  ⚠ 声が小さいか、届いていません。");
        } else {
            println!("  声が届いています。");
        }
        if ask(rx, "  Enter=このマイクを使う / r=選び直す ")?.to_lowercase() != "r" {
            return Ok(d.id.clone());
        }
    }
}

/// ひらがな・カタカナの拍の数。ほかの文字があれば None。
fn morae(s: &str) -> Option<usize> {
    let mut n = 0;
    for c in s.chars() {
        match c {
            'ゃ' | 'ゅ' | 'ょ' | 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'ゎ' | 'ャ' | 'ュ' | 'ョ'
            | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ヮ' => {}
            'ー' | 'ぁ'..='ゖ' | 'ァ'..='ヺ' => n += 1,
            _ => return None,
        }
    }
    Some(n)
}

fn has_call(s: &str) -> bool {
    [
        "おーい",
        "おおい",
        "オーイ",
        "ねえ",
        "ねぇ",
        "ねー",
        "ネエ",
        "へい",
        "ヘイ",
    ]
    .iter()
    .any(|c| s.starts_with(c))
}

fn pick_name(rx: &Receiver<String>) -> Result<String> {
    println!("  「おーい」を付けて呼ぶと、短い名前でも、似た音と間違えにくくなります。");
    loop {
        let name = ask(rx, "  名前（例 Muse） ")?;
        if name.is_empty() || name.chars().any(char::is_control) {
            continue;
        }
        // 長さは読みで数える。
        let read = match morae(&name) {
            Some(n) => n,
            None => match morae(&ask(rx, "  読み（ひらがな。例 みゅーず） ")?) {
                Some(n) if n > 0 => n,
                _ => {
                    println!("  読みは、ひらがなかカタカナで入れてください。");
                    continue;
                }
            },
        };
        let (mut phrase, mut length) = (name.clone(), read);
        if !has_call(&name) {
            let long = format!("おーい{name}");
            let a = ask(
                rx,
                &format!("  「{long}」と呼ぶことにします。Enter=これにする / n=「{name}」だけ / r=入れ直す "),
            )?
            .to_lowercase();
            match a.as_str() {
                "" | "y" => {
                    phrase = long;
                    length += 3;
                }
                "n" => {}
                _ => continue,
            }
        }
        if length < MIN_MORAE
            && !yes(
                rx,
                &format!(
                    "  ⚠「{phrase}」は短いので、テレビなどの似た音に反応しやすくなります。それでも使いますか？"
                ),
            )?
        {
            continue;
        }
        return Ok(phrase);
    }
}

fn register(
    cfg: &Config,
    rx: &Receiver<String>,
    ears: &mut Ears,
    phrase: &str,
    dir: &Path,
) -> Result<()> {
    println!("  言い方を変えて 5 回録ります。テレビは消してください。");
    let (_, sha) = wakeio::load_model(cfg)?;
    let mut ear = ears.open("mic")?;
    loop {
        std::fs::create_dir_all(PARTIAL)?;
        let source = format!("mic:{}", ears.device);
        let takes: Vec<_> =
            enroll::record_takes(cfg, &mut ear, rx, phrase, Some(Path::new(PARTIAL)))?
                .into_iter()
                .map(|x| (x, source.clone()))
                .collect();
        set_aside(dir)?;
        match enroll::save(cfg, NAME, Path::new(DATA), phrase, &takes, sha.clone()) {
            Ok(()) => {
                // 登録に写したので、途中の置き場は要らない。
                std::fs::remove_dir_all(PARTIAL)?;
                return Ok(());
            }
            Err(e) => {
                println!("  この 5 本では登録できなかった: {e:#}");
                set_aside(Path::new(PARTIAL))?;
                ask(rx, "  もう一度、初めから録ります。Enter ")?;
            }
        }
    }
}

fn segments() -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = match std::fs::read_dir(AMBIENT) {
        Ok(d) => d.map(|e| Ok(e?.path())).collect::<Result<_>>()?,
        Err(_) => Vec::new(),
    };
    v.retain(|p| p.extension().is_some_and(|e| e == "wav"));
    v.sort();
    Ok(v)
}

/// 部屋の音を待たずに、厳しめの仮のしきい値で使い始める。
fn start_now(cfg: &Config, dir: &Path) -> Result<()> {
    let t = aging::begin(cfg, dir)?;
    println!("  厳しめの仮のしきい値（{t:.3}）で、すぐ使い始めます。");
    println!(
        "  使いながら、声や物音のある時間が {} 分たまったら、この部屋に合わせて一度だけ決め直します（慣らし）。",
        calibrate::MIN_MINUTES
    );
    println!(
        "  それまでは、聞き逃しが多めです。反応しなければ、10 秒以内にもう一度呼んでください。"
    );
    println!(
        "  先に部屋の音を {} 分聞かせて決めるなら、あとで setup --redo calibrate。",
        calibrate::MIN_MINUTES
    );
    Ok(())
}

/// 部屋の音を録りながら、録り終えた分から順に、裏で計算を進める。待ち受けと同じ計算なので、録音に追いつく。
fn listen_room(
    cfg: &Config,
    rx: &Receiver<String>,
    ears: &mut Ears,
    minutes: u32,
    dir: &Path,
) -> Result<Scanner> {
    let rate = cfg.features.sample_rate;
    std::fs::create_dir_all(AMBIENT)?;
    let need = minutes as usize;
    let scanner = Scanner::start(cfg, dir);
    let before = segments()?;
    let mut have = before.len();
    // 前に録った分も、始めから計算し直す。
    before.into_iter().for_each(|p| scanner.push(p));
    if have >= need {
        return Ok(scanner);
    }
    println!("  普段の部屋の音を {need} 分聞いて、反応してはいけない音を調べます。");
    println!(
        "  テレビをつけて、いつも通りに過ごしてください。静かなだけの部屋では、うまく決まりません。"
    );
    println!(
        "  そのあいだ、登録した名前は呼ばないでください。録った音は、決め終わったら消します。"
    );
    if (need as f64) < calibrate::MIN_MINUTES {
        println!(
            "  ⚠ {need} 分では短い。普段使うなら {} 分以上で決めてください。",
            calibrate::MIN_MINUTES
        );
    }
    if have > 0 {
        println!("  前に聞いた {have} 分の続きから始めます。");
    }
    ask(rx, "  始めるなら Enter ")?;
    let mut ear = ears.open("ambient")?;
    while have < need {
        ear.begin();
        if matches!(ear, Ear::Mic(_)) {
            let until = Instant::now() + Duration::from_secs(SEGMENT_S);
            while let Some(left) = until.checked_duration_since(Instant::now()) {
                match rx.recv_timeout(left) {
                    Ok(a) if a.trim().eq_ignore_ascii_case("q") => {
                        bail!("中断した（{have} 分まで聞いた）。同じコマンドで続きから始まる")
                    }
                    Ok(_) => println!("  聞いています（q で中断）"),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => bail!("入力が閉じた"),
                }
            }
        }
        let (x, _) = ear.end(rate)?;
        // 書きかけを数えないよう、別名で書いてから置き換える。
        let p = Path::new(AMBIENT).join(format!("{have:04}.wav"));
        let tmp = p.with_extension("tmp");
        let mut w = MonoWavWriter::create(&tmp, rate)?;
        w.write(&x)?;
        w.finalize()?;
        std::fs::rename(&tmp, &p)?;
        scanner.push(p);
        have += 1;
        println!("  {have}/{need} 分");
    }
    if let Ear::Mic(r) = &ear {
        let (xr, ov) = r.glitches();
        if xr + ov > 0 {
            println!("  取りこぼし: xrun {xr} 回、オーバーラン {ov} 回");
        }
    }
    Ok(scanner)
}

fn decide_threshold(
    cfg: &Config,
    rx: &Receiver<String>,
    dir: &Path,
    scanner: Scanner,
) -> Result<()> {
    let rate = cfg.features.sample_rate;
    println!("  残りを計算しています（ほとんどは、録りながら済ませてあります）…");
    let (wavs, all) = scanner.finish()?;
    let mut spans: Vec<(String, f64, f64)> = Vec::new();
    let mut found = calibrate::without(cfg, &all, &wavs, &spans);
    // 上限より低くなるときだけ聞く。本物の呼びかけが混ざっていたら、除いて決め直す。
    while let Some(&(d, i, t)) = found.first() {
        if d * calibrate::FACTOR >= cfg.wake.max_threshold {
            break;
        }
        let file = wavs[i].file_name().context("ファイル名がない")?;
        let file = file.to_string_lossy().into_owned();
        let x = wakeio::read_mono(&wavs[i], rate)?;
        let (from, to) = ((t - cfg.wake.buffer_s as f64 - 0.5).max(0.0), t + 0.5);
        let at = |s: f64| ((s * rate as f64) as usize).min(x.len());
        let near = Path::new(DATA).join("near.wav");
        let mut w = MonoWavWriter::create(&near, rate)?;
        w.write(&x[at(from)..at(to)])?;
        w.finalize()?;
        println!("  登録した声にいちばん近い音です（距離 {d:.3}）。");
        println!(
            "    聞くには: aplay '{}'",
            std::path::absolute(&near)?.display()
        );
        if !yes(
            rx,
            "  これは、誰かが本当に名前を呼んだ声ですか？（分からなければ Enter）",
        )? {
            break;
        }
        spans.push((file, from, to));
        found = calibrate::without(cfg, &all, &wavs, &spans);
    }
    let excluded: Vec<String> = spans
        .iter()
        .map(|(f, a, b)| format!("{f}:{a:.2}-{b:.2}"))
        .collect();
    calibrate::save(cfg, dir, &found, &excluded)?;
    // ここで録った部屋の音だけを消す。
    std::fs::remove_dir_all(AMBIENT)?;
    let _ = std::fs::remove_file(Path::new(DATA).join("near.wav"));
    println!("  録った部屋の音は消しました。");
    Ok(())
}

fn try_out(
    cfg: &Config,
    rx: &Receiver<String>,
    ears: &mut Ears,
    phrase: &str,
    dir: &Path,
) -> Result<()> {
    let rate = cfg.features.sample_rate;
    let mut ear = ears.open("try")?;
    let aging = wakeio::load_enrollment(dir)?
        .calibrated
        .is_some_and(|c| c.aging);
    loop {
        println!(
            "  いつもの場所から「{phrase}、照明点けて」と 3 回呼びます（まだ何も動きません）。"
        );
        let mut ok = 0;
        for i in 1..=3 {
            ask(rx, &format!("  [{i}/3] Enter を押してから呼ぶ "))?;
            ear.begin();
            ask(rx, "    ● 言い終わったら Enter ")?;
            let (mut x, _) = ear.end(rate)?;
            // 言い終わりの決着がつくまで、無音を足す。
            let u = &cfg.utterance;
            let pad = u.start_timeout_s.max(u.end_silence_s) + 0.5;
            x.extend(std::iter::repeat_n(0.0, (pad * rate as f32) as usize));
            let (mut hearing, _) = Hearing::new(cfg, dir)?;
            let (mut found, mut out) = (Vec::new(), Vec::new());
            hearing.push(&x, &mut found, &mut out)?;
            let heard = found.iter().find(|f| f.near.is_none());
            let speech = out
                .iter()
                .any(|r| matches!(r.outcome, Outcome::Speech { .. }));
            match (heard, speech) {
                (Some(f), true) => {
                    ok += 1;
                    println!(
                        "    ○ 聞こえた（距離 {:.3}）。続きの一言も切り出せた",
                        f.distance
                    );
                }
                (Some(f), false) => {
                    println!(
                        "    △ 名前は聞こえた（距離 {:.3}）が、続きが取れなかった",
                        f.distance
                    )
                }
                (None, _) => match found.first() {
                    Some(f) => println!(
                        "    × 惜しい（距離 {:.3}、しきい値 {:.3}）",
                        f.distance,
                        hearing.threshold()
                    ),
                    None => println!("    × 聞こえなかった"),
                },
            }
        }
        println!("  3 回中 {ok} 回、最後まで聞き取れた。");
        if ok == 3 {
            return Ok(());
        }
        if aging && ok > 0 {
            println!(
                "  今は厳しめの仮のしきい値なので、届かないことがあります。続けて呼び直せば大丈夫です。"
            );
        }
        println!("  何度も届かないときは、q で中断し、setup --redo enroll で録り直してください。");
        println!("  部屋の音に本物の呼びかけが混ざっていたなら、--redo calibrate です。");
        if ask(rx, "  Enter=もう一度試す / n=このまま次へ ")?.to_lowercase() == "n" {
            return Ok(());
        }
    }
}

/// シェルの 1 語にする。
fn shell_word(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn hear_command(home: &Path) -> Result<String> {
    let exe = std::env::current_exe()?;
    Ok(format!(
        "{} --home {} hear",
        shell_word(&exe.to_string_lossy()),
        shell_word(&home.to_string_lossy())
    ))
}

/// systemd の設定の 1 語にする。
fn unit_word(p: &Path) -> Result<String> {
    let s = p.to_str().context("パスに読めない文字がある")?;
    if s.contains(['\n', '\r']) {
        bail!("パスに改行がある");
    }
    let s = s
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    Ok(format!("\"{s}\""))
}

fn unit(exe: &Path, home: &Path) -> Result<String> {
    // 始められなくても（マイクが未接続など）、あきらめずに 10 秒ごとに試す。
    Ok(format!(
        "# umayado setup が作った。止める: systemctl --user disable --now umayado
[Unit]
Description=Umayado ear (name detection and utterance capture)
StartLimitIntervalSec=0

[Service]
ExecStart={} --home {} hear
KillSignal=SIGINT
Restart=on-failure
RestartSec=10

[Install]
WantedBy=default.target
",
        unit_word(exe)?,
        unit_word(home)?
    ))
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .is_ok_and(|s| s.success())
}

fn service(rx: &Receiver<String>, home: &Path) -> Result<()> {
    println!("  常駐させると、この機械の起動後、いつも耳を澄ませます。");
    println!("  名前に反応したときの声は、7 日間（合計 1GB まで）手元に残ります。");
    if !yes(
        rx,
        "  常駐させますか？（あとからでも setup --redo service でできる）",
    )? {
        println!("  常駐させません。");
        return Ok(());
    }
    let dir = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME がない")?).join(".config"),
    }
    .join("systemd/user");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("umayado.service");
    let text = unit(&std::env::current_exe()?, home)?;
    if std::fs::read_to_string(&path).is_ok_and(|t| t != text) {
        set_aside(&path)?;
    }
    write_atomic(&path, &text)?;
    println!("  {} を書いた", path.display());
    if !(systemctl(&["daemon-reload"])
        && systemctl(&["enable", "umayado.service"])
        && systemctl(&["restart", "umayado.service"]))
    {
        bail!(
            "常駐を始められなかった。systemctl --user status umayado を見てください。手で動かすには: {}",
            hear_command(home)?
        );
    }
    // 起動直後にマイクを取れずに落ちることがあるので、少し待って確かめる。
    std::thread::sleep(Duration::from_secs(5));
    if systemctl(&["is-active", "--quiet", "umayado.service"]) {
        println!("  動いています。様子を見る: journalctl --user -u umayado -f");
    } else {
        println!(
            "  ⚠ 登録はしたが、動いていません。journalctl --user -u umayado -n 30 を見てください。"
        );
    }
    println!("  止める: systemctl --user disable --now umayado");
    let user = std::env::var("USER").unwrap_or_default();
    let linger = Command::new("loginctl")
        .args(["show-user", &user, "-p", "Linger", "--value"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes");
    if !linger {
        println!(
            "  今の設定では、ログインするまで動き始めません。ログインなしでも動かすには、次を一度だけ実行します。"
        );
        println!("    sudo loginctl enable-linger {user}");
    }
    Ok(())
}

/// `[section]` の中の `key = …` を書き換える。ほかの行（コメントや足したフック）は触らない。
fn set_key(text: &str, section: &str, key: &str, value: &str) -> Result<String> {
    let mut out = String::new();
    let (mut inside, mut done) = (false, false);
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            inside = l.split('#').next().unwrap_or("").trim() == format!("[{section}]");
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if inside && !done && l.split('=').next().is_some_and(|k| k.trim() == key) {
            out.push_str(&format!("{key} = {value}\n"));
            done = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !done {
        bail!("{CONFIG} の [{section}] に {key} の行がない");
    }
    toml::from_str::<Config>(&out).context("書き換えた設定が不正")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_matches_shipped_config() {
        let a: Config = toml::from_str(TEMPLATE).unwrap();
        let mut b: Config = toml::from_str(include_str!("../../../umayado.hear.toml")).unwrap();
        b.collect = a.collect.clone(); // 開発者用の録音の設定だけは別
        assert_eq!(a, b);
        assert!(a.hook.is_empty());
    }

    #[test]
    fn mic_choices_put_direct_mics_first() {
        let ids = [
            "alsa:null",
            "alsa:pipewire",
            "alsa:pulse",
            "alsa:default",
            "alsa:hw:CARD=2,DEV=0",
            "alsa:hw:CARD=UACDemoV10,DEV=0",
            "alsa:plughw:CARD=UACDemoV10,DEV=0",
        ];
        assert_eq!(mic_choices(&ids), [5, 1]);
        assert_eq!(mic_choices(&ids[2..4]), [0]);
        assert!(mic_choices(&["alsa:null", "alsa:default"]).is_empty());
    }

    #[test]
    fn set_key_keeps_the_rest() {
        let hook = "\n[[hook]]\nname = \"x\" # メモ\non = [\"wake\"]\nrun = [\"true\"]\n";
        let t = set_key(
            &format!("{TEMPLATE}{hook}"),
            "hear",
            "device",
            "\"alsa:hw:CARD=A,DEV=0\"",
        )
        .unwrap();
        let c: Config = toml::from_str(&t).unwrap();
        assert_eq!(c.hear.device, "alsa:hw:CARD=A,DEV=0");
        assert_eq!(c.hear.name, "default");
        assert_eq!(c.hook[0].name, "x");
        assert!(t.contains("# メモ"));
        assert!(set_key("[hear]\n", "hear", "device", "\"a\"").is_err());
    }

    #[test]
    fn counts_morae() {
        assert_eq!(morae("おーいみゅーず"), Some(6));
        assert_eq!(morae("ミューズ"), Some(3));
        assert_eq!(morae("キャット"), Some(3));
        assert_eq!(morae("名前"), None);
        assert_eq!(morae("Muse"), None);
        assert!(has_call("ねえMuse") && !has_call("Muse"));
    }

    #[test]
    fn unit_quotes_paths() {
        let u = unit(Path::new("/a b/umayado"), Path::new("/h/100%$x")).unwrap();
        assert!(u.contains(r#"ExecStart="/a b/umayado" --home "/h/100%%$$x" hear"#));
    }

    #[test]
    fn redo_resets_later_steps() {
        let mut s = State {
            device: Some("d".into()),
            phrase: Some("p".into()),
            enrolled: true,
            calibrated: true,
            tried: true,
            service: true,
        };
        s.reset_from(Step::Calibrate);
        assert!(s.enrolled && !s.calibrated && !s.tried && !s.service);
        s.reset_from(Step::Mic);
        assert!(s.device.is_none() && s.phrase.is_some() && !s.enrolled);
        s.reset_from(Step::Name);
        assert!(s.phrase.is_none());
    }
}
