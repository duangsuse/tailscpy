//! 分 App 的编码参数预设（host 的编码线程与 bench 共用，保证评测与生产同一份配置）。
//!
//! 语料（786 帧，Rust 实现）的下行字节 / 设备 PNG：
//! 照片图形重：calendar 64%、qpython 46%、settings 37%、sai 37%；
//! 文字列表重：aggregator_news 30%、bible 26%、calculator 15%；libchecker/activitylauncher/audioconnect 12%。
//!
//! - 照片图形重：压缩本来就吃亏（zstd 对照片弱），**优先速度**（zstd 级别 1），池别占太多内存；
//! - 文字列表重：文字压得动，**级别调高换字节**（5），滚动条带多留一点（池 64MB）。

use hj_codec::{Config, Encoder};

pub const PRESETS: &[(&str, &[(&str, f64)])] = &[
    ("com.google.android.calendar", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.sirma.mobile.bible.android", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.aefyr.sai", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.android.settings", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("org.qpython.qpy", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.absinthe.libchecker", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("de.szalkowski.activitylauncher", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.azefsw.audioconnect", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.and96.aggregator_news", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.miui.calculator", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
];

/// 该包的预设参数（没有 = 空）。
pub fn preset_for(pkg: &str) -> Vec<(String, f64)> {
    PRESETS.iter().find(|(p, _)| *p == pkg).map(|(_, kv)| kv.iter().map(|(k, v)| (k.to_string(), *v)).collect()).unwrap_or_default()
}

/// 编码器的会话级默认配置（生产与评测同一处）。`xform` = 客户端支持图片类字面量的可逆变换，`delta` = 客户端支持增量字面量。
pub fn base_config(hist: usize, zstd_level: i32, xform: bool, delta: bool) -> Config {
    Config { hist, zstd_level, xform, delta_lit: delta, ..Default::default() }
}

/// 套上 App 预设（评测用；host 的编码线程走 `Tune`，顺序：预设 → 全局覆盖 → 分 App 覆盖）。
pub fn apply_preset(enc: &mut Encoder, pkg: &str) {
    for (k, v) in preset_for(pkg) {
        enc.set_param(&k, v);
    }
}
