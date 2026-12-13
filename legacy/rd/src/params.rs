//! 参数表（50 §6）。B 发布，A 的 l 面板照表画控件。阈值与开关一律进这里，不写死在代码里。
use crate::wire::{Param, Scope};
use std::collections::BTreeMap;

fn p(key: &str, label: &str, group: &str, val: f64, min: f64, max: f64, step: f64) -> Param {
    Param { key: key.into(), label: label.into(), group: group.into(), val, min, max, step, scope: Scope::Global }
}

/// M1 用到的参数（其余参数随对应功能在 M2 起加入）
pub fn defaults() -> Vec<Param> {
    vec![
        p("zstd_level", "zstd 压缩级别", "编码", 3.0, 1.0, 19.0, 1.0),
        p("img_lossy", "图片有损", "图片", 1.0, 0.0, 1.0, 1.0),
        p("img_q", "JPEG 质量", "图片", 70.0, 10.0, 95.0, 1.0),
        p("img_min_colors", "判为照片的最少颜色数", "图片", 400.0, 16.0, 5000.0, 16.0),
        p("img_min_area", "图片最小面积(px²)", "图片", 3600.0, 256.0, 1000000.0, 256.0),
        p("img_defer_ms", "疑似图片等 A11y 确认的上限(ms)", "图片", 1000.0, 0.0, 3000.0, 50.0),
        p("strip_rows", "条带行数", "编码", 64.0, 8.0, 256.0, 8.0),
        p("rect_gap_px", "脏矩形横向切段的最小空列(px)", "编码", 48.0, 1.0, 512.0, 1.0),
        p("motion_copy", "整屏位移补偿（Copy）", "编码", 1.0, 0.0, 1.0, 1.0),
        p("motion_min_rows", "位移补偿最少连续行", "编码", 8.0, 1.0, 256.0, 1.0),
        p("scroll_on", "Scroll 区域与本地滚动", "区域", 1.0, 0.0, 1.0, 1.0),
        p("align_min_rows", "对齐最少支持行", "区域", 8.0, 2.0, 256.0, 1.0),
        p("align_ratio", "对齐支持行比例下限", "区域", 0.6, 0.3, 1.0, 0.05),
        p("veto_rows", "吸顶 / 吸底否决行数", "区域", 24.0, 4.0, 400.0, 1.0),
        p("sb_settle_ms", "滚动停稳多久后写右缘窄带(ms)", "区域", 700.0, 0.0, 5000.0, 50.0),
        p("head_step", "采集头单步上限(区域高的比例)", "区域", 0.75, 0.1, 1.0, 0.05),
        p("motion_edge_px", "位移比对时忽略的右缘列(px，滚动条)", "编码", 32.0, 0.0, 128.0, 1.0),
        p("sb_w", "右缘滚动条窄带宽度(px)", "区域", 0.0, 0.0, 64.0, 1.0),
        p("verify", "附带校验", "调试", 0.0, 0.0, 1.0, 1.0),
        p("blank_ms", "整屏近纯色持续多久才报 BlankFrame(ms)", "调试", 3000.0, 0.0, 30000.0, 100.0),
        p("min_frame_ms", "两次编码最小间隔(ms，帧率上限)", "链路", 16.0, 0.0, 500.0, 1.0),
        p("inflight_tx", "在途未确认 Tx 条数上限", "链路", 3.0, 1.0, 16.0, 1.0),
        p("inflight_kb", "在途未确认字节兜底上限(KB)", "链路", 4096.0, 64.0, 16384.0, 64.0),
        p("detach_keep_s", "断线后保留会话(秒)", "链路", 60.0, 5.0, 3600.0, 5.0),
    ]
}

/// 当前取值（全局覆盖）。M1 只有全局一层；App / 页覆盖随 M2 的页面一起做。
#[derive(Clone, Debug, Default)]
pub struct Params { vals: BTreeMap<String, f64> }

impl Params {
    pub fn new() -> Params { let mut v = BTreeMap::new(); for q in defaults() { v.insert(q.key, q.val); } Params { vals: v } }
    pub fn get(&self, k: &str) -> f64 { *self.vals.get(k).unwrap_or(&0.0) }
    /// 返回是否接受（键存在且值在范围内会被夹到范围）
    pub fn set(&mut self, k: &str, v: f64) -> bool {
        match defaults().into_iter().find(|q| q.key == k) { Some(q) => { self.vals.insert(k.into(), v.clamp(q.min, q.max)); true } None => false }
    }
    pub fn table(&self) -> Vec<Param> { defaults().into_iter().map(|mut q| { q.val = self.get(&q.key); q }).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn set_clamps_and_rejects_unknown() {
        let mut p = Params::new();
        assert!(p.set("img_q", 200.0)); assert_eq!(p.get("img_q"), 95.0);
        assert!(!p.set("nope", 1.0));
        assert_eq!(p.table().iter().find(|q| q.key == "img_q").unwrap().val, 95.0);
    }
}
