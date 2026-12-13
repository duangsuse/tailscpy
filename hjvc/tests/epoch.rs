#![cfg(feature = "enc")]

use hjvc::{Config, Decoder, Encoder, pix};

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
fn frame_ref_restores_epoch_and_pixels() {
    let page_a = page(H + 5);
    let page_b: Vec<Vec<u32>> = (0..H).map(|r| (0..W).map(|x| pix(200 - r as u32 as u8, 30, x as u8)).collect()).collect();
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Config::default() });
    let mut dec = Decoder::new(W, H, 4);
    let mut epoch_a = 0;
    // 页面 A
    let a = flat(&page_a[..H]);
    if let Some(e) = enc.enc(a.clone()).0 {
        epoch_a = e.epoch;
        dec.dec(&e).unwrap();
    }
    // 页面 B（整页换掉 → epoch 变化）
    let b = flat(&page_b);
    let epoch_b = enc.enc(b.clone()).0.map(|e| {
        dec.dec(&e).unwrap();
        e.epoch
    });
    assert_ne!(epoch_b, Some(epoch_a), "换页要换内容空间代号");
    // 回到 A（整帧引用）
    let e = enc.enc(a.clone()).0.expect("回到 A");
    assert!(e.stat.frame_ref, "应该走整帧引用");
    dec.dec(&e).unwrap();
    assert_eq!(dec.fb(), &a[..], "画面要回到 A");
    assert_eq!(dec.epoch(), epoch_a);
}

#[test]
fn resync_starts_a_new_content_space() {
    let p = page(H + SCROLL);
    let mut enc = Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Default::default() });
    let mut dec = Decoder::new(W, H, 4);
    let mut epoch0 = 0;
    for k in 0..=SCROLL {
        let screen = flat(&p[k..k + H]);
        if let Some(e) = enc.enc(screen.clone()).0 {
            epoch0 = e.epoch;
            dec.dec(&e).unwrap();
        }
    }
    assert_eq!(dec.origin(), SCROLL as i64, "内容原点没跟着滚动走");

    // A 端丢了缓冲 → B 端重置镜像并整屏重发
    let screen = flat(&p[SCROLL..SCROLL + H]);
    let e = enc.enc(hjvc::Input::Resync).0.expect("resync 要发一帧");
    assert_ne!(e.epoch, epoch0, "resync 清了内容坐标 → 必须换内容空间代号");
    dec.dec(&e).unwrap();
    assert_eq!(dec.fb(), &screen[..], "resync 之后画面仍然一致（0px）");
    assert_eq!(dec.origin(), 0);
    assert_eq!(dec.epoch(), e.epoch);
}
