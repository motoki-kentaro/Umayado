//! 書き起こしのモデルを読み、中身を確かめて、フックの仕事にする。

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use umayado_core::dictate::{Model, Transcript};
use umayado_core::{Config, Dictator};

use crate::hooks::Worker;
use crate::wakeio;

/// Kanaria v1.0（Parakeet Inc.、Apache License 2.0）のファイルと SHA-256。
const FILES: [(&str, &str); 4] = [
    (
        "encoder.q8.onnx",
        "462b7554baad4a64ec9272cfe5126904c296c5be7e6ca6ada9aa4709d33af115",
    ),
    (
        "decoder.onnx",
        "c707b1ec5a984187731492ffe7fdcf71d07c3100d00994df95407dd0814b456b",
    ),
    (
        "joiner.onnx",
        "d5adbd7cc44de800307c89b55dfc3f6aa7888b071c553e367618c563d5f9071e",
    ),
    (
        "tokens.txt",
        "591d1ef10411dda0bda1d01c3d7f17d3e6b9bdf4127b617186fae724fd1ba254",
    ),
];

/// モデルを読む。数秒かかり、約 800MB のメモリを使う。
pub fn load(cfg: &Config) -> Result<Dictator> {
    wakeio::load_runtime(cfg)?;
    let dir = Path::new(&cfg.dictation.model_dir);
    let mut data = Vec::new();
    for (name, sha) in FILES {
        let p = dir.join(name);
        let b = std::fs::read(&p).with_context(|| {
            format!(
                "書き起こしのモデルが読めない: {}（tools/dictation/setup.sh で入る）",
                p.display()
            )
        })?;
        let got = wakeio::sha256_hex(&b);
        if got != sha {
            bail!(
                "書き起こしのモデルが、確かめてあるものと違う: {}（SHA-256 {got}）",
                p.display()
            );
        }
        data.push(b);
    }
    let model = Model {
        encoder: &data[0],
        decoder: &data[1],
        joiner: &data[2],
        tokens: std::str::from_utf8(&data[3])?,
    };
    Ok(Dictator::new(&model, &cfg.dictation)?)
}

/// 自信がないときは空にする。空なら、できごとは流れない。
pub fn accept(cfg: &Config, t: &Transcript) -> bool {
    !t.text.is_empty() && t.confidence >= cfg.dictation.min_confidence
}

/// utterance を受け取って書き起こす仕事。
pub fn worker(cfg: &Config) -> Result<Worker> {
    let d = Mutex::new(load(cfg)?);
    let cfg = cfg.clone();
    Ok(Arc::new(move |e: &Value| {
        let path = e["path"].as_str().context("録音の場所がない")?;
        let x = wakeio::read_mono(Path::new(path), cfg.features.sample_rate)?;
        let t = d.lock().unwrap_or_else(|e| e.into_inner()).transcribe(&x)?;
        let text = if accept(&cfg, &t) {
            t.text.as_str()
        } else {
            ""
        };
        Ok(json!({
            "text": text,
            "confidence": (t.confidence * 1000.0).round() / 1000.0,
        })
        .to_string())
    }))
}

/// WAV を書き起こして表示する（試すとき用）。どこへも送らない。
pub fn run(cfg: &Config, files: &[std::path::PathBuf]) -> Result<()> {
    let mut d = load(cfg)?;
    for f in files {
        let x = wakeio::read_mono(f, cfg.features.sample_rate)?;
        let t0 = std::time::Instant::now();
        let t = d.transcribe(&x)?;
        println!(
            "{}\t{}\t確信度 {:.2}{}\t{:.2}秒",
            f.display(),
            t.text,
            t.confidence,
            if accept(cfg, &t) {
                ""
            } else {
                "（捨てる）"
            },
            t0.elapsed().as_secs_f32()
        );
    }
    Ok(())
}
