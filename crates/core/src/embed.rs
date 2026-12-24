//! 音声の埋め込み（speech_embedding の ONNX モデル）。
//!
//! 入力は 16kHz モノラルの f32（"samples:0"、形は [1, n]）、出力は [1, T, 1, 96]。
//! 12400 サンプルで 1 フレーム、以降 1280 サンプル（80ms）ごとに 1 フレーム増える。
//! モデルはバイト列で受け取る（ファイルの読み込みは呼び出し側。コアはファイル I/O をしない）。

use std::path::Path;
use std::sync::Mutex;

use ort::session::Session;
use ort::value::Tensor;

use crate::dtw::Features;

/// 1 フレームを出すのに必要な最小のサンプル数。
pub const MIN_SAMPLES: usize = 12_400;
/// 埋め込みの次元。
pub const DIM: usize = 96;

#[derive(Debug)]
pub struct EmbedError(pub String);

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "推論: {}", self.0)
    }
}

impl std::error::Error for EmbedError {}

fn err(e: impl std::fmt::Display) -> EmbedError {
    EmbedError(e.to_string())
}

pub struct Embedder {
    session: Session,
}

/// ONNX Runtime を読み込む。推論を使う前に 1 回だけ呼ぶ（2 回目からは何もしない）。
/// 中身を確かめるのは呼び出し側。
pub fn load_runtime(path: &Path) -> Result<(), EmbedError> {
    static LOADED: Mutex<bool> = Mutex::new(false);
    let mut done = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if !*done {
        // 返ってくる組み立て役は使わない（環境は Embedder が作る）。
        let _ = ort::init_from(path).map_err(err)?;
        *done = true;
    }
    Ok(())
}

/// 推論の環境は 1 プロセスに 1 つしか作れず、手放すと作り直せないので、最後まで持っておく。
static ENV: Mutex<Option<ort::environment::Environment>> = Mutex::new(None);

/// 推論の準備をする。
pub(crate) fn session(model: &[u8], intra_threads: usize) -> Result<Session, EmbedError> {
    let mut env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    if env.is_none() {
        *env = Some(ort::init().build().map_err(err)?);
    }
    Session::builder(env.as_ref().expect("直前に作った"))
        .map_err(err)?
        .with_intra_threads(intra_threads)
        .map_err(err)?
        .with_inter_threads(1)
        .map_err(err)?
        .commit_from_memory(model)
        .map_err(err)
}

impl Embedder {
    /// 先に `load_runtime` を呼んでおく。
    /// `intra_threads`: 推論に使うスレッド数（local-wake と同じ 1 を既定にする）。
    pub fn new(model: &[u8], intra_threads: usize) -> Result<Self, EmbedError> {
        let session = session(model, intra_threads)?;
        if session.inputs().len() != 1 || session.outputs().is_empty() {
            return Err(EmbedError("入出力の数が想定と違う".into()));
        }
        Ok(Self { session })
    }

    /// `samples` の埋め込み列（フレーム × 96）。短すぎて 1 フレームも出ないときは空。
    pub fn embed(&mut self, samples: &[f32]) -> Result<Features, EmbedError> {
        if samples.len() < MIN_SAMPLES {
            return Ok(Features::new(DIM, Vec::new()));
        }
        let input = Tensor::from_array(([1usize, samples.len()], samples.to_vec())).map_err(err)?;
        let out = self.session.run(ort::inputs![input]).map_err(err)?;
        let (shape, data) = out[0].try_extract_tensor::<f32>().map_err(err)?;
        let dims: Vec<i64> = shape.iter().copied().collect();
        if dims.len() != 4 || dims[0] != 1 || dims[2] != 1 || dims[3] != DIM as i64 {
            return Err(EmbedError(format!("出力の形が想定と違う: {dims:?}")));
        }
        Ok(Features::new(DIM, data.to_vec()))
    }
}
