//! 録音中の Pi の負荷を1秒ごとに記録する（取り込みとは別スレッド）。
//! xrun が増えたら、その時点の上位プロセスも控える。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use umayado_audio::capture::CaptureCounters;

#[derive(Debug, Clone)]
pub struct LoadSample {
    /// 取り込み開始からの経過 [ms]。
    pub t_ms: u64,
    /// 全コア平均の CPU 使用率 [%]（iowait を除く）。
    pub cpu_busy: f32,
    pub iowait: f32,
    pub load1: f32,
    /// /proc/pressure/cpu の some avg10。
    pub psi_cpu: Option<f32>,
    /// /proc/pressure/io の some avg10。
    pub psi_io: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct TopSnapshot {
    pub t_ms: u64,
    pub text: String,
}

pub struct LoadMonitor {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<(Vec<LoadSample>, Vec<TopSnapshot>)>>,
}

fn read_cpu() -> Option<(u64, u64, u64)> {
    // (総時間, アイドル, iowait)
    let s = std::fs::read_to_string("/proc/stat").ok()?;
    let line = s.lines().next()?;
    let v: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 5 {
        return None;
    }
    Some((v.iter().sum(), v[3], v[4]))
}

fn read_psi(path: &str) -> Option<f32> {
    let s = std::fs::read_to_string(path).ok()?;
    let some = s.lines().find(|l| l.starts_with("some"))?;
    let f = some.split_whitespace().find(|f| f.starts_with("avg10="))?;
    f[6..].parse().ok()
}

fn read_load1() -> f32 {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(f32::NAN)
}

fn top_snapshot() -> String {
    // 2回目の更新が直近0.5秒の値になる。
    let out = std::process::Command::new("top")
        .args(["-b", "-n", "2", "-d", "0.5", "-o", "%CPU", "-w", "160"])
        .output();
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout);
            let last = s.rsplit("top - ").next().unwrap_or("");
            last.lines().take(17).collect::<Vec<_>>().join("\n")
        }
        Err(e) => format!("top を実行できない: {e}"),
    }
}

impl LoadMonitor {
    pub fn start(counters: Arc<CaptureCounters>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = std::thread::spawn(move || {
            let epoch = counters.epoch;
            let mut samples = Vec::new();
            let mut tops = Vec::new();
            let mut prev = read_cpu();
            let mut seen_xruns = 0u64;
            let mut next = Instant::now() + Duration::from_secs(1);
            while !stop_t.load(Ordering::Relaxed) {
                if Instant::now() < next {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                next += Duration::from_secs(1);
                let cur = read_cpu();
                let (busy, iow) = match (prev, cur) {
                    (Some((t0, i0, w0)), Some((t1, i1, w1))) if t1 > t0 => {
                        let dt = (t1 - t0) as f32;
                        let idle = (i1 - i0) as f32;
                        let wait = (w1 - w0) as f32;
                        ((dt - idle - wait) / dt * 100.0, wait / dt * 100.0)
                    }
                    _ => (f32::NAN, f32::NAN),
                };
                prev = cur;
                let t_ms = epoch.elapsed().as_millis() as u64;
                samples.push(LoadSample {
                    t_ms,
                    cpu_busy: busy,
                    iowait: iow,
                    load1: read_load1(),
                    psi_cpu: read_psi("/proc/pressure/cpu"),
                    psi_io: read_psi("/proc/pressure/io"),
                });
                let x = counters.xruns.load(Ordering::Relaxed);
                if x > seen_xruns {
                    seen_xruns = x;
                    tops.push(TopSnapshot {
                        t_ms,
                        text: top_snapshot(),
                    });
                }
            }
            (samples, tops)
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub fn finish(mut self) -> (Vec<LoadSample>, Vec<TopSnapshot>) {
        self.stop.store(true, Ordering::Relaxed);
        self.handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

/// xrun 時刻に最も近い負荷の記録。
pub fn nearest(samples: &[LoadSample], t_ms: u64) -> Option<&LoadSample> {
    samples.iter().min_by_key(|s| s.t_ms.abs_diff(t_ms))
}
