//! §4B 显示端滚动平滑（只是显示层：不写解码参考帧 / 历史 / 池 / 哈希，换向、到边、RESET 立即回到真实帧）。
//!
//! 问题：B 把约 87 fps 的采集格点抽成 60 fps 提交，相邻真实帧的原点步长在 7 / 15 px 间交替（步长 CV ≈ 0.34），
//! 浏览器逐 rAF 呈现「最新真实帧」就是这条不均匀的阶梯。这里对最近若干次提交（时刻，原点）做回归直线，
//! 取直线在 `now − D` 处的值作为显示原点，D = 0.75 T̂（T̂ = 相邻原点变化的间隔中位数），再夹进
//! 「最近两张原点不同的真实帧」的范围（往运动方向最多超前 L 行，超前行没有像素、由调用方填占位）。
//! 夹紧保证：显示位置永远落在两张真实纹理之间（加 L 行），换向时误差不超过一个真实步长。
use std::collections::VecDeque;

/// 超前真实帧的最大行数（前沿占位行数上限）。
pub const LEAD: f64 = 4.0;

pub struct Smooth {
    pub on: bool,
    pub active: bool,
    epoch: u32,
    /// (提交时刻 ms, 原点)，每次提交一条，最多留 24 条
    pts: VecDeque<(f64, i64)>,
    last_s: f64,
    /// 最近一次 `target` 的偏移（显示原点 − 当前原点）与占位行数（HUD / 测试用）
    pub d: i64,
    pub miss: u32,
    pub view: Vec<u32>,
    /// 调试计数：[armed 调用, armed 成功, 提交数, 各失败原因 0..8 在 armed 里的次数...]（trace 报告用）
    pub stat: [u32; 12],
}

impl Smooth {
    pub const fn new() -> Self {
        Self { on: false, active: false, epoch: 0, pts: VecDeque::new(), last_s: 0.0, d: 0, miss: 0, view: Vec::new(), stat: [0; 12] }
    }

    /// 记一次真实提交。内容空间（epoch）变了 = 换页，旧轨迹作废。
    pub fn commit(&mut self, now: f64, origin: i64, epoch: u32) {
        if epoch != self.epoch {
            self.epoch = epoch;
            self.pts.clear();
            self.active = false;
        }
        self.stat[2] += 1;
        self.pts.push_back((now, origin));
        while self.pts.len() > 24 {
            self.pts.pop_front();
        }
    }

    pub fn reset(&mut self) {
        self.pts.clear();
        self.active = false;
    }

    /// 此刻是否满足「在平滑地滚」：最近 250 ms 内至少两次原点变化、最后两次同号、且最后一次变化不太旧。
    pub fn armed(&mut self, now: f64) -> bool {
        self.stat[0] += 1;
        if !self.on {
            self.stat[3] += 1;
            return false;
        }
        match self.steps(now) {
            Ok(_) => {
                self.stat[1] += 1;
                true
            }
            Err(c) => {
                self.stat[3 + c as usize] += 1;
                false
            }
        }
    }

    /// (最后两次变化同号时) 最近的原点变化：(时刻, 步长)，以及 T̂。
    fn steps(&self, now: f64) -> Result<(Vec<(f64, i64)>, f64), u8> {
        let mut st: Vec<(f64, i64)> = Vec::new();
        for w in self.pts.iter().collect::<Vec<_>>().windows(2) {
            if w[1].1 != w[0].1 && w[1].0 >= now - 250.0 {
                st.push((w[1].0, w[1].1 - w[0].1));
            }
        }
        if st.len() < 2 {
            return Err(1);
        }
        let n = st.len();
        if st[n - 1].1.signum() != st[n - 2].1.signum() {
            return Err(2); // 换向：立刻回真实帧
        }
        let mut iv: Vec<f64> = st.windows(2).rev().take(6).map(|p| p[1].0 - p[0].0).collect();
        iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let that = iv[iv.len() / 2].clamp(8.0, 120.0);
        let age = now - st[n - 1].0;
        if age > 2.5 * that + 12.0 {
            return Err(3); // 停了：回真实帧
        }
        Ok((st, that))
    }

    /// 此刻的显示偏移 d（显示原点 = `cur + d`）。`cur` = 当前真实原点，`prev` = 上一张原点不同的真实帧的原点。
    /// None = 不平滑（调用方画真实帧）。
    pub fn target(&mut self, now: f64, cur: i64, prev: i64) -> Option<i64> {
        let ok = (|| {
            if !self.on || cur == prev {
                return None;
            }
            let (st, that) = self.steps(now).ok()?;
            let dir = (cur - prev).signum();
            if st[st.len() - 1].1.signum() != dir {
                return None;
            }
            let win = (6.0 * that).max(120.0);
            let pts: Vec<(f64, f64)> = self.pts.iter().rev().take_while(|p| now - p.0 <= win).take(8).map(|p| (p.0 - now, p.1 as f64)).collect();
            if pts.len() < 3 {
                return None;
            }
            let n = pts.len() as f64;
            let (mt, mo) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
            let sxx: f64 = pts.iter().map(|p| (p.0 - mt).powi(2)).sum();
            let k = if sxx > 0.0 { pts.iter().map(|p| (p.0 - mt) * (p.1 - mo)).sum::<f64>() / sxx } else { 0.0 };
            if k * dir as f64 <= 0.0 {
                return None; // 回归斜率与最近一步反号：不可信
            }
            let b = mo - k * mt; // 直线在 now 处的值：t=0 → b
            let x = b + k * (-0.75 * that);
            let age = now - st[st.len() - 1].0;
            let lead = LEAD * (1.0 - age / (1.2 * that)).max(0.0);
            let (mut lo, mut hi) = (cur.min(prev) as f64, cur.max(prev) as f64);
            if dir > 0 {
                hi = cur as f64 + lead;
            } else {
                lo = cur as f64 - lead;
            }
            let mut s = x.clamp(lo, hi);
            if self.active {
                // 同向不回退：放在夹紧之后（前沿允许的超前量会随提交变老而衰减，高刷新率下一个提交间隔里有好几个 tick，
                // 不能让衰减的上限把已经显示的位置往回压）。最多比真实帧多出 LEAD 行，下一次提交 / 停止时回到真实帧。
                s = if dir > 0 { s.max(self.last_s) } else { s.min(self.last_s) };
            }
            self.last_s = s;
            Some(s.round() as i64 - cur)
        })();
        self.active = ok.is_some();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 虚拟时钟：手指匀速 540 px/s；B 以 87 Hz 采集、60 Hz 取最新 → 相邻提交的原点步长在约 7 / 15 px 间交替；
    /// A 在两次提交之间的 rAF 时刻取显示位置。返回（各 rAF 显示原点，各 rAF 时刻，最大超前行数）。
    fn run(smooth: bool) -> (Vec<f64>, Vec<f64>, i64) {
        let (v, tc, tick) = (540.0f64, 1000.0f64 / 87.0, 1000.0f64 / 60.0);
        let mut s = Smooth::new();
        s.on = smooth;
        let (mut shown, mut times, mut leadmax) = (vec![], vec![], 0i64);
        let (mut cur, mut prev) = (0i64, 0i64);
        for k in 1..100 {
            let t = k as f64 * tick;
            let o = (v * ((t / tc).floor() * tc) / 1000.0).round() as i64;
            if o != cur {
                prev = cur;
                cur = o;
            }
            s.commit(t, cur, 1);
            let r = t + tick * 0.5;
            let d = if smooth && cur != prev { s.target(r, cur, prev) } else { None }.unwrap_or(0);
            if let Some(_) = (smooth && s.active).then_some(()) {
                let (lo, hi) = ((prev - cur).min(0), LEAD as i64);
                let (lo2, hi2) = ((prev - cur).max(0), 0);
                assert!((cur > prev && d >= lo && d <= hi) || (cur < prev && d >= -(LEAD as i64) && d <= lo2.max(hi2)), "d 越界 {d} prev {prev} cur {cur}");
            }
            if k >= 20 && k < 90 {
                shown.push((cur + d) as f64);
                times.push(r);
                leadmax = leadmax.max(d);
            }
        }
        (shown, times, leadmax)
    }

    fn rms(shown: &[f64], t: &[f64]) -> f64 {
        let n = shown.len() as f64;
        let (mt, mo) = (t.iter().sum::<f64>() / n, shown.iter().sum::<f64>() / n);
        let k = t.iter().zip(shown).map(|(a, b)| (a - mt) * (b - mo)).sum::<f64>() / t.iter().map(|a| (a - mt).powi(2)).sum::<f64>();
        (t.iter().zip(shown).map(|(a, b)| (b - (mo + k * (a - mt))).powi(2)).sum::<f64>() / n).sqrt()
    }

    #[test]
    fn smooths_constant_velocity() {
        let (h, t, _) = run(false);
        let (s, t2, lead) = run(true);
        let (rh, rs) = (rms(&h, &t), rms(&s, &t2));
        assert!(rs < rh * 0.7, "平滑后残差应明显更小：hold {rh:.2} smooth {rs:.2}");
        assert!(lead <= LEAD as i64);
    }


    /// 真实 trace 夹具（razr 40 NewPipe 拖动 3 s 的恒速段，(提交时刻 ms, 原点)）：相邻步长 6–15 px 交替。
    const FIX: &[(f64, i64)] = &[
        (77.1, 0), (86.6, 6), (97.8, 13), (114.6, 21), (132.5, 35), (149.5, 42),
        (168.5, 56), (182.6, 63), (198.7, 78), (215.7, 85), (237.6, 99), (248.6, 106),
        (270.3, 120), (282.6, 127), (297.3, 142), (313.6, 148), (333.0, 163), (346.8, 171),
        (365.3, 177), (383.3, 192), (400.5, 206), (413.8, 213), (435.2, 228), (446.4, 235),
        (470.7, 249), (479.7, 255), (499.1, 269), (512.3, 278), (530.3, 285), (547.9, 298),
        (567.2, 306), (580.1, 321), (599.5, 335), (616.3, 342), (633.8, 356), (646.6, 363),
        (665.5, 370), (683.2, 384), (699.2, 392), (714.6, 405), (732.7, 420), (745.5, 427),
    ];

    /// 用真实提交序列在 180 Hz（5.56 ms）的 rAF 上回放：显示位置在整个恒速段内不得回退（旧版前沿超前量随时间衰减，
    /// 会把已显示的位置往回压 1 px），并且始终落在最近两张真实帧的范围内（往前最多 LEAD 行）。
    #[test]
    fn replays_real_trace_without_stepping_back() {
        let mut s = Smooth::new();
        s.on = true;
        let (mut cur, mut prev, mut next) = (0i64, 0i64, 0usize);
        let mut last: Option<i64> = None;
        let mut r = 100.0;
        let (mut lead_ticks, mut ticks) = (0, 0);
        while r < 740.0 {
            while next < FIX.len() && FIX[next].0 <= r {
                if FIX[next].1 != cur {
                    prev = cur;
                    cur = FIX[next].1;
                }
                s.commit(FIX[next].0, cur, 1);
                next += 1;
            }
            if let Some(d) = if cur != prev { s.target(r, cur, prev) } else { None } {
                let shown = cur + d;
                ticks += 1;
                lead_ticks += (d > 0) as i32;
                assert!(d <= LEAD as i64 && shown >= prev, "越界：r={r:.1} d={d} cur={cur} prev={prev}");
                if let Some(l) = last {
                    assert!(shown >= l, "回退：r={r:.1} 上一次 {l} 这次 {shown} (cur {cur} prev {prev})");
                }
                last = Some(shown);
            } else {
                last = None;
            }
            r += 1000.0 / 180.0;
        }
        assert!(ticks > 80 && lead_ticks > 0, "夹具应让平滑生效并出现前沿超前：ticks={ticks} lead_ticks={lead_ticks}");
    }

    /// 180 Hz 的 rAF（一个提交间隔里 3 个 tick）：显示位置在恒速段内不得回退。
    #[test]
    fn never_steps_back_at_high_refresh() {
        let (v, tc, tick) = (540.0f64, 1000.0f64 / 87.0, 1000.0f64 / 60.0);
        let mut s = Smooth::new();
        s.on = true;
        let (mut cur, mut prev) = (0i64, 0i64);
        let mut last: Option<i64> = None;
        for k in 1..120 {
            let t = k as f64 * tick;
            let o = (v * ((t / tc).floor() * tc) / 1000.0).round() as i64;
            if o != cur {
                prev = cur;
                cur = o;
            }
            s.commit(t, cur, 1);
            for j in 0..3 {
                let r = t + (j as f64 + 0.5) * tick / 3.0;
                let d = if cur != prev { s.target(r, cur, prev) } else { None };
                let shown = cur + d.unwrap_or(0);
                if k > 20 && d.is_some() {
                    if let Some(l) = last {
                        assert!(shown >= l, "回退：k={k} j={j} 上一次 {l} 这次 {shown} cur {cur} prev {prev}");
                    }
                    last = Some(shown);
                } else if d.is_none() {
                    last = None;
                }
            }
        }
    }

    #[test]
    fn reverses_and_stops_cleanly() {
        let mut s = Smooth::new();
        s.on = true;
        // 向下匀速 8 步，然后反向
        let mut t = 0.0;
        let mut o = 0i64;
        let mut prev = 0;
        for _ in 0..8 {
            t += 16.7;
            prev = o;
            o += 9;
            s.commit(t, o, 1);
        }
        assert!(s.target(t + 8.0, o, prev).is_some());
        // 反向一步：最后两次变化异号 → 立刻不平滑
        t += 16.7;
        prev = o;
        o -= 9;
        s.commit(t, o, 1);
        assert!(s.target(t + 8.0, o, prev).is_none(), "换向后应立即回真实帧");
        // 停：原点不再变化
        let mut s = Smooth::new();
        s.on = true;
        let (mut o, mut prev, mut t) = (0i64, 0i64, 0.0);
        for _ in 0..8 {
            t += 16.7;
            prev = o;
            o += 9;
            s.commit(t, o, 1);
        }
        assert!(s.target(t + 8.0, o, prev).is_some());
        assert!(s.target(t + 120.0, o, prev).is_none(), "停了应回真实帧");
        // epoch 变化清轨迹
        s.commit(t + 70.0, o, 2);
        assert!(!s.armed(t + 72.0));
    }
}
