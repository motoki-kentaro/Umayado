//! マイク取り込み（cpal）。
//!
//! コールバック内ではメモリ確保・ロック・ログ出力・ファイル I/O をしない。
//! サンプルを f32 に変換して SPSC バッファに入れ、カウンタを原子的に増やすだけ。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, SupportedBufferSize};
use umayado_core::spsc::Producer;

/// 入力デバイスが対応する形式の1つ。
#[derive(Debug, Clone)]
pub struct FormatRange {
    pub channels: u16,
    pub min_rate: u32,
    pub max_rate: u32,
    pub sample_format: SampleFormat,
    pub buffer_frames: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub id: String,
    pub is_default: bool,
    pub formats: Result<Vec<FormatRange>, String>,
}

fn format_ranges(device: &cpal::Device) -> Result<Vec<FormatRange>> {
    Ok(device
        .supported_input_configs()?
        .map(|r| FormatRange {
            channels: r.channels(),
            min_rate: r.min_sample_rate(),
            max_rate: r.max_sample_rate(),
            sample_format: r.sample_format(),
            buffer_frames: match *r.buffer_size() {
                SupportedBufferSize::Range { min, max } => Some((min, max)),
                SupportedBufferSize::Unknown => None,
            },
        })
        .collect())
}

fn device_id(d: &cpal::Device) -> String {
    d.id().map(|id| id.to_string()).unwrap_or_default()
}

pub fn list_input_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default = host.default_input_device();
    let mut out = Vec::new();
    for d in host.input_devices().context("入力デバイスを列挙できない")? {
        out.push(DeviceInfo {
            name: d.to_string(),
            id: device_id(&d),
            is_default: default.as_ref() == Some(&d),
            formats: format_ranges(&d).map_err(|e| e.to_string()),
        });
    }
    Ok(out)
}

/// 名前か ID の一部（大文字小文字を区別しない）でデバイスを選ぶ。
/// 省略時は既定の入力デバイス。完全一致があればそれを優先し、候補が複数あればエラーにする。
pub fn find_input_device(query: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    let Some(q) = query else {
        return host
            .default_input_device()
            .ok_or_else(|| anyhow!("既定の入力デバイスがない"));
    };
    let ql = q.to_lowercase();
    let devices: Vec<_> = host.input_devices()?.collect();
    if let Some(d) = devices
        .iter()
        .find(|d| d.to_string() == q || device_id(d) == q)
    {
        return Ok(d.clone());
    }
    let matches: Vec<_> = devices
        .into_iter()
        .filter(|d| {
            d.to_string().to_lowercase().contains(&ql) || device_id(d).to_lowercase().contains(&ql)
        })
        .collect();
    match matches.len() {
        0 => bail!("「{q}」に一致する入力デバイスがない（`devices` で確認）"),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => {
            let names: Vec<_> = matches
                .iter()
                .map(|d| format!("  {}", device_id(d)))
                .collect();
            bail!(
                "「{q}」に一致するデバイスが複数ある。ID で指定する:\n{}",
                names.join("\n")
            )
        }
    }
}

/// 実際に取り込む形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: SampleFormat,
}

fn format_rank(f: SampleFormat) -> Option<u8> {
    match f {
        SampleFormat::F32 => Some(0),
        SampleFormat::I16 => Some(1),
        SampleFormat::I32 => Some(2),
        SampleFormat::I24 => Some(3),
        SampleFormat::U16 => Some(4),
        SampleFormat::U8 => Some(5),
        SampleFormat::I8 => Some(6),
        _ => None,
    }
}

/// 取り込み形式を選ぶ。`target_rate` に対応していればそのまま、
/// なければ 48kHz → 44.1kHz → 対応範囲の最大値の順に選び、後でリサンプルする。
/// チャンネル数は少ないほど、サンプル形式は f32 > i16 > i32 … の順に優先する。
pub fn choose_format(device: &cpal::Device, target_rate: u32) -> Result<CaptureFormat> {
    let ranges = format_ranges(device).context("対応形式を取得できない")?;
    let pick_rate = |r: &FormatRange| -> u32 {
        for want in [target_rate, 48_000, 44_100] {
            if (r.min_rate..=r.max_rate).contains(&want) {
                return want;
            }
        }
        r.max_rate
    };
    ranges
        .iter()
        .filter_map(|r| {
            let rank = format_rank(r.sample_format)?;
            let rate = pick_rate(r);
            let exact = rate == target_rate;
            Some((
                (!exact, r.channels, rank),
                CaptureFormat {
                    sample_rate: rate,
                    channels: r.channels,
                    sample_format: r.sample_format,
                },
            ))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, f)| f)
        .ok_or_else(|| anyhow!("対応できるサンプル形式がない"))
}

/// 記録しておく xrun 時刻の最大数（それより後は回数だけ数える）。
pub const XRUN_LOG_LEN: usize = 32;

/// 取り込みスレッドが更新するカウンタ。どのスレッドからでも読める。
#[derive(Debug)]
pub struct CaptureCounters {
    /// 時刻の基準（取り込み開始直前）。
    pub epoch: Instant,
    pub callbacks: AtomicU64,
    /// コールバックで受け取ったサンプル数（全チャンネル合計）。
    pub samples: AtomicU64,
    /// 1回のコールバックで受け取った最大サンプル数。
    pub max_callback_samples: AtomicUsize,
    /// デバイス側のオーバーラン（ALSA の xrun）。
    pub xruns: AtomicU64,
    /// xrun が起きた時刻（epoch からのミリ秒）。先頭 `XRUN_LOG_LEN` 回分。
    pub xrun_ms: [AtomicU64; XRUN_LOG_LEN],
    /// その他のストリームエラー。
    pub other_errors: AtomicU64,
    /// 最後のエラーの種類（`ERROR_KIND_NAMES` の添字 + 1。0 はなし）。
    pub last_error: AtomicUsize,
    /// デバイスが外れた。
    pub device_lost: AtomicBool,
}

const ERROR_KIND_NAMES: [&str; 6] = [
    "DeviceNotAvailable",
    "DeviceChanged",
    "StreamInvalidated",
    "BackendError",
    "ResourceExhausted",
    "Other",
];

impl CaptureCounters {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            callbacks: AtomicU64::new(0),
            samples: AtomicU64::new(0),
            max_callback_samples: AtomicUsize::new(0),
            xruns: AtomicU64::new(0),
            xrun_ms: std::array::from_fn(|_| AtomicU64::new(0)),
            other_errors: AtomicU64::new(0),
            last_error: AtomicUsize::new(0),
            device_lost: AtomicBool::new(false),
        }
    }

    pub fn last_error_name(&self) -> Option<&'static str> {
        match self.last_error.load(Ordering::Relaxed) {
            0 => None,
            i => ERROR_KIND_NAMES.get(i - 1).copied(),
        }
    }

    /// 記録済みの xrun 時刻（epoch からのミリ秒）。
    pub fn xrun_times_ms(&self) -> Vec<u64> {
        let n = (self.xruns.load(Ordering::Relaxed) as usize).min(XRUN_LOG_LEN);
        self.xrun_ms[..n]
            .iter()
            .map(|a| a.load(Ordering::Relaxed))
            .collect()
    }

    /// 取り込み側から呼ぶ。確保・ロックなし。
    pub fn record_callback(&self, samples: usize) {
        self.callbacks.fetch_add(1, Ordering::Relaxed);
        self.samples.fetch_add(samples as u64, Ordering::Relaxed);
        self.max_callback_samples
            .fetch_max(samples, Ordering::Relaxed);
    }

    /// 取り込み側から呼ぶ。確保・ロックなし。
    pub fn record_xrun(&self) {
        let ms = self.epoch.elapsed().as_millis() as u64;
        let i = self.xruns.fetch_add(1, Ordering::Relaxed) as usize;
        if i < XRUN_LOG_LEN {
            self.xrun_ms[i].store(ms, Ordering::Relaxed);
        }
    }

    pub fn record_device_lost(&self) {
        self.device_lost.store(true, Ordering::Relaxed);
        self.record_other(0);
    }

    /// `idx` は `ERROR_KIND_NAMES` の添字。
    pub fn record_other(&self, idx: usize) {
        self.other_errors.fetch_add(1, Ordering::Relaxed);
        self.last_error.store(idx + 1, Ordering::Relaxed);
    }
}

impl Default for CaptureCounters {
    fn default() -> Self {
        Self::new()
    }
}

fn record_error(c: &CaptureCounters, err: &cpal::Error) {
    use cpal::ErrorKind as K;
    match err.kind() {
        K::Xrun => c.record_xrun(),
        K::DeviceNotAvailable => c.record_device_lost(),
        K::DeviceChanged => c.record_other(1),
        K::StreamInvalidated => c.record_other(2),
        K::BackendError => c.record_other(3),
        K::ResourceExhausted => c.record_other(4),
        _ => c.record_other(5),
    }
}

/// 取り込みの経路。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Cpal,
    Alsa,
}

/// デバイスに要求する周期とバッファ（フレーム数）。
#[derive(Debug, Clone, Copy)]
pub struct BufferRequest {
    pub period_frames: Option<u32>,
    pub buffer_frames: Option<u32>,
}

/// 実際に採用された周期とバッファ。分からないものは None。
#[derive(Debug, Clone, Copy, Default)]
pub struct BufferActual {
    pub period_frames: Option<u64>,
    pub buffer_frames: Option<u64>,
}

/// 中身は読まない。持っておき、drop されたときに取り込みを止めるためだけにある。
#[allow(dead_code)]
enum Inner {
    Cpal(cpal::Stream),
    Alsa(crate::alsa_capture::AlsaCapture),
}

/// 動作中の取り込み。drop すると止まる。
pub struct Capture {
    _inner: Inner,
    pub backend: Backend,
    pub format: CaptureFormat,
    pub actual: BufferActual,
    pub counters: Arc<CaptureCounters>,
}

/// 取り込みを始める。サンプルは f32 のインターリーブで `producer` に入る。
pub fn start_capture(
    device: &cpal::Device,
    format: CaptureFormat,
    backend: Backend,
    req: BufferRequest,
    producer: Producer<f32>,
) -> Result<Capture> {
    let counters = Arc::new(CaptureCounters::new());
    match backend {
        Backend::Alsa => {
            let id = device
                .id()
                .context("デバイス ID を取得できない")?
                .to_string();
            let Some(name) = id.strip_prefix("alsa:") else {
                bail!("ALSA のデバイスではない: {id}");
            };
            let period = req.period_frames.unwrap_or(format.sample_rate / 50);
            let buffer = req.buffer_frames.unwrap_or(period * 10);
            let a = crate::alsa_capture::start(
                name,
                format,
                period,
                buffer,
                counters.clone(),
                producer,
            )?;
            let actual = BufferActual {
                period_frames: Some(a.actual.period_frames),
                buffer_frames: Some(a.actual.buffer_frames),
            };
            Ok(Capture {
                _inner: Inner::Alsa(a),
                backend,
                format,
                actual,
                counters,
            })
        }
        Backend::Cpal => {
            let config = cpal::StreamConfig {
                channels: format.channels,
                sample_rate: format.sample_rate,
                buffer_size: match req.period_frames {
                    Some(n) => cpal::BufferSize::Fixed(n),
                    None => cpal::BufferSize::Default,
                },
            };
            let c = counters.clone();
            let stream = match format.sample_format {
                SampleFormat::F32 => build::<f32>(device, &config, producer, c),
                SampleFormat::I16 => build::<i16>(device, &config, producer, c),
                SampleFormat::I32 => build::<i32>(device, &config, producer, c),
                SampleFormat::I24 => build::<cpal::I24>(device, &config, producer, c),
                SampleFormat::U16 => build::<u16>(device, &config, producer, c),
                SampleFormat::U8 => build::<u8>(device, &config, producer, c),
                SampleFormat::I8 => build::<i8>(device, &config, producer, c),
                other => bail!("サンプル形式 {other:?} には未対応"),
            }?;
            stream.play().context("取り込みを開始できない")?;
            // cpal の ALSA 実装はバッファ = 周期 × 2。周期は取得できる。
            let period = stream.buffer_size().ok().map(|p| p as u64);
            Ok(Capture {
                _inner: Inner::Cpal(stream),
                backend,
                format,
                actual: BufferActual {
                    period_frames: period,
                    buffer_frames: period.map(|p| p * 2),
                },
                counters,
            })
        }
    }
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: Producer<f32>,
    counters: Arc<CaptureCounters>,
) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let err_counters = counters.clone();
    let stream = device
        .build_input_stream::<T, _, _>(
            *config,
            move |data: &[T], _info| {
                counters.record_callback(data.len());
                // スタック上の一時領域で変換してから渡す（ヒープを使わない）。
                let mut tmp = [0.0f32; 512];
                for chunk in data.chunks(tmp.len()) {
                    for (o, s) in tmp.iter_mut().zip(chunk) {
                        *o = s.to_sample::<f32>();
                    }
                    // 入りきらない分は SPSC 側で数えられる。
                    producer.push(&tmp[..chunk.len()]);
                }
            },
            move |err| record_error(&err_counters, &err),
            None,
        )
        .context("入力ストリームを作れない")?;
    Ok(stream)
}
