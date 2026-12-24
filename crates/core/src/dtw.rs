//! DTW（動的時間伸縮）。コサイン距離、長さの和で正規化する。
//!
//! local-wake（librosa.sequence.dtw、metric='cosine'）と同じ計算:
//! - 局所コスト C[i][j] = 1 − (a_i·b_j) / (|a_i||b_j|)
//! - 累積 D[i][j] = C[i][j] + min(D[i−1][j−1], D[i−1][j], D[i][j−1])（重みはすべて 1）
//! - 距離 = D[n−1][m−1] / (n + m)
//!
//! 内部は f64。

/// 特徴量の列（時間 × 次元、行優先）。
#[derive(Debug, Clone, PartialEq)]
pub struct Features {
    dim: usize,
    data: Vec<f32>,
}

impl Features {
    pub fn new(dim: usize, data: Vec<f32>) -> Self {
        assert!(
            dim > 0 && data.len().is_multiple_of(dim),
            "次元とデータ長が合わない"
        );
        Self { dim, data }
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// フレーム数。
    pub fn len(&self) -> usize {
        self.data.len() / self.dim
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn frame(&self, i: usize) -> &[f32] {
        &self.data[i * self.dim..(i + 1) * self.dim]
    }

    /// 末尾の `n` フレーム（足りなければ全部）。
    pub fn tail(&self, n: usize) -> Features {
        let skip = self.len().saturating_sub(n);
        Features::new(self.dim, self.data[skip * self.dim..].to_vec())
    }

    pub fn as_slice(&self) -> &[f32] {
        &self.data
    }
}

fn norms(f: &Features) -> Vec<f64> {
    (0..f.len())
        .map(|i| {
            f.frame(i)
                .iter()
                .map(|&v| (v as f64) * (v as f64))
                .sum::<f64>()
                .sqrt()
        })
        .collect()
}

/// コサイン距離（ゼロベクトルを含むときは 1 とする）。
fn cosine(a: &[f32], na: f64, b: &[f32], nb: f64) -> f64 {
    if na == 0.0 || nb == 0.0 {
        return 1.0;
    }
    let dot: f64 = a.iter().zip(b).map(|(&x, &y)| x as f64 * y as f64).sum();
    1.0 - dot / (na * nb)
}

/// 正規化した DTW 距離。どちらかが空なら `None`。
pub fn dtw_cosine_normalized(a: &Features, b: &Features) -> Option<f64> {
    assert_eq!(a.dim(), b.dim(), "次元が違う");
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return None;
    }
    let (na, nb) = (norms(a), norms(b));
    // 1 行ずつ更新する（メモリは O(m)）。
    let mut prev = vec![f64::INFINITY; m];
    let mut cur = vec![f64::INFINITY; m];
    for (i, &na_i) in na.iter().enumerate() {
        let ai = a.frame(i);
        for j in 0..m {
            let c = cosine(ai, na_i, b.frame(j), nb[j]);
            let best = if i == 0 && j == 0 {
                0.0
            } else {
                let mut v = f64::INFINITY;
                if i > 0 && j > 0 {
                    v = v.min(prev[j - 1]);
                }
                if i > 0 {
                    v = v.min(prev[j]);
                }
                if j > 0 {
                    v = v.min(cur[j - 1]);
                }
                v
            };
            cur[j] = c + best;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    Some(prev[m - 1] / (n + m) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(rows: &[&[f32]]) -> Features {
        let dim = rows[0].len();
        Features::new(dim, rows.iter().flat_map(|r| r.iter().copied()).collect())
    }

    #[test]
    fn identical_is_zero() {
        let a = f(&[&[1.0, 0.0], &[0.5, 0.5], &[0.0, 1.0]]);
        assert!(dtw_cosine_normalized(&a, &a).unwrap().abs() < 1e-12);
    }

    #[test]
    fn time_stretch_is_free() {
        // 同じ向きのフレームを繰り返しても距離は 0（DTW が吸収する）。
        let a = f(&[&[1.0, 0.0], &[0.0, 1.0]]);
        let b = f(&[&[1.0, 0.0], &[2.0, 0.0], &[0.0, 3.0], &[0.0, 1.0]]);
        assert!(dtw_cosine_normalized(&a, &b).unwrap().abs() < 1e-12);
    }

    #[test]
    fn hand_computed() {
        // a = [x, y], b = [y]: C = [[1], [0]]、D = [[1], [1]]、距離 = 1 / 3。
        let a = f(&[&[1.0, 0.0], &[0.0, 1.0]]);
        let b = f(&[&[0.0, 1.0]]);
        assert!((dtw_cosine_normalized(&a, &b).unwrap() - 1.0 / 3.0).abs() < 1e-12);
        // 直交 2 フレームずつ逆順: C = [[1,0],[0,1]]、D[1][1] = 1 + min(1, 1, 1) = 2 → 2/4。
        let c = f(&[&[0.0, 1.0], &[1.0, 0.0]]);
        assert!((dtw_cosine_normalized(&a, &c).unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn symmetric_and_scale_free() {
        let a = f(&[&[1.0, 2.0, 0.5], &[0.2, -1.0, 0.3], &[0.0, 0.4, 1.0]]);
        let b = f(&[&[2.0, 4.0, 1.0], &[0.1, 0.1, 0.9]]);
        let d1 = dtw_cosine_normalized(&a, &b).unwrap();
        let d2 = dtw_cosine_normalized(&b, &a).unwrap();
        assert!((d1 - d2).abs() < 1e-12);
        // 10 倍すると f32 の丸めが入るので、許容誤差は f32 の精度に合わせる。
        let a10 = Features::new(3, a.as_slice().iter().map(|v| v * 10.0).collect());
        assert!((dtw_cosine_normalized(&a10, &b).unwrap() - d1).abs() < 1e-7);
    }

    #[test]
    fn empty_and_zero_vectors() {
        let a = f(&[&[1.0, 0.0]]);
        assert!(dtw_cosine_normalized(&a, &Features::new(2, vec![])).is_none());
        let z = f(&[&[0.0, 0.0]]);
        assert!((dtw_cosine_normalized(&a, &z).unwrap() - 0.5).abs() < 1e-12);
    }
}
