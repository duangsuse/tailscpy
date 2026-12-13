use super::{rgb_of, Entry, Encoded, Encoder, FrameStat, layer, lit_jpeg, lit_lossless};

impl Encoder {
    /// S2：把这帧的操作流在镜像上执行（= A 的画面），照片区以外与真值不同的像素补无损字面量，帧哈希换成镜像的。
    pub(super) fn mirror_and_guard(&mut self, mut e: Encoded) -> Encoded {
        let (w, h) = (self.w, self.h);
        let t0 = std::time::Instant::now();
        let fresh = self.mirror.is_none();
        if self.mirror.is_none() {
            if self.frame_jpeg.is_empty() {
                return e;
            }
            // 懒建：到上一帧为止没有任何有损像素 → A == 真值。用（含本帧的）真值历史与池建镜像，再把本帧的 JPEG 贴上
            // （本帧的 JPEG 矩形与别的字面量不重叠，COPY 也搬不到有损像素——之前没有）。
            let hist = self.hist.iter().map(|e| (e.px.clone(), e.o)).collect();
            let pool = self.pool.strips.iter().map(|(&id, s)| (id, s.px.clone())).collect();
            let mut m = crate::Decoder::from_state(w, h, self.cfg.hist.max(2), hist, pool, e.epoch);
            m.patch_top(&self.frame_jpeg).expect("镜像贴 JPEG 失败");
            self.mirror = Some(m);
        } else {
            let cur = &self.hist.back().unwrap().px;
            self.mirror.as_mut().unwrap().apply_mirror(e.epoch, e.origin, &e.ops, cur).expect("镜像解自己的操作流失败");
        }
        e.stat.us_mirror = t0.elapsed().as_micros() as u32;
        let t1 = std::time::Instant::now();
        let m = self.mirror.as_mut().unwrap();
        let cur = &self.hist.back().unwrap().px;
        // 只查本帧镜像被写过的行（外扩 2 块：邻块内容变了，照片区判定可能跟着变）；没写过的像素 A 不变、真值也不变，上一帧查过了
        let rows = if fresh {
            0..h
        } else {
            match m.dirty {
                Some([_, y0, _, y1]) => (y0 as usize).saturating_sub(2 * crate::lossy::BLK)..(y1 as usize + 2 * crate::lossy::BLK).min(h),
                None => 0..0,
            }
        };
        if m.fb()[rows.start * w..rows.end * w] != cur[rows.start * w..rows.end * w] {
            let mut bl = crate::lossy::Blocks::new(cur, w, h);
            let fix = crate::lossy::guard_rects(m.fb(), cur, w, h, &mut bl, rows.clone());
            if !fix.is_empty() {
                let mut ops = Vec::new();
                for r in &fix {
                    lit_lossless(&mut ops, &mut self.rgb, &mut self.zs, cur, w, *r);
                }
                m.patch_top(&ops).expect("镜像补丁失败");
                e.stat.guard_px += fix.iter().map(|r| (r[2] * r[3]) as u64).sum::<u64>();
                e.stat.bytes[layer::LIT_UI as usize] += ops.len() as u32;
                e.stat.probe.guard_bytes = ops.len() as u32;
                e.ops.extend_from_slice(&ops);
                if std::env::var_os("HJ_GUARD_DBG").is_some() {
                    let again = crate::lossy::guard_rects(m.fb(), cur, w, h, &mut bl, 0..h);
                    eprintln!("guard fix {:?} again {:?}", &fix[..fix.len().min(3)], &again[..again.len().min(3)]);
                }
            }
        }
        e.stat.us_guard = t1.elapsed().as_micros() as u32;
        if e.stat.lossy_px > 0 {
            self.refined = false;
        }
        e.hash = m.hash();
        e
    }

    /// S2：画面静止 `refine_ms` 之后调用（session 的空闲定时 / bench 的帧间隔）。有损区还没补发过高质量就补一次：
    /// 镜像与真值不同的区域（都在照片区里，守卫保证）按块对齐的外框发 `refine_q` 的 JPEG。没有要发的返回 None。
    /// 有损区还没补发高质量：静止多久（ms）后该调 `refine`。None = 不用调。
    pub fn refine_due(&self) -> Option<u64> {
        (!self.refined && self.cfg.refine_q > 0 && self.mirror.is_some()).then_some(self.cfg.refine_ms)
    }

    pub(crate) fn refine(&mut self, exact: bool) -> Option<Encoded> {
        if !exact && self.refine_due().is_none() {
            return None;
        }
        self.refined = true;
        let (w, h) = (self.w, self.h);
        let m = self.mirror.as_ref()?;
        let top = self.hist.back().unwrap();
        let cur = &top.px;
        if m.fb() == &cur[..] {
            return None;
        }
        // 不同像素所在的块 → 连通分量外框
        let (bw, bh) = (w.div_ceil(crate::lossy::BLK), h.div_ceil(crate::lossy::BLK));
        // 每块的平方误差和：已经补发过高质量（只是被滚动搬了位置）的块误差小，不再补
        let mut err = vec![0u64; bw * bh];
        let fb = m.fb();
        for y in 0..h {
            let (a, b) = (&fb[y * w..(y + 1) * w], &cur[y * w..(y + 1) * w]);
            if a == b {
                continue;
            }
            for x in 0..w {
                if a[x] != b[x] {
                    if exact {
                        err[(y / crate::lossy::BLK) * bw + x / crate::lossy::BLK] = 1;
                        continue;
                    }
                    let (p, q) = (rgb_of(a[x]), rgb_of(b[x]));
                    let e: i32 = (0..3).map(|k| (p[k] as i32 - q[k] as i32).pow(2)).sum();
                    err[(y / crate::lossy::BLK) * bw + x / crate::lossy::BLK] += e as u64;
                }
            }
        }
        let lim = self.cfg.refine_mse as u64 * 3 * (crate::lossy::BLK * crate::lossy::BLK) as u64;
        let diff: Vec<bool> = err.iter().map(|&e| if exact { e != 0 } else { e > lim }).collect();
        let mut ops = Vec::new();
        let mut stat = FrameStat::default();
        if exact {
            // 不用照片分类或 MSE 门槛；只覆盖仍有误差的块，包括历史引用搬回的旧误差。
            const B: usize = crate::lossy::BLK;
            for [x, y, rw, rh] in crate::lossy::block_runs(&diff, bw, bh) {
                let r = [x * B, y * B, (rw * B).min(w - x * B), (rh * B).min(h - y * B)];
                super::residual::lit_patch(&mut ops, &mut self.rgb, &mut self.zs, cur, w, r, self.cfg.xform);
            }
            stat.bytes[layer::LIT_IMG as usize] = ops.len() as u32;
        } else {
            for r in crate::lossy::block_components(&diff, bw, bh, w, h) {
                lit_jpeg(&mut ops, &mut self.rgb, cur, w, r, self.cfg.refine_q);
                stat.lossy_px += (r[2] * r[3]) as u64;
            }
            stat.bytes[layer::LOSSY as usize] = ops.len() as u32;
        }
        if ops.is_empty() { return None; }
        stat.refine = true;
        let (o, epoch) = (top.o, self.epoch);
        // 真值没变：历史环再压一份同样的画面（A 那边也会多一帧历史），FRAME_REF 的回溯距离两边一致
        let e = Entry { o: top.o, hash: top.hash, px: top.px.clone(), full: top.full.clone(), rows: top.rows.clone(), cells: top.cells.clone() };
        self.hist.push_back(e);
        if self.hist.len() > self.cfg.hist.max(2) {
            self.hist.pop_front();
        }
        let e = Encoded { reset: false, ops, hash: 0, stat, origin: o, epoch };
        let e = self.mirror_and_guard(e);
        self.refined = true;
        Some(e)
    }
}
