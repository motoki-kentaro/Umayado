//! 名前検出の入出力: モデルの読み込み、登録の保存と読み込み、検出器の組み立て。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use umayado_audio::Conditioner;
use umayado_audio::wav::read_wav;
use umayado_core::wake::{MatchMode, REF_TAIL_S};
use umayado_core::{Config, HighPass, NameDetector};

/// 登録の内容（enroll.json）。テイクは生の 16kHz モノラル。区間はハイパス後の音で選んだもの。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Enrollment {
    pub name: String,
    /// 登録した言葉（events.jsonl の text に使う）。
    #[serde(default = "default_phrase")]
    pub phrase: String,
    pub created: String,
    pub sample_rate: u32,
    pub highpass_hz: f32,
    pub model_sha256: String,
    pub takes: Vec<Take>,
    /// calibrate で決めたしきい値。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated: Option<Calibrated>,
}

/// ふだんの音から決めたしきい値。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Calibrated {
    pub threshold: f64,
    /// ふだんの音の中で、登録音にいちばん近かった距離。しきい値はこれの `factor` 倍。
    pub min_distance: f64,
    pub factor: f64,
    pub match_mode: MatchMode,
    /// 調べた長さ [分]（除いた所を引いた後）。
    pub minutes: f64,
    pub created: String,
    /// 除いた所（本物の呼びかけなど。「ファイル:開始-終了」）。
    pub excluded: Vec<String>,
    /// 慣らし（aging.rs）で決める。部屋の音を先に聞いて決めたなら false。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub aging: bool,
}

fn default_phrase() -> String {
    "おーいMuse".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Take {
    pub file: String,
    pub style: String,
    /// 参照に使う区間 [サンプル]。
    pub crop: [usize; 2],
    /// どこから取ったか（マイク名か元の WAV）。
    pub source: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// 公式の ONNX Runtime 1.28.3（libonnxruntime.so）の SHA-256。aarch64、x86_64 の順。
/// 1.29 以降の公式の Linux 版は、使用状況を Microsoft へ送る機能が初めから有効なので、受け付けない。
const RUNTIME_SHA256: [&str; 2] = [
    "c17d9c3b522c69594ef2b077d7f27a92ff0635d9df0c68c8997b7cad7bf71c61",
    "5a1ce74e56e8c4b278d5a9e9d12b7192d9f70811084dde9616da4fa1710efc5a",
];

/// ONNX Runtime の中身を確かめて、読み込む。
pub fn load_runtime(cfg: &Config) -> Result<()> {
    static DONE: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if *done {
        return Ok(());
    }
    let p = std::path::absolute(&cfg.wake.runtime_path)?;
    let bytes = std::fs::read(&p).with_context(|| {
        format!(
            "ONNX Runtime が読めない: {}（install.sh で入る。公式の 1.28.3 の libonnxruntime.so を置く）",
            p.display()
        )
    })?;
    let sha = sha256_hex(&bytes);
    let want = &cfg.wake.runtime_sha256;
    let ok = if want.is_empty() {
        RUNTIME_SHA256.contains(&sha.as_str())
    } else {
        want.eq_ignore_ascii_case(&sha)
    };
    if !ok {
        bail!(
            "ONNX Runtime が、確かめてあるもの（公式 1.28.3）と違う: {}（SHA-256 {sha}）",
            p.display()
        );
    }
    umayado_core::embed::load_runtime(&p)?;
    *done = true;
    Ok(())
}

/// モデルを読み、設定の SHA-256 と照らす。推論に使う ONNX Runtime も、ここで読み込む。
pub fn load_model(cfg: &Config) -> Result<(Vec<u8>, String)> {
    load_runtime(cfg)?;
    let p = Path::new(&cfg.wake.model_path);
    let bytes = std::fs::read(p).with_context(|| {
        format!(
            "埋め込みモデルが読めない: {}（Umayado には同梱していない。local-wake の lwake/models/speech-embedding.onnx を置く）",
            p.display()
        )
    })?;
    let sha = sha256_hex(&bytes);
    if !cfg.wake.model_sha256.is_empty() && !cfg.wake.model_sha256.eq_ignore_ascii_case(&sha) {
        bail!(
            "モデルの SHA-256 が設定と違う: {sha}（設定 {}）",
            cfg.wake.model_sha256
        );
    }
    Ok((bytes, sha))
}

/// WAV を読み、16kHz モノラルにする。
pub fn read_mono(path: &Path, rate: u32) -> Result<Vec<f32>> {
    let wav = read_wav(path)?;
    let mut cond = Conditioner::new(wav.sample_rate, wav.channels, rate)?;
    let mut out = Vec::new();
    cond.push(&wav.samples, &mut out)?;
    cond.finish(&mut out)?;
    Ok(out)
}

/// テイク全体に（連続した音として）ハイパスを掛ける。
pub fn highpassed(cfg: &Config, x: &[f32]) -> Result<Vec<f32>> {
    let mut y = x.to_vec();
    HighPass::new(&cfg.highpass, cfg.features.sample_rate)?.process(&mut y);
    Ok(y)
}

pub fn enroll_dir(data_dir: &Path, name: &str) -> PathBuf {
    data_dir.join("enroll").join(name)
}

pub fn load_enrollment(dir: &Path) -> Result<Enrollment> {
    let p = dir.join("enroll.json");
    let text = std::fs::read_to_string(&p)
        .with_context(|| format!("登録がない: {}（先に enroll する）", p.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} の形式が不正", p.display()))
}

/// 書きかけを残さないよう、別名で書いてから置き換える。
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).with_context(|| format!("{} を書けない", tmp.display()))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn save_enrollment(dir: &Path, en: &Enrollment) -> Result<()> {
    write_atomic(&dir.join("enroll.json"), &serde_json::to_string_pretty(en)?)
}

/// 登録した参照（ハイパス後に切り出した音）。
pub fn reference_segments(cfg: &Config, dir: &Path, en: &Enrollment) -> Result<Vec<Vec<f32>>> {
    let rate = cfg.features.sample_rate;
    if en.sample_rate != rate {
        bail!(
            "登録のサンプリングレート {} が設定 {} と違う",
            en.sample_rate,
            rate
        );
    }
    if (en.highpass_hz - cfg.highpass.cutoff_hz).abs() > 1e-3 {
        bail!(
            "登録時のハイパス {} Hz が設定 {} Hz と違う（登録し直す）",
            en.highpass_hz,
            cfg.highpass.cutoff_hz
        );
    }
    let mut segs = Vec::new();
    for t in &en.takes {
        let x = highpassed(cfg, &read_mono(&dir.join(&t.file), rate)?)?;
        let [a, b] = t.crop;
        if a >= b || b > x.len() {
            bail!("{} の区間 {a}..{b} が不正", t.file);
        }
        // 登録音と同じ長さだけを比べるときは、末尾の余白を除く。
        let tail = match cfg.wake.match_mode {
            MatchMode::Full => 0,
            MatchMode::RefLen => (REF_TAIL_S * rate as f64) as usize,
        };
        let b = if b > a + tail { b - tail } else { b };
        segs.push(x[a..b].to_vec());
    }
    Ok(segs)
}

/// 設定と登録から検出器を作る。
pub fn build_detector(cfg: &Config, enroll: &Path) -> Result<(NameDetector, Enrollment, String)> {
    let (model, sha) = load_model(cfg)?;
    let en = load_enrollment(enroll)?;
    if !en.model_sha256.is_empty() && en.model_sha256 != sha {
        bail!("登録時と違うモデル（登録 {}、今 {sha}）", en.model_sha256);
    }
    let segs = reference_segments(cfg, enroll, &en)?;
    let mut wake = cfg.wake.clone();
    if wake.use_calibrated {
        let c = en.calibrated.as_ref().with_context(|| {
            format!(
                "登録 {} のしきい値がまだ決まっていない（先に calibrate する）",
                en.name
            )
        })?;
        if c.match_mode != wake.match_mode {
            bail!("しきい値を決めたときと比べ方が違う（calibrate し直す）");
        }
        wake.threshold = c.threshold;
        wake.candidate_threshold = wake.candidate_threshold.max(c.threshold);
    }
    let mut det = NameDetector::new(wake, &model, cfg.features.sample_rate)?;
    det.set_references(&segs)?;
    Ok((det, en, sha))
}

/// UUID v4（/dev/urandom から）。
pub fn uuid_v4() -> Result<String> {
    Ok(uuid(random16()?, 4))
}

/// UUID v7（先頭 48 ビットが UNIX 時刻のミリ秒）。
pub fn uuid_v7(t: std::time::SystemTime) -> Result<String> {
    let ms = t.duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
    let mut b = random16()?;
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    Ok(uuid(b, 7))
}

fn random16() -> Result<[u8; 16]> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

fn uuid(mut b: [u8; 16], version: u8) -> String {
    b[6] = (b[6] & 0x0f) | version << 4;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        h[0..4].concat(),
        h[4..6].concat(),
        h[6..8].concat(),
        h[8..10].concat(),
        h[10..16].concat()
    )
}
