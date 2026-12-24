//! 履歴バッファ: 直近数秒の生の音を持ち、入力の先頭からのサンプル位置で取り出す。
//!
//! スレッド間の受け渡し用 SPSC とは別物。検出した区間の前後の音を保存するときや、
//! 名前の終端から遡って命令側に渡すときに使う。確保は作るときだけ。

pub struct History {
    buf: Vec<f32>,
    /// 入力の先頭からのサンプル数（書いた総数）。
    total: u64,
}

impl History {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            buf: vec![0.0; capacity],
            total: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// 書いた総数（次に書くサンプルの位置）。
    pub fn total(&self) -> u64 {
        self.total
    }

    /// まだ持っている最も古いサンプルの位置。
    pub fn oldest(&self) -> u64 {
        self.total.saturating_sub(self.buf.len() as u64)
    }

    pub fn push(&mut self, x: &[f32]) {
        let cap = self.buf.len();
        // 容量より長ければ末尾だけ残す。
        let skip = x.len().saturating_sub(cap);
        let x2 = &x[skip..];
        self.total += skip as u64;
        let mut at = (self.total % cap as u64) as usize;
        let mut rest = x2;
        while !rest.is_empty() {
            let n = (cap - at).min(rest.len());
            self.buf[at..at + n].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            at = (at + n) % cap;
        }
        self.total += x2.len() as u64;
    }

    /// [start, end) を `out` の末尾に足す。もう持っていない、またはまだ書いていない区間なら false。
    pub fn copy_range(&self, start: u64, end: u64, out: &mut Vec<f32>) -> bool {
        if start > end || start < self.oldest() || end > self.total {
            return false;
        }
        let cap = self.buf.len() as u64;
        let mut p = start;
        while p < end {
            let at = (p % cap) as usize;
            let n = ((cap - at as u64).min(end - p)) as usize;
            out.extend_from_slice(&self.buf[at..at + n]);
            p += n as u64;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(a: u64, b: u64) -> Vec<f32> {
        (a..b).map(|v| v as f32).collect()
    }

    #[test]
    fn wraps_and_extracts() {
        let mut h = History::new(10);
        for c in [ramp(0, 7), ramp(7, 13), ramp(13, 18)] {
            h.push(&c);
        }
        assert_eq!(h.total(), 18);
        assert_eq!(h.oldest(), 8);
        let mut out = Vec::new();
        assert!(h.copy_range(8, 18, &mut out));
        assert_eq!(out, ramp(8, 18));
        out.clear();
        assert!(h.copy_range(9, 12, &mut out));
        assert_eq!(out, ramp(9, 12));
    }

    #[test]
    fn rejects_unavailable_ranges() {
        let mut h = History::new(10);
        h.push(&ramp(0, 15));
        let mut out = Vec::new();
        assert!(!h.copy_range(4, 8, &mut out)); // 古すぎる
        assert!(!h.copy_range(10, 16, &mut out)); // まだない
        assert!(!h.copy_range(12, 11, &mut out));
        assert!(out.is_empty());
        assert!(h.copy_range(15, 15, &mut out));
    }

    #[test]
    fn long_push_keeps_tail() {
        let mut h = History::new(4);
        h.push(&ramp(0, 11));
        let mut out = Vec::new();
        assert!(h.copy_range(7, 11, &mut out));
        assert_eq!(out, ramp(7, 11));
    }

    #[test]
    fn chunking_does_not_matter() {
        let mut a = History::new(37);
        let mut b = History::new(37);
        let x = ramp(0, 500);
        a.push(&x);
        for c in x.chunks(3) {
            b.push(c);
        }
        let (mut oa, mut ob) = (Vec::new(), Vec::new());
        assert!(a.copy_range(470, 500, &mut oa));
        assert!(b.copy_range(470, 500, &mut ob));
        assert_eq!(oa, ob);
    }
}
