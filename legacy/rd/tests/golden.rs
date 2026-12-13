//! 黄金字节（任务 10）：每个 Up / Down / Op 变体编一个样例，postcard 字节存进 `tests/golden/wire.txt`。
//! 改变体顺序或字段会让本测试失败——postcard 靠变体序号，发布后只能在末尾追加。
//! 新增变体（只能追加）后：`HJ_BLESS=1 cargo test -p rd --test golden` 重写文件，并确认 diff 里只有新增行。
use rd::wire::*;
use std::fmt::Write as _;

fn hex(b: &[u8]) -> String { b.iter().fold(String::new(), |mut s, x| { let _ = write!(s, "{x:02x}"); s }) }

fn samples() -> Vec<(String, Vec<u8>)> {
    let pt = Pt { region: 1, x: 403, y: -7 };
    let d = Dst { region: 0, x: 1, y: 2, w: 3, h: 4 };
    let rect = Rect { x: 0, y: 10, w: 1080, h: 2640 };
    let param = Param { key: "img_q".into(), label: "JPEG".into(), group: "图片".into(), val: 70.0, min: 10.0, max: 95.0, step: 1.0, scope: Scope::App };
    let region = Region { id: 2, kind: RegionKind::Fixed { anchor: 1, z: 3 }, rect, start_y: -5 };
    let src_c = Src::Canvas { page: 9, region: 1, x: 0, y: 300 };
    let src_s = Src::Sprite { hash: 0xdead_beef, x: 1, y: 2 };
    let ups = vec![
        Up::Hello { ver: VER, token: "tok".into(), cache_id: "cid".into(), cache_rev: 7 },
        Up::Inventory { pages: vec![(1, 2), (3, 4)], sprites: vec![5] },
        Up::Open { pkg: "com.android.settings".into(), geom: Some(Geom { w: 1080, h: 2640, dpi: 420 }) },
        Up::Close,
        Up::Tune { scope: Scope::Page, key: "img_q".into(), val: 50.5 },
        Up::View { page: 1, region: 2, y: -30, vy: 1.5 },
        Up::Tap { page: 1, at: pt },
        Up::LongPress { page: 1, at: pt },
        Up::Touch { page: 1, phase: 1, at: pt, dt: 30 },
        Up::Wheel { page: 1, at: pt, dx: 0.0, dy: -0.6 },
        Up::Back,
        Up::Key { code: 4, down: true, meta: 0x1000 },
        Up::Text { s: "你好".into() },
        Up::ClipSet { s: "c".into() },
        Up::ClipGet,
        Up::Ack { seq: 300 },
        Up::Persisted { page: 1, rev: 2, cache_rev: 3 },
        Up::Forget { page: 1 },
        Up::Resync { page: 1 },
        Up::VerifyFail { page: 1, region: 0, y0: 10, y1: 20 },
        Up::Ping { t: 5 },
        Up::Probe { bytes: 1 << 20 },
    ];
    let ops = vec![
        Op::Fill { dst: d, color: [1, 2, 3, 255] },
        Op::Lit { dst: d, enc: LitEnc::Palette, dict: Some(src_c.clone()), data: vec![9; 3] },
        Op::Image { dst: d, sprite: Some(7), q: 70, mask: vec![1], data: vec![0xff, 0xd8] },
        Op::SpriteDef { hash: 7, w: 8, h: 9, enc: LitEnc::Residual, data: vec![1] },
        Op::SpriteDrop { hash: 7 },
        Op::Copy { src: src_s.clone(), dst: d },
        Op::Overlay { id: 3, dst: d, ops: vec![Op::Fill { dst: d, color: [0; 4] }] },
        Op::OverlayDrop { id: 3 },
        Op::Commit { id: 3 },
        Op::Clear { region: 1 },
        Op::Known { region: 1, y_min: -100, y_max: 5000, at_top: true, at_bottom: false, total_h: Some(9000) },
        Op::Verify { region: 0, y0: 0, y1: 2640, fold: 0x0123_4567_89ab_cdef },
        Op::Lit { dst: d, enc: LitEnc::Raw, dict: None, data: vec![] },
    ];
    let downs = vec![
        Down::Welcome { ver: VER, cache: CacheMode::NeedInventory, apps: vec![AppInfo { pkg: "p".into(), name: "设置".into(), icon: Some(vec![1, 2]) }], params: vec![param.clone()] },
        Down::Purge { pages: vec![1, 2] },
        Down::Opened { pkg: "p".into(), geom: Geom { w: 1, h: 2, dpi: 3 } },
        Down::Focus { editable: true },
        Down::Clip { s: "c".into() },
        Down::Stats(Stats { layers: vec![("bg".into(), 10)], saved: vec![("copy".into(), 20)], extra: vec![("fps".into(), 5.0)] }),
        Down::Params { params: vec![param] },
        Down::Fault { code: FaultCode::BlankFrame, msg: "x".into() },
        Down::Replaced,
        Down::Page { seq: 1, id: 2, op: PageOp::Push, temp: true, modal: Some(Modal { rect, dim: [0, 0, 0, 128] }), at_root: false, regions: vec![region.clone(), Region { id: 3, kind: RegionKind::Scroll, rect, start_y: 0 }, Region { id: 4, kind: RegionKind::Video, rect, start_y: 0 }] },
        Down::Regions { seq: 2, page: 2, regions: vec![region] },
        Down::Tx { seq: 3, page: 2, rev: 1, ops: ops.clone() },
        Down::PageReset { seq: 4, page: 2 },
        Down::Pong { t: 1 },
    ];
    let mut out = vec![];
    for m in &ups { out.push((format!("Up::{}", to_json(m).split(['"', ':', '{']).find(|s| !s.is_empty()).unwrap()), to_postcard(m))) }
    for m in &downs { out.push((format!("Down::{}", to_json(m).split(['"', ':', '{']).find(|s| !s.is_empty()).unwrap()), to_postcard(m))) }
    for (i, m) in ops.iter().enumerate() { out.push((format!("Op#{i}::{}", m.kind()), to_postcard(m))) }
    out.push(("Frame(Up::Back)".into(), frame(&Up::Back)));
    out
}

#[test]
fn golden_bytes() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/wire.txt");
    let got: String = samples().iter().map(|(n, b)| format!("{n} {}\n", hex(b))).collect();
    if std::env::var("HJ_BLESS").is_ok() {
        std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
        std::fs::write(path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(path).expect("缺 tests/golden/wire.txt：HJ_BLESS=1 生成");
    for (g, w) in got.lines().zip(want.lines()) { assert_eq!(g, w, "线格式变了（变体只能在末尾追加）") }
    assert!(got.lines().count() >= want.lines().count(), "少了变体样例");
}

#[test]
fn every_sample_roundtrips() {
    // 样例本身也做 postcard 往返（防止黄金文件记下的是解不回来的字节）
    for (n, b) in samples() {
        if n.starts_with("Up::") { assert!(from_postcard::<Up>(&b).is_ok(), "{n}") }
        if n.starts_with("Down::") { assert!(from_postcard::<Down>(&b).is_ok(), "{n}") }
        if n.starts_with("Op#") { assert!(from_postcard::<Op>(&b).is_ok(), "{n}") }
    }
}
