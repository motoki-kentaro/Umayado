//! 現地時刻の書式化（libc の localtime_r を使う）。

use std::time::{SystemTime, UNIX_EPOCH};

fn tm_of(t: SystemTime) -> (libc::tm, u32) {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as libc::time_t;
    // SAFETY: localtime_r は渡した構造体に書き込むだけ。
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    (tm, d.subsec_millis())
}

/// "HH:MM:SS.mmm"
pub fn hms(t: SystemTime) -> String {
    let (tm, ms) = tm_of(t);
    format!(
        "{:02}:{:02}:{:02}.{ms:03}",
        tm.tm_hour, tm.tm_min, tm.tm_sec
    )
}

/// "YYYY-MM-DDTHH:MM:SS+09:00"
pub fn iso(t: SystemTime) -> String {
    let (tm, _) = tm_of(t);
    let off = tm.tm_gmtoff / 60;
    let sign = if off < 0 { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        off.abs() / 60,
        off.abs() % 60
    )
}

/// 論理日付 "YYYY-MM-DD"。`day_starts_hour` 時より前は前日とする。
pub fn logical_date(t: SystemTime, day_starts_hour: u32) -> String {
    let shifted = t - std::time::Duration::from_secs(day_starts_hour as u64 * 3600);
    let (tm, _) = tm_of(shifted);
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

/// "YYYYMMDD-HHMMSS"（クリップ名に使う。~/wake のクリップと同じ形）
pub fn compact(t: SystemTime) -> String {
    let (tm, _) = tm_of(t);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
