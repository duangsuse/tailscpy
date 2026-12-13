use super::{Encoder, Param};

impl Encoder {
    /// 运行时可调参数（调试面板）。`key` 稳定。
    pub fn params(&self) -> Vec<Param> {
        let c = &self.cfg;
        let p = |key, label, group, val: f64, min, max, step| Param { key, label, group, val, min, max, step };
        vec![
            p("pool_mb", "缓存限度 MB（0=不缓存）", "缓存", (c.pool_bytes >> 20) as f64, 0.0, (crate::dec::POOL_HARD_CAP >> 20) as f64, 4.0),
            p("canvas", "滚动画布（0=老办法：滚动开始存整屏）", "缓存", c.canvas as u8 as f64, 0.0, 1.0, 1.0),
            p("canvas_min_rows", "画布命中最短行数", "缓存", c.canvas_min_rows as f64, 1.0, 64.0, 1.0),
            p("page_stable_ms", "页面缓存：稳定 ms（0=关）", "缓存", c.page_stable_ms as f64, 0.0, 1000.0, 10.0),
            p("retain_gap_ms", "老办法：两次滚动间隔 ms", "缓存", c.retain_gap_ms as f64, 0.0, 1000.0, 10.0),
            p("motion", "滚动检测（COPY）", "滚动", c.motion as u8 as f64, 0.0, 1.0, 1.0),
            p("shift_rounds", "多位移：每帧最多几个", "滚动", c.shift_rounds as f64, 1.0, 6.0, 1.0),
            p("min_votes", "位移最低票数", "滚动", c.min_votes as f64, 4.0, 200.0, 1.0),
            p("min_seg", "COPY 最短行数", "滚动", c.min_seg as f64, 2.0, 128.0, 1.0),
            p("edge_copy", "边缘带（滚动条）小矩形 COPY", "滚动", c.edge_copy as u8 as f64, 0.0, 1.0, 1.0),
            p("cell_copy", "列格匹配（行×列格，0=整行）", "滚动", c.cell_copy as u8 as f64, 0.0, 1.0, 1.0),
            p("cell_min_seg", "列格 COPY 最短行数", "滚动", c.cell_min_seg as f64, 2.0, 128.0, 1.0),
            p("block_copy", "残差矩形横向位移 COPY（跑马灯）", "滚动", c.block_copy as u8 as f64, 0.0, 1.0, 1.0),
            p("delta_lit", "字面量增量编码", "编码", c.delta_lit as u8 as f64, 0.0, 1.0, 1.0),
            p("approx_milli", "近似列格 COPY：相同像素千分比（0=关）", "滚动", c.approx_milli as f64, 0.0, 1000.0, 10.0),
            p("cell_vote", "整行投票无果时逐格投票（贵）", "滚动", c.cell_vote as u8 as f64, 0.0, 1.0, 1.0),
            p("lit_try_both", "图片类字面量：两种编码取小", "编码", c.lit_try_both as u8 as f64, 0.0, 1.0, 1.0),
            p("zstd_level", "字面量 zstd 级别", "编码", c.zstd_level as f64, 1.0, 19.0, 1.0),
            p("lossy_q", "有损图片 JPEG 质量（0=关，全无损；会话开始时生效）", "有损", c.lossy_q as f64, 0.0, 95.0, 5.0),
            p("refine_q", "停稳后补发高质量（0=不补）", "有损", c.refine_q as f64, 0.0, 95.0, 5.0),
            p("refine_ms", "静止多久后补发 ms", "有损", c.refine_ms as f64, 50.0, 3000.0, 50.0),
            p("refine_mse", "补发：块均方误差超过才补", "有损", c.refine_mse as f64, 0.0, 400.0, 5.0),
            p("lossy_min_blk", "照片区最少 16×16 块数", "有损", c.lossy_min_blk as f64, 1.0, 64.0, 1.0),
        ]
    }

    /// 设置一项（越界会夹到范围内）。返回 false = 没有这个 key。
    pub(crate) fn set_param(&mut self, key: &str, v: f64) -> bool {
        if key == "jpeg_est" {
            // 调试用，不进参数表
            self.cfg.jpeg_est = v >= 0.5;
            return true;
        }
        let Some(p) = self.params().into_iter().find(|p| p.key == key) else { return false };
        let v = v.clamp(p.min, p.max);
        let c = &mut self.cfg;
        match key {
            "pool_mb" => {
                c.pool_bytes = (v as usize) << 20;
                self.shrink_pool();
            }
            "canvas" => c.canvas = v >= 0.5,
            "canvas_min_rows" => c.canvas_min_rows = v as usize,
            "page_stable_ms" => c.page_stable_ms = v as u64,
            "retain_gap_ms" => c.retain_gap_ms = v as u64,
            "motion" => c.motion = v >= 0.5,
            "shift_rounds" => c.shift_rounds = v as usize,
            "min_votes" => c.min_votes = v as u32,
            "min_seg" => c.min_seg = v as usize,
            "edge_copy" => c.edge_copy = v >= 0.5,
            "cell_copy" => c.cell_copy = v >= 0.5,
            "cell_min_seg" => c.cell_min_seg = v as usize,
            "block_copy" => c.block_copy = v >= 0.5,
            "delta_lit" => c.delta_lit = v >= 0.5,
            "approx_milli" => c.approx_milli = v as u32,
            "cell_vote" => c.cell_vote = v >= 0.5,
            "lit_try_both" => c.lit_try_both = v >= 0.5,
            "lossy_q" => c.lossy_q = v as u8,
            "refine_q" => c.refine_q = v as u8,
            "refine_ms" => c.refine_ms = v as u64,
            "lossy_min_blk" => c.lossy_min_blk = v as usize,
            "refine_mse" => c.refine_mse = v as u32,
            "zstd_level" => {
                c.zstd_level = v as i32;
                self.zs = zstd::bulk::Compressor::new(c.zstd_level).expect("zstd");
            }
            _ => return false,
        }
        true
    }

    /// 池容量调小之后立即按淘汰顺序腾出空间；A 那边的 DROP 随下一帧的操作流发出（`pending_drops`）。
    fn shrink_pool(&mut self) {
        while self.pool.bytes > self.cfg.pool_bytes {
            let Some(v) = self.pool.victim() else { break };
            self.pool.remove(v);
            self.pending_drops.push(v);
        }
    }
}
