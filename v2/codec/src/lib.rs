//! 活镜数据面（布局层）：A 屏帧缓冲镜像上的无损操作流。
//!
//! 操作码沿用 `relay/bench/codec.py`（1 FRAME_REF、2 COPY、4 LIT、6 FILL；5/7/8/9/10 REG、字形、DIM 还没移植）。
//! 精灵池是新做的 retained 版本：3 SPRITE_REF（整行条带的一段）、11 RETAIN、12 DROP，**Python 参考实现没有**，见 `ops.rs`。
//! 与 Python 的两处差别：
//! - FRAME_REF 带的是「回溯距离」（2 = 上上帧）而不是绝对槽号，永远 1 字节；
//! - COPY 读的是「本帧开始时」的画面 = 历史环里的上一帧，所以解码器不需要另存快照，操作顺序也不受限。
//!
//! 不变量同 Python：编码器只发出「已验证等于 cur」的操作。帧缓冲是 `Vec<u32>`，像素 = 0xFF_BB_GG_RR（内存里即 RGBA 字节，alpha 恒 255）。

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

/// 帧消息（`frames` 通道上一条）：`fid u32 小端 | flags u8 | 操作流`。传输层再在前面加通道标签。
pub mod msg {
    /// A 先把帧缓冲和历史清成全黑再执行操作流（Resync::Frame 之后的第一条）。
    pub const RESET: u8 = 1;

    /// 帧消息：`fid u32 小端 | flags u8 | epoch u32 小端 | origin i64 小端 | 操作流`。
    /// `origin` = 本帧屏幕第 0 行在**内容空间**里的行号（可负）；`epoch` = 内容空间代号
    /// （换页时 B 递增，A 据此清掉自己的地图）。两端据此维护同一张 tile 地图：
    /// 滚动 = 原点变化，tile 不动；长截图 = 内容空间本身。
    pub fn frame(fid: u32, flags: u8, epoch: u32, origin: i64, ops: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(ops.len() + 17);
        v.extend_from_slice(&fid.to_le_bytes());
        v.push(flags);
        v.extend_from_slice(&epoch.to_le_bytes());
        v.extend_from_slice(&origin.to_le_bytes());
        v.extend_from_slice(ops);
        v
    }

    pub fn parse(b: &[u8]) -> Option<(u32, u8, u32, i64, &[u8])> {
        let (h, ops) = b.split_at_checked(17)?;
        Some((
            u32::from_le_bytes(h[..4].try_into().ok()?),
            h[4],
            u32::from_le_bytes(h[5..9].try_into().ok()?),
            i64::from_le_bytes(h[9..17].try_into().ok()?),
            ops,
        ))
    }
}
