//! ALSA を直接使う取り込み。
//!
//! cpal の ALSA 実装は「バッファ = 周期 × 2」に固定されていて、周期 20ms でバッファ 200ms 以上、
//! という設定ができない。そこで、周期とバッファを別々に指定できるこの経路を用意した。
//!
//! 取り込みスレッドのループ内では、メモリ確保・ロック・ログ出力・ファイル I/O をしない
//! （バッファはループに入る前に確保する）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{Context, Result, bail};
use umayado_core::spsc::Producer;

use crate::capture::{CaptureCounters, CaptureFormat};

/// デバイスが実際に採用した値。
#[derive(Debug, Clone, Copy)]
pub struct AlsaActual {
    pub rate: u32,
    pub channels: u32,
    pub period_frames: u64,
    pub buffer_frames: u64,
}

pub struct AlsaCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    pub actual: AlsaActual,
}

impl Drop for AlsaCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `device` は ALSA のデバイス名（例 `hw:CARD=UACDemoV10,DEV=0`）。
/// 周期とバッファはフレーム数で要求し、実際の値は `AlsaActual` で返す。
pub fn start(
    device: &str,
    format: CaptureFormat,
    period_frames: u32,
    buffer_frames: u32,
    counters: Arc<CaptureCounters>,
    mut producer: Producer<f32>,
) -> Result<AlsaCapture> {
    if format.sample_format != cpal::SampleFormat::I16 {
        bail!(
            "ALSA 直接の取り込みは S16 のみ対応（デバイスは {:?}）",
            format.sample_format
        );
    }
    let pcm = PCM::new(device, Direction::Capture, false)
        .with_context(|| format!("ALSA デバイス {device} を開けない"))?;
    let actual = {
        let hwp = HwParams::any(&pcm)?;
        hwp.set_access(Access::RWInterleaved)?;
        hwp.set_format(Format::s16())?;
        hwp.set_channels(format.channels as u32)
            .context("チャンネル数を設定できない")?;
        hwp.set_rate(format.sample_rate, ValueOr::Nearest)
            .context("サンプリングレートを設定できない")?;
        hwp.set_period_size_near(period_frames as alsa::pcm::Frames, ValueOr::Nearest)
            .context("周期を設定できない")?;
        hwp.set_buffer_size_near(buffer_frames as alsa::pcm::Frames)
            .context("バッファを設定できない")?;
        pcm.hw_params(&hwp).context("hw_params を適用できない")?;
        let cur = pcm.hw_params_current()?;
        AlsaActual {
            rate: cur.get_rate()?,
            channels: cur.get_channels()?,
            period_frames: cur.get_period_size()? as u64,
            buffer_frames: cur.get_buffer_size()? as u64,
        }
    };
    if actual.rate != format.sample_rate || actual.channels != format.channels as u32 {
        bail!(
            "要求と違う形式になった: {} Hz / {} ch（要求 {} Hz / {} ch）",
            actual.rate,
            actual.channels,
            format.sample_rate,
            format.channels
        );
    }
    pcm.prepare()?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    let ch = actual.channels as usize;
    let period = actual.period_frames as usize;
    let thread = std::thread::Builder::new()
        .name("alsa-capture".into())
        .spawn(move || {
            // ループの前に確保する。
            let mut buf = vec![0i16; period * ch];
            let mut tmp = [0.0f32; 512];
            let io = match pcm.io_i16() {
                Ok(io) => io,
                Err(_) => {
                    counters.record_other(5);
                    return;
                }
            };
            while !stop_t.load(Ordering::Relaxed) {
                match io.readi(&mut buf) {
                    Ok(frames) => {
                        let data = &buf[..frames * ch];
                        counters.record_callback(data.len());
                        for chunk in data.chunks(tmp.len()) {
                            for (o, &s) in tmp.iter_mut().zip(chunk) {
                                *o = s as f32 / 32768.0;
                            }
                            producer.push(&tmp[..chunk.len()]);
                        }
                    }
                    Err(e) if e.errno() == libc::EPIPE => {
                        // オーバーラン。時刻を記録して立て直す。
                        counters.record_xrun();
                        if pcm.prepare().is_err() {
                            counters.record_other(3);
                        }
                    }
                    Err(e) if e.errno() == libc::ESTRPIPE => {
                        if pcm.recover(e.errno(), true).is_err() {
                            counters.record_other(3);
                        }
                    }
                    Err(e) if e.errno() == libc::ENODEV => {
                        counters.record_device_lost();
                        return;
                    }
                    Err(_) => counters.record_other(3),
                }
            }
            let _ = pcm.drop();
        })
        .context("取り込みスレッドを起動できない")?;

    Ok(AlsaCapture {
        stop,
        thread: Some(thread),
        actual,
    })
}
