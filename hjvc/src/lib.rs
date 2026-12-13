#![cfg_attr(feature = "enc", doc = include_str!("../README.md"))]
//! Independent GUI codec. Decoder-only builds use `Decoder::dec` and `Decoder::set_hint`.

mod api;
pub use api::{DecodeHint, Packet};
#[cfg(feature = "enc")]
pub use api::{Hint, Input};
mod dec;
pub use dec::render_shift;
#[cfg(feature = "enc")]
mod enc;
mod hash;
mod ops;
pub mod tile;
pub mod xform;

pub use dec::Decoder;
#[cfg(feature = "enc")]
pub use enc::{Config, Encoded, Encoder, FrameStat, LongShot, Param, PoolInfo, Snapshot};
pub mod jpeg;
#[cfg(feature = "enc")]
pub mod lossy;
pub use hash::{frame_hash, hash64};
pub use ops::{DecodeError, op};
pub use tile::{Tile, TileMap};

/// 合成层表（调试用）。归属 = 「最后一次写这个像素的操作」。idx 稳定，只增不改。
pub mod layer {
    pub const HIST: u8 = 0;
    pub const COPY: u8 = 1;
    pub const FILL: u8 = 2;
    pub const LIT_UI: u8 = 3;
    pub const LIT_IMG: u8 = 4;
    /// 精灵池（retained）：从池里贴回的整行条带。
    pub const POOL: u8 = 5;
    /// 有损图片（JPEG 字面量，S2）。
    pub const LOSSY: u8 = 6;
    pub const N: usize = 7;
    /// 还没被任何操作写过的像素（会话开始时的黑底）。
    pub const NONE: u8 = 255;
    pub const ALL: u32 = (1 << N) - 1;
    pub const NAMES: [&str; N] = ["history", "scroll-copy", "fill", "literal-ui", "literal-image", "retained", "lossy-image"];

    /// 调试面板里算「精灵」而不是「布局」的层。
    pub fn is_sprite(l: u8) -> bool {
        l == LIT_IMG || l == POOL || l == LOSSY
    }
}

/// 全黑不透明，双方的初始画面。
pub const BLACK: u32 = 0xFF00_0000;

#[inline]
pub fn rgb_of(p: u32) -> [u8; 3] {
    [p as u8, (p >> 8) as u8, (p >> 16) as u8]
}

#[inline]
pub fn pix(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (b as u32) << 16 | (g as u32) << 8 | r as u32
}

/// 字节视图（小端平台，wasm32 与 aarch64 都是）。
pub fn as_bytes(p: &[u32]) -> &[u8] {
    // 安全：u32 → u8 对齐只会放宽，长度 ×4
    unsafe { std::slice::from_raw_parts(p.as_ptr().cast(), p.len() * 4) }
}

pub fn as_bytes_mut(p: &mut [u32]) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(p.as_mut_ptr().cast(), p.len() * 4) }
}
