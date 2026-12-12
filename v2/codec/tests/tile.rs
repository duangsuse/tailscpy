//! tile 地图（内容空间）的测试：滚动后长截图必须等于原始内容。
//!
//! 这是 mm1 的核心验收点：**长截图 = tile 地图的内部状态**，而不是"事后按行拼"。

use hj_codec::{Config, Decoder, Encoder, pix};

const W: usize = 120;
const H: usize = 200;
const SCROLL: usize = 60;

/// 造一页内容：每行有自己的花纹（保证不是"平凡行"，滚动检测才会投票）。
fn page(rows: usize) -> Vec<Vec<u32>> {
    (0..rows)
        .map(|r| {
            (0..W)
                .map(|x| {
                    let k = (x / 3 + r * 5) % 7;
                    let v = 40 + ((k * 37 + r * 11) % 200) as u32;
                    0xFF00_0000 | v << 16 | ((v / 2) << 8) | (v / 3)
                })
                .collect()
        })
        .collect()
}

fn flat(rows: &[Vec<u32>]) -> Vec<u32> {
    rows.iter().flatten().copied().collect()
}

#[test]
fn long_shot_after_scrolling_equals_the_original_page() {
    let p = page(H + SCROLL);
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Default::default() });
    let mut dec = Decoder::new(W, H, 4);

    for k in 0..=SCROLL {
        let screen = flat(&p[k..k + H]);
        let (e, _) = enc.encode(screen.clone());
        let Some(e) = e else { continue };
        // 帧带内容原点：A 端据此维护同一张 tile 地图
        dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
        if std::env::var("HJ_TRACE").is_ok() {
            eprintln!("k={k} epoch={} origin={} extent={:?} len={}", e.epoch, e.origin, dec.tile_map().extent(), dec.tile_map().len());
        }
        assert_eq!(dec.fb(), &screen[..], "第 {k} 帧不是 0px");
    }

    // 内容坐标：屏幕第 0 行 = 内容第 SCROLL 行（往下滚了 SCROLL 行）
    assert_eq!(dec.origin(), SCROLL as i64, "内容原点没跟着滚动走");

    // 长截图 = 内容空间：应该正好是原始页面
    let (shot, lo, hi) = dec.long_shot().expect("长截图");
    assert_eq!(lo, 0, "内容空间起点不对");
    assert_eq!(hi, (H + SCROLL - 1) as i64, "内容空间终点不对");
    assert_eq!(shot, flat(&p[..H + SCROLL]), "长截图与原始内容不一致");
}

#[test]
fn tile_map_records_strips_for_scrolled_content() {
    let p = page(H + SCROLL);
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Config::default() });
    let mut dec = Decoder::new(W, H, 4);
    for k in 0..=SCROLL {
        let screen = flat(&p[k..k + H]);
        let (e, _) = enc.encode(screen.clone());
        let Some(e) = e else { continue };
        dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
        if std::env::var("HJ_TRACE").is_ok() {
            eprintln!("k={k} epoch={} origin={} extent={:?} len={}", e.epoch, e.origin, dec.tile_map().extent(), dec.tile_map().len());
        }
    }
    let map = dec.tile_map();
    assert!(map.len() >= H, "tile 地图行数太少：{}", map.len());
    // 滚过的内容应当有"条带"引用（不是每行都是字面量快照）
    let strips = map.summary().iter().filter(|(_, _, id)| *id != u64::MAX).count();
    assert!(strips > 0, "tile 地图里没有条带引用（全是字面量快照 = 没省缓存）");
}

/// 内存上限：字面量行太多时要丢远处的（不能"塞不进去就不收"，否则近处也丢）。
#[test]
fn tile_map_evicts_far_rows_when_full() {
    let w = 64;
    // 上限很小（几行），塞几百行 → 应该只留下靠近 near 的
    let cap_rows = 8;
    let mut map = hj_codec::TileMap::new(w);
    map.set_cap_bytes(cap_rows * w * 4);
    for i in 0..200i64 {
        let row: Vec<u32> = vec![i as u32; w];
        map.set_literal(i, &row, 199);
    }
    assert!(map.len() <= cap_rows * 2, "字面量行没被回收：{}", map.len());
    // 最近的行还在
    assert!(map.get(199).is_some(), "最近的行不该被丢");
    assert!(map.get(0).is_none(), "最远的行应该被丢");
}

/// 长截图的**视口部分**必须等于实时画面（地图可能有空洞/旧值，视口以画面为准）。
#[test]
fn long_shot_viewport_matches_live_screen() {
    // 滚得比视口还远（内容空间比视口长一倍多）——
    // 这时视口在长截图里的行号会超过视口高度，"视口那几行取实时画面"就容易写错。
    let scroll = H + 60;
    let p = page(H + scroll);
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Default::default() });
    let mut dec = Decoder::new(W, H, 4);
    let mut last = vec![0u32; W * H];
    for k in 0..=scroll {
        let screen = flat(&p[k..k + H]);
        let (e, _) = enc.encode(screen.clone());
        let Some(e) = e else { continue };
        dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
        last = screen;
    }
    let (shot, lo, hi) = dec.long_shot().expect("长截图");
    let origin = dec.origin();
    assert_eq!(hi, origin + H as i64 - 1, "内容空间末尾就是视口末尾");
    // 视口的每一行都应该在长截图里，且与实时画面一致
    for s in 0..H {
        let i = (origin + s as i64 - lo) as usize;
        assert_eq!(&shot[i * W..(i + 1) * W], &last[s * W..(s + 1) * W], "视口第 {s} 行不一致");
    }
    // 也就是：长截图的**最后 H 行**必须逐像素等于实时画面
    let rows = shot.len() / W;
    assert_eq!(&shot[(rows - H) * W..], &last[..], "长截图的最后 {H} 行必须等于实时画面");
}

/// 回到换页之前的画面（FRAME_REF）：内容空间代号要一起还原，地图要清（否则两套坐标系混排）。
#[test]
fn frame_ref_restores_epoch_and_clears_map() {
    let page_a = page(H + 5);
    let page_b: Vec<Vec<u32>> = (0..H).map(|r| (0..W).map(|x| pix(200 - r as u32 as u8, 30, x as u8)).collect()).collect();
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Config::default() });
    let mut dec = Decoder::new(W, H, 4);
    let mut epoch_a = 0;
    // 页面 A
    let a = flat(&page_a[..H]);
    if let Some(e) = enc.encode(a.clone()).0 {
        epoch_a = e.epoch;
        dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
    }
    assert!(!dec.tile_map().is_empty(), "A 的内容要进地图");
    // 页面 B（整页换掉 → epoch 变化）
    let b = flat(&page_b);
    let epoch_b = enc.encode(b.clone()).0.map(|e| {
        dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
        e.epoch
    });
    assert_ne!(epoch_b, Some(epoch_a), "换页要换内容空间代号");
    // 回到 A（整帧引用）
    let e = enc.encode(a.clone()).0.expect("回到 A");
    assert!(e.stat.frame_ref, "应该走整帧引用");
    dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
    assert_eq!(dec.fb(), &a[..], "画面要回到 A");
    assert_eq!(dec.tile_map().len(), 0, "回到旧页面 → 地图要清空");
}

/// A 端丢了帧缓冲 → B 端 resync：内容坐标清零 = 换了一个内容空间，
/// 所以 epoch 要变，A 端地图要跟着清空（否则新旧坐标系混排，长截图错位）。
///
/// 这里钉的是**解码端**的结果：resync 之后地图里只剩当前这一屏，
/// 滚出去的旧内容不许还挂在地图上。
#[test]
fn resync_starts_a_new_content_space() {
    let p = page(H + SCROLL);
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Default::default() });
    let mut dec = Decoder::new(W, H, 4);
    let mut epoch0 = 0;
    // 滚一段：内容原点变成 SCROLL，地图里攒下了滚出去的历史
    for k in 0..=SCROLL {
        let screen = flat(&p[k..k + H]);
        if let Some(e) = enc.encode(screen.clone()).0 {
            epoch0 = e.epoch;
            dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
        }
    }
    assert_eq!(dec.origin(), SCROLL as i64, "内容原点没跟着滚动走");
    let (lo, hi) = dec.tile_map().extent().expect("地图要有内容行");
    assert_eq!(lo, 0, "地图应该含滚出去的历史");
    assert!(hi >= (H + SCROLL - 1) as i64, "地图应该含滚出去的历史");

    // A 端丢了缓冲 → B 端重置镜像并整屏重发
    let screen = flat(&p[SCROLL..SCROLL + H]);
    let e = enc.resync().expect("resync 要发一帧");
    assert_ne!(e.epoch, epoch0, "resync 清了内容坐标 → 必须换内容空间代号");
    dec.apply_at(e.epoch, e.origin, &e.ops).unwrap();
    assert_eq!(dec.fb(), &screen[..], "resync 之后画面仍然一致（0px）");
    // 新内容空间：地图里只剩当前这一屏（旧的滚动历史没了）
    let (lo, hi) = dec.tile_map().extent().expect("地图要有内容行");
    assert_eq!(lo, 0, "新内容空间从 0 开始");
    assert_eq!(hi, (H - 1) as i64, "新内容空间只含当前这一屏");
}
