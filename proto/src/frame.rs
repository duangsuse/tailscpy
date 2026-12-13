//! `frames` 通道的 17 字节封装。内容由独立编码库提供，协议不依赖实现。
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

#[test]
fn frame_prefix_is_stable() {
    let data = frame(42, RESET, 3, -2, &[0x36]);
    assert_eq!(
        data,
        [
            42, 0, 0, 0, 1, 3, 0, 0, 0, 254, 255, 255, 255, 255, 255, 255, 255, 0x36
        ]
    );
    assert_eq!(parse(&data), Some((42, RESET, 3, -2, &data[17..])));
    assert!(parse(&data[..16]).is_none());
}
