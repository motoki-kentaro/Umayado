//! 設定ファイルの構造。しきい値などはコードに埋めずここに置く。
//! 読み込み（ファイル I/O と TOML の解析）は呼び出し側で行う。

use serde::{Deserialize, Serialize};

use crate::dictate::DictationConfig;
use crate::highpass::HighPassConfig;
use crate::mel::LogMelConfig;
use crate::utterance::UtteranceConfig;
use crate::wake::WakeConfig;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 特徴量の直前に掛けるハイパス。
    pub highpass: HighPassConfig,
    pub features: LogMelConfig,
    pub capture: CaptureConfig,
    pub collect: CollectConfig,
    pub wake: WakeConfig,
    pub watch: WatchConfig,
    pub utterance: UtteranceConfig,
    pub hear: HearConfig,
    /// 書き起こし（初めは無効）。
    pub dictation: DictationConfig,
    /// フック（`[[hook]]`）。
    pub hook: Vec<HookConfig>,
}

/// 見張りモード（listen）の設定。検出しても何も動かさず、時刻、スコア、前後の音声だけを保存する。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WatchConfig {
    /// 保存先。
    pub out_dir: String,
    /// 区間の前に付ける音 [秒]。
    pub pre_s: f32,
    /// 区間の後に付ける音 [秒]。
    pub post_s: f32,
    /// これより古い保存は消す [日]。
    pub keep_days: f32,
    /// 保存の合計がこれを超えたら古いものから消す [バイト]。
    pub max_bytes: u64,
    /// 状態を記録する間隔 [秒]。
    pub stats_interval_s: f32,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            out_dir: "data/watch".into(),
            pre_s: 2.0,
            post_s: 2.0,
            keep_days: 7.0,
            max_bytes: 1 << 30,
            stats_interval_s: 60.0,
        }
    }
}

/// フック 1 つの設定。できごとが起きたときに、プログラムを起動するか、HTTP で JSON を送る。
/// **書かなければ、何も起動せず、どこへも送らない。** 詳しくは docs/hooks.md。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HookConfig {
    /// フックの名前（重ならないように付ける）。
    pub name: String,
    /// どのできごとで動かすか。
    pub on: Vec<String>,
    /// started などの結果のできごとを、このフックの分だけに絞る。空なら全部。
    pub from: Vec<String>,
    /// 起動するプログラムと引数。シェルは通さない。JSON を標準入力に渡す。
    pub run: Vec<String>,
    /// JSON を POST する先（`http://…`）。run とどちらか一方だけ書く。
    pub post: String,
    pub enabled: bool,
    /// 打ち切るまでの長さ [秒]。
    pub timeout_s: f32,
    /// 1 時間に動かす回数の上限。0 なら上限なし。
    pub max_per_hour: u32,
    /// 続けて動かすときの最短の間隔 [秒]。
    pub min_interval_s: f32,
    /// 続きの声がこれより短ければ動かさない [秒]。
    pub min_speech_s: f32,
    /// 動いている間に来た分を、いくつまで待たせるか。溢れたら捨てる。
    pub queue: usize,
    /// 有効の印のファイル名（$XDG_RUNTIME_DIR の中）。書いたら、印がある間しか動かない。
    pub switch: String,
    /// 標準出力の JSON を、この名前のできごととして流す（run だけ）。
    pub emit: String,
    /// 動かしたあと、名前に反応しない時間 [秒]。音を鳴らすフック用。
    pub mute_s: f32,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            on: Vec::new(),
            from: Vec::new(),
            run: Vec::new(),
            post: String::new(),
            enabled: true,
            timeout_s: 10.0,
            max_per_hour: 0,
            min_interval_s: 0.0,
            min_speech_s: 0.0,
            queue: 4,
            switch: String::new(),
            emit: String::new(),
            mute_s: 0.0,
        }
    }
}

/// 名前と続きの一言を切り出す hear の設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HearConfig {
    /// マイクの名前か ID。hear で -d を省いたときに使う。
    pub device: String,
    /// 登録の名前。hear で --name を省いたときに使う。
    pub name: String,
    /// 保存先。
    pub out_dir: String,
    /// これより古い保存は消す [日]。
    pub keep_days: f32,
    /// 保存の合計がこれを超えたら古いものから消す [バイト]。
    pub max_bytes: u64,
    /// 一時停止の印のファイル名（$XDG_RUNTIME_DIR の中）。ある間は、マイクを離して何も聞かない。空なら使わない。
    pub pause_switch: String,
    /// 登録した声より、これ以上小さい音には反応しない [dB]。0 なら使わない。
    pub wake_below_enroll_db: f32,
    /// 今呼んだ声より、これ以上小さい音では、言い終わりを延ばさない [dB]。0 なら使わない。
    pub end_below_name_db: f32,
    /// 今呼んだ声より、これ以上小さい音だけでは、続きの声が始まったとみなさない [dB]。0 なら使わない。
    pub start_below_name_db: f32,
}

impl Default for HearConfig {
    fn default() -> Self {
        Self {
            device: String::new(),
            name: "default".into(),
            out_dir: "data/heard".into(),
            keep_days: 7.0,
            max_bytes: 1 << 30,
            pause_switch: "umayado-pause".into(),
            wake_below_enroll_db: 0.0,
            end_below_name_db: 0.0,
            start_below_name_db: 0.0,
        }
    }
}

/// 録音補助（collect）の設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CollectConfig {
    /// この日付（論理日付、YYYY-MM-DD）の録音は調整用。それ以外の日は最終評価用。
    pub tuning_dates: Vec<String>,
    /// 論理日付の区切り [時]。これより前の時刻は前日として扱う（夜の録音が日付をまたいでも同じ日にする）。
    pub day_starts_hour: u32,
    /// 前後に付ける余白 [秒]。
    pub pad_s: f32,
    /// 独り言の長さ [秒]。経過すると自動で止める。
    pub monologue_s: f32,
    /// デバイスの生サンプルのピークがこれ以上なら音割れ [dBFS]。
    pub clip_dbfs: f32,
    /// 最も大きい 250ms の RMS（ハイパス後）がこれ未満なら音量不足 [dBFS]。
    pub low_loud_dbfs: f32,
    /// 声（最も大きい 250ms）と背景（250ms ごとの RMS の 20 パーセンタイル）の差がこれ未満なら音量不足 [dB]。ハイパス後の音で測る。
    pub min_snr_db: f32,
}

impl Default for CollectConfig {
    fn default() -> Self {
        Self {
            tuning_dates: Vec::new(),
            day_starts_hour: 5,
            pad_s: 1.0,
            monologue_s: 180.0,
            clip_dbfs: -1.0,
            low_loud_dbfs: -55.0,
            min_snr_db: 10.0,
        }
    }
}

/// 取り込みの経路。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBackend {
    /// ALSA を直接使う。周期とバッファを別々に指定できる。
    Alsa,
    /// cpal を使う。ALSA ではバッファが周期の2倍に固定される。
    Cpal,
}

/// 取り込みの設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureConfig {
    /// 処理系に渡すサンプリングレート [Hz]。
    pub target_rate: u32,
    /// スレッド間 SPSC バッファの長さ [ms]（デバイスのレート・チャンネル数で換算する）。
    pub spsc_ms: u32,
    /// 取り込みの経路。
    pub backend: CaptureBackend,
    /// デバイスに要求する周期 [ms]。省略時はデバイス任せ（alsa では 20ms）。
    pub period_ms: Option<f32>,
    /// デバイスに要求するバッファ [ms]（alsa のみ有効）。省略時は周期の10倍。
    pub buffer_ms: Option<f32>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            target_rate: 16_000,
            spsc_ms: 2_000,
            backend: CaptureBackend::Alsa,
            period_ms: Some(20.0),
            buffer_ms: Some(200.0),
        }
    }
}
