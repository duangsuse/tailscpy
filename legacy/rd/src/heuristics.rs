//! 启发式 / 规则集合（90 §1.2）：位移对齐、精确滚轮公式、因子学习。纯函数，不读墙钟、不做 I/O。
//!
//! 对齐规则（goal-fix R4 / R5）：采集头位置由“当前帧对 A 已有内容（known）对齐”决定；预期位移只用来缩小搜索范围。
//! 接受必须是精确匹配（行 hash 相等），且有足够多、足够大比例的有信息量行支持。对不上就返回 None——不放宽。

use crate::lit::FxMap;

/// 对齐参数（来自参数表）
#[derive(Clone, Copy, Debug)]
pub struct AlignCfg { pub min_rows: u32, pub ratio: f64, pub min_info: u32 }

/// 当前帧的一行：masked 行 hash 与信息量
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSig { pub hash: u64, pub info: u32 }

/// 求新的采集头（区域顶部对应的内容 y）。
/// - `known(y)`：内容 y 处 A 已有行的 hash；
/// - `index`：A 已有行里**唯一出现**的 hash → 内容 y（重复 hash 的纯色 / 分隔线 / 重复条目不进索引，不投票）；
/// - `expect`：刚注入的滚动预期位移（内容上移为正）。
/// 返回 (新采集头, 支持行数)。
pub fn align(rows: &[RowSig], known: &dyn Fn(i64) -> Option<u64>, index: &FxMap<u64, i64>, head: i64, expect: Option<i64>, c: AlignCfg) -> Option<(i64, u32)> {
    let mut cands: Vec<i64> = vec![head];
    if let Some(e) = expect { for d in [0, -1, 1, -2, 2] { cands.push(head + e + d) } }
    // 投票：有信息量的行在索引里找到唯一位置 → 一票给“新采集头 = 该位置 − 行号”
    let mut votes: FxMap<i64, u32> = FxMap::default();
    for (r, s) in rows.iter().enumerate() {
        if s.info < c.min_info { continue }
        if let Some(&y) = index.get(&s.hash) { *votes.entry(y - r as i64).or_insert(0) += 1 }
    }
    let mut vs: Vec<(i64, u32)> = votes.into_iter().collect();
    vs.sort_by(|a, b| b.1.cmp(&a.1).then((a.0 - head).abs().cmp(&(b.0 - head).abs())));
    for (h, _) in vs.iter().take(3) { cands.push(*h) }
    cands.dedup();
    let mut best: Option<(i64, u32, u32)> = None;   // (head, matched, overlapped)
    for &h in &cands {
        let (mut m, mut o) = (0u32, 0u32);
        for (r, s) in rows.iter().enumerate() {
            if s.info < c.min_info { continue }
            if let Some(k) = known(h + r as i64) { o += 1; if k == s.hash { m += 1 } }
        }
        if best.map_or(true, |b| m > b.1) { best = Some((h, m, o)) }
    }
    let (h, m, o) = best?;
    (m >= c.min_rows && m as f64 >= c.ratio * o as f64).then_some((h, m))
}

/// 精确滚轮公式（30 §3）：要滚 n 像素（内容上移为正），注入的 AXIS_VSCROLL 轴值。factor = 每格像素数。
/// Android 的滚轮向下（内容上移）是负轴值。
pub fn wheel_axis(n: i64, factor: f64) -> f64 { if n == 0 { 0.0 } else { -(n.signum() as f64) * (n.abs() as f64 + 0.5) / factor } }

/// 因子学习：注入 `asked` 像素实际（精确对齐后）只走了 `got` 像素 → 修正每格像素数。只在两者同号且都不小时更新，
/// 并做一次平滑（避免一帧的到边截断把因子学歪）。
pub fn learn_factor(factor: f64, asked: i64, got: i64) -> f64 {
    if asked.signum() != got.signum() || asked.abs() < 32 || got.abs() < 16 { return factor }
    let f = factor * (asked.abs() as f64 + 0.5) / (got.abs() as f64 + 0.5);
    (factor * 0.5 + f * 0.5).clamp(16.0, 4096.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    const C: AlignCfg = AlignCfg { min_rows: 4, ratio: 0.6, min_info: 2 };
    fn page(n: usize) -> Vec<RowSig> {
        // 有信息量的行夹着纯色分隔线（hash 相同、info=0）和重复条目
        (0..n).map(|y| if y % 9 == 0 { RowSig { hash: 7, info: 0 } } else if y % 50 == 25 { RowSig { hash: 99, info: 5 } } else { RowSig { hash: 1000 + y as u64, info: 6 } }).collect()
    }
    fn setup(p: &[RowSig]) -> FxMap<u64, i64> {
        let mut cnt: FxMap<u64, u32> = FxMap::default(); for s in p { *cnt.entry(s.hash).or_insert(0) += 1 }
        p.iter().enumerate().filter(|(_, s)| cnt[&s.hash] == 1).map(|(y, s)| (s.hash, y as i64)).collect()
    }
    #[test] fn finds_shift_by_vote_and_with_expectation() {
        let p = page(600); let idx = setup(&p[..300]);
        let known = |y: i64| if (0..300).contains(&y) { Some(p[y as usize].hash) } else { None };
        let cur: Vec<RowSig> = p[120..320].to_vec();   // 采集头从 0 滚到 120，下面 20 行是新的
        assert_eq!(align(&cur, &known, &idx, 0, None, C).unwrap().0, 120);
        assert_eq!(align(&cur, &known, &idx, 0, Some(119), C).unwrap().0, 120);   // 预期差 1 px 也能对上（设置的 N−1）
    }
    #[test] fn rejects_when_nothing_matches_exactly() {
        let p = page(300); let idx = setup(&p);
        let known = |y: i64| if (0..300).contains(&y) { Some(p[y as usize].hash) } else { None };
        let other: Vec<RowSig> = (0..200).map(|y| RowSig { hash: 50_000 + y, info: 6 }).collect();
        assert!(align(&other, &known, &idx, 0, Some(40), C).is_none());
    }
    #[test] fn uniform_rows_do_not_vote() {
        let flat: Vec<RowSig> = (0..100).map(|_| RowSig { hash: 7, info: 0 }).collect();
        let idx = FxMap::default(); let known = |_y: i64| Some(7u64);
        assert!(align(&flat, &known, &idx, 0, Some(30), C).is_none(), "纯色画面不能当作对齐成功");
    }
    #[test] fn wheel_formula_and_learning() {
        assert!((wheel_axis(333, 168.0) + 333.5 / 168.0).abs() < 1e-9);
        assert_eq!(wheel_axis(0, 168.0), 0.0);
        assert!(wheel_axis(-100, 168.0) > 0.0);
        let f = learn_factor(168.0, 600, 300); assert!(f > 168.0 && f < 336.0 * 1.01);
        assert_eq!(learn_factor(168.0, 600, -10), 168.0);
    }
}
