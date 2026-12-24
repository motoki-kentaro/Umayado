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

use alsa::pcm::{Access, Format, HwParams, IO, PCM};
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
    let alsa_format = alsa_format(format.sample_format)?;
    let pcm = PCM::new(device, Direction::Capture, false)
        .with_context(|| format!("ALSA デバイス {device} を開けない"))?;
    let actual = {
        let hwp = HwParams::any(&pcm)?;
        hwp.set_access(Access::RWInterleaved)?;
        hwp.set_format(alsa_format)
            .context("サンプル形式を設定できない")?;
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
            let (p, n, c) = (&pcm, period * ch, &counters);
            match alsa_format {
                Format::S16LE | Format::S16BE => {
                    read_loop(p, p.io_i16(), n, ch, &stop_t, c, &mut producer, from_i16)
                }
                Format::S24LE | Format::S24BE => read_loop(
                    p,
                    p.io_i32_s24(),
                    n,
                    ch,
                    &stop_t,
                    c,
                    &mut producer,
                    from_i24,
                ),
                Format::S32LE | Format::S32BE => {
                    read_loop(p, p.io_i32(), n, ch, &stop_t, c, &mut producer, from_i32)
                }
                _ => read_loop(p, p.io_f32(), n, ch, &stop_t, c, &mut producer, |s| s),
            }
        })
        .context("取り込みスレッドを起動できない")?;

    Ok(AlsaCapture {
        stop,
        thread: Some(thread),
        actual,
    })
}

/// ALSA での呼び方。PipeWire などを通すマイクは F32 になる。
fn alsa_format(f: cpal::SampleFormat) -> Result<Format> {
    use cpal::SampleFormat as S;
    Ok(match f {
        S::I16 => Format::s16(),
        S::I24 => Format::s24(),
        S::I32 => Format::s32(),
        S::F32 => Format::float(),
        other => bail!(
            "ALSA 直接の取り込みは {other:?} に未対応（設定の [capture] に backend = \"cpal\" と書くと、別の経路を使う）"
        ),
    })
}

fn from_i16(s: i16) -> f32 {
    s as f32 / 32_768.0
}

/// 4 バイトのうち下位 24 ビットだけが有効。上の 1 バイトは決まっていないので、符号を付け直す。
fn from_i24(s: i32) -> f32 {
    ((s << 8) >> 8) as f32 / 8_388_608.0
}

fn from_i32(s: i32) -> f32 {
    s as f32 / 2_147_483_648.0
}

/// 音が 1 つも読めないまま、これだけ続けて失敗したら、マイクが外れたとみなす。
/// PipeWire が終わると、ENODEV ではなく xrun が休みなく返り続ける。
const MAX_FAILURES: u32 = 100;

/// 止めるまで読み続ける。`samples` は 1 回に読むサンプル数（全チャンネル合計）。
#[allow(clippy::too_many_arguments)]
fn read_loop<T: Copy + Default>(
    pcm: &PCM,
    io: alsa::Result<IO<'_, T>>,
    samples: usize,
    ch: usize,
    stop: &AtomicBool,
    counters: &CaptureCounters,
    producer: &mut Producer<f32>,
    to_f32: impl Fn(T) -> f32,
) {
    let Ok(io) = io else {
        counters.record_other(5);
        return;
    };
    // ループの前に確保する。
    let mut buf = vec![T::default(); samples];
    let mut tmp = [0.0f32; 512];
    let mut failures = 0;
    while !stop.load(Ordering::Relaxed) {
        match io.readi(&mut buf) {
            Ok(frames) => {
                failures = 0;
                let data = &buf[..frames * ch];
                counters.record_callback(data.len());
                for chunk in data.chunks(tmp.len()) {
                    for (o, &s) in tmp.iter_mut().zip(chunk) {
                        *o = to_f32(s);
                    }
                    producer.push(&tmp[..chunk.len()]);
                }
                continue;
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
        failures += 1;
        if failures > MAX_FAILURES {
            counters.record_device_lost();
            return;
        }
    }
    let _ = pcm.drop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_scale_is_one() {
        assert_eq!(from_i16(i16::MIN), -1.0);
        assert_eq!(from_i16(16_384), 0.5);
        assert_eq!(from_i32(i32::MIN), -1.0);
        assert_eq!(from_i32(1 << 30), 0.5);
        assert_eq!(from_i24(1 << 22), 0.5);
        // 上の 1 バイトが 0 でも、符号で埋まっていても同じ値になる。
        assert_eq!(from_i24(0x0080_0000), -1.0);
        assert_eq!(from_i24(-0x0080_0000), -1.0);
    }

    #[test]
    fn formats() {
        use cpal::SampleFormat as S;
        assert_eq!(alsa_format(S::F32).unwrap(), Format::float());
        assert_eq!(alsa_format(S::I16).unwrap(), Format::s16());
        assert!(alsa_format(S::U8).is_err());
    }
}
