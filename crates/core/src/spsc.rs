//! スレッド間の受け渡し用 SPSC（単一生産者・単一消費者）ロックフリー・リングバッファ。
//!
//! 取り込みコールバック → 処理スレッドの受け渡しに使う。
//! 直近数秒を保持する「履歴バッファ」とは別物なので混同しないこと。
//!
//! - 生産者側はメモリ確保・ロック・待機をしない。`push` は音声コールバック内で呼んでよい。
//! - 満杯のときは入りきらない分を捨てるが、捨てたサンプル数とオーバーラン回数を必ず数える。
//!   黙って捨てることはない。

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// 生産者と消費者のインデックスが同じキャッシュラインに乗らないようにする。
#[repr(align(128))]
struct CachePadded<T>(T);

struct Shared<T> {
    buf: Box<[UnsafeCell<MaybeUninit<T>>]>,
    mask: usize,
    /// これまでに書いた総数（単調増加、usize::MAX で折り返す）。書くのは生産者だけ。
    head: CachePadded<AtomicUsize>,
    /// これまでに読んだ総数（単調増加、折り返す）。書くのは消費者だけ。
    tail: CachePadded<AtomicUsize>,
    dropped_samples: AtomicU64,
    overrun_events: AtomicU64,
    /// 生産者が観測した最大充填量。
    max_fill: AtomicUsize,
}

// SAFETY: [tail, head) のスロットは消費者のもの、それ以外は生産者のもの。
// head/tail の Release ストアで、所有が移る前にスロットの中身が公開される。
unsafe impl<T: Copy + Send> Sync for Shared<T> {}
unsafe impl<T: Copy + Send> Send for Shared<T> {}

/// オーバーランの統計。どちら側からでも読める。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverrunStats {
    pub dropped_samples: u64,
    pub overrun_events: u64,
    pub max_fill: usize,
    pub capacity: usize,
}

pub struct Producer<T> {
    shared: Arc<Shared<T>>,
}

pub struct Consumer<T> {
    shared: Arc<Shared<T>>,
}

/// 少なくとも `min_capacity` サンプル入るバッファを作る（2のべき乗に切り上げ）。
pub fn channel<T: Copy + Send>(min_capacity: usize) -> (Producer<T>, Consumer<T>) {
    let capacity = min_capacity.max(2).next_power_of_two();
    let buf = (0..capacity)
        .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let shared = Arc::new(Shared {
        buf,
        mask: capacity - 1,
        head: CachePadded(AtomicUsize::new(0)),
        tail: CachePadded(AtomicUsize::new(0)),
        dropped_samples: AtomicU64::new(0),
        overrun_events: AtomicU64::new(0),
        max_fill: AtomicUsize::new(0),
    });
    (
        Producer {
            shared: shared.clone(),
        },
        Consumer { shared },
    )
}

impl<T> Shared<T> {
    fn capacity(&self) -> usize {
        self.mask + 1
    }

    fn stats(&self) -> OverrunStats {
        OverrunStats {
            dropped_samples: self.dropped_samples.load(Ordering::Relaxed),
            overrun_events: self.overrun_events.load(Ordering::Relaxed),
            max_fill: self.max_fill.load(Ordering::Relaxed),
            capacity: self.capacity(),
        }
    }
}

impl<T: Copy + Send> Producer<T> {
    /// 入るだけ書き込み、書いた数を返す。
    /// 入りきらなかった分は破棄として数える（1回の呼び出しにつきオーバーラン1回）。
    /// メモリ確保・ロック・待機はしない。
    pub fn push(&mut self, data: &[T]) -> usize {
        let s = &*self.shared;
        let head = s.head.0.load(Ordering::Relaxed);
        let tail = s.tail.0.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        let free = s.capacity() - used;
        let n = data.len().min(free);

        let start = head & s.mask;
        let first = n.min(s.capacity() - start);
        // SAFETY: [head, head+n) は空きスロットで、書くのは生産者だけ。
        // T: Copy なので、MaybeUninit<T> のスロットは drop せずに上書きしてよい。
        unsafe {
            let base = s.buf.as_ptr() as *mut MaybeUninit<T>;
            std::ptr::copy_nonoverlapping(
                data.as_ptr() as *const MaybeUninit<T>,
                base.add(start),
                first,
            );
            std::ptr::copy_nonoverlapping(
                data.as_ptr().add(first) as *const MaybeUninit<T>,
                base,
                n - first,
            );
        }
        s.head.0.store(head.wrapping_add(n), Ordering::Release);

        let fill = used + n;
        if fill > s.max_fill.load(Ordering::Relaxed) {
            s.max_fill.store(fill, Ordering::Relaxed);
        }
        let dropped = data.len() - n;
        if dropped > 0 {
            s.dropped_samples
                .fetch_add(dropped as u64, Ordering::Relaxed);
            s.overrun_events.fetch_add(1, Ordering::Relaxed);
        }
        n
    }

    pub fn capacity(&self) -> usize {
        self.shared.capacity()
    }

    pub fn stats(&self) -> OverrunStats {
        self.shared.stats()
    }
}

impl<T: Copy + Send> Consumer<T> {
    /// 最大 `out.len()` サンプルを `out` にコピーしてスロットを解放し、その数を返す。
    pub fn pop(&mut self, out: &mut [T]) -> usize {
        let s = &*self.shared;
        let tail = s.tail.0.load(Ordering::Relaxed);
        let head = s.head.0.load(Ordering::Acquire);
        let n = head.wrapping_sub(tail).min(out.len());

        let start = tail & s.mask;
        let first = n.min(s.capacity() - start);
        // SAFETY: [tail, tail+n) は生産者が初期化し、head の Release ストアで公開済み。
        // tail が進むまで生産者はこれらに触れない。
        unsafe {
            let base = s.buf.as_ptr() as *const MaybeUninit<T>;
            std::ptr::copy_nonoverlapping(
                base.add(start),
                out.as_mut_ptr() as *mut MaybeUninit<T>,
                first,
            );
            std::ptr::copy_nonoverlapping(
                base,
                out.as_mut_ptr().add(first) as *mut MaybeUninit<T>,
                n - first,
            );
        }
        s.tail.0.store(tail.wrapping_add(n), Ordering::Release);
        n
    }

    /// 今すぐ読めるサンプル数。
    pub fn len(&self) -> usize {
        let s = &*self.shared;
        let head = s.head.0.load(Ordering::Acquire);
        let tail = s.tail.0.load(Ordering::Relaxed);
        head.wrapping_sub(tail)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capacity(&self) -> usize {
        self.shared.capacity()
    }

    pub fn stats(&self) -> OverrunStats {
        self.shared.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_rounds_up_to_power_of_two() {
        let (p, c) = channel::<f32>(1000);
        assert_eq!(p.capacity(), 1024);
        assert_eq!(c.capacity(), 1024);
    }

    #[test]
    fn wraps_around_preserving_order() {
        let (mut p, mut c) = channel::<u32>(8);
        let mut next_in = 0u32;
        let mut next_out = 0u32;
        let mut out = [0u32; 8];
        // 書き込み・読み出しの大きさを変えて、さまざまな位置で末尾をまたがせる。
        for round in 0..100 {
            let k = 1 + (round % 7) as usize;
            let data: Vec<u32> = (next_in..next_in + k as u32).collect();
            assert_eq!(p.push(&data), k);
            next_in += k as u32;
            let got = c.pop(&mut out);
            assert_eq!(got, k);
            for &v in &out[..got] {
                assert_eq!(v, next_out);
                next_out += 1;
            }
        }
        assert!(c.is_empty());
        assert_eq!(c.stats().dropped_samples, 0);
        assert_eq!(c.stats().overrun_events, 0);
    }

    #[test]
    fn wraps_with_partial_reads() {
        let (mut p, mut c) = channel::<u32>(8);
        assert_eq!(p.push(&[0, 1, 2, 3, 4, 5]), 6);
        let mut out = [0u32; 4];
        assert_eq!(c.pop(&mut out), 4);
        assert_eq!(out, [0, 1, 2, 3]);
        // head=6, tail=4: この書き込みはスロット 6,7,0,1,2 にまたがる。
        assert_eq!(p.push(&[6, 7, 8, 9, 10]), 5);
        let mut out = [0u32; 8];
        assert_eq!(c.pop(&mut out), 7);
        assert_eq!(&out[..7], &[4, 5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn full_buffer_counts_drops() {
        let (mut p, mut c) = channel::<u32>(4);
        assert_eq!(p.push(&[1, 2, 3]), 3);
        // 残り1枠: 1つ書けて2つ捨てる。
        assert_eq!(p.push(&[4, 5, 6]), 1);
        // 完全に満杯: すべて捨てる。
        assert_eq!(p.push(&[7]), 0);
        let st = p.stats();
        assert_eq!(st.dropped_samples, 3);
        assert_eq!(st.overrun_events, 2);
        assert_eq!(st.max_fill, 4);
        assert_eq!(c.len(), 4);

        // 残したデータは壊れておらず、古いサンプルが上書きされていない。
        let mut out = [0u32; 8];
        assert_eq!(c.pop(&mut out), 4);
        assert_eq!(&out[..4], &[1, 2, 3, 4]);

        // 読み出せば再び使える。
        assert_eq!(p.push(&[8, 9]), 2);
        assert_eq!(c.pop(&mut out), 2);
        assert_eq!(&out[..2], &[8, 9]);
        assert_eq!(c.stats().dropped_samples, 3);
    }

    #[test]
    fn pop_from_empty_returns_zero() {
        let (_p, mut c) = channel::<f32>(4);
        let mut out = [0.0f32; 4];
        assert_eq!(c.pop(&mut out), 0);
    }

    #[test]
    fn concurrent_producer_consumer_keeps_order() {
        const N: u64 = 2_000_000;
        // 頻繁に満杯・折り返しが起きるよう小さくする。
        let (mut p, mut c) = channel::<u64>(64);

        let producer = std::thread::spawn(move || {
            let mut next = 0u64;
            let mut chunk = [0u64; 37];
            while next < N {
                let k = (chunk.len() as u64).min(N - next) as usize;
                for (i, slot) in chunk[..k].iter_mut().enumerate() {
                    *slot = next + i as u64;
                }
                // このテストではデータを失わないよう、入らなかった分は再送する。
                let mut off = 0;
                while off < k {
                    let w = p.push(&chunk[off..k]);
                    off += w;
                    if w == 0 {
                        std::thread::yield_now();
                    }
                }
                next += k as u64;
            }
            p.stats()
        });

        let mut expected = 0u64;
        let mut out = [0u64; 23];
        while expected < N {
            let n = c.pop(&mut out);
            if n == 0 {
                std::thread::yield_now();
                continue;
            }
            for &v in &out[..n] {
                assert_eq!(v, expected, "順序が狂ったか、サンプルが壊れた");
                expected += 1;
            }
        }
        let st = producer.join().unwrap();
        assert!(c.is_empty());
        assert!(st.max_fill <= 64);
        // オーバーランが起きた（生産者が再送した）なら、すべて数えられている。
        assert_eq!(st.overrun_events > 0, st.dropped_samples > 0);
    }

    #[test]
    fn concurrent_with_drops_counts_exactly() {
        // 生産者は再送しない。受信数 + 破棄数 = 送信数 になること。
        const N: u64 = 1_000_000;
        let (mut p, mut c) = channel::<u64>(32);
        let producer = std::thread::spawn(move || {
            let chunk = [0u64; 50];
            let mut sent = 0u64;
            while sent < N {
                let k = (chunk.len() as u64).min(N - sent) as usize;
                p.push(&chunk[..k]);
                sent += k as u64;
            }
        });
        let mut received = 0u64;
        let mut out = [0u64; 16];
        loop {
            let n = c.pop(&mut out);
            received += n as u64;
            if n == 0 && producer.is_finished() && c.is_empty() {
                break;
            }
        }
        producer.join().unwrap();
        let st = c.stats();
        assert_eq!(received + st.dropped_samples, N);
    }
}
