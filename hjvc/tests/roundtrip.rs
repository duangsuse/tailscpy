#![cfg(feature = "enc")]
//! 往返：编码器输出的操作流经解码器后必须与原画面逐像素相同。

use hjvc::{Config, Decoder, Encoder, op, pix};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

const W: usize = 360;
const H: usize = 640;

/// 一页很高的「列表」：每行 = 底色 + 一段由行号决定的伪随机「文字」，行号相同则像素相同。
fn page_row(r: usize, out: &mut [u32]) {
    let mut g = Rng(r as u64 * 7919 + 1);
    out.fill(pix(250, 250, 250));
    if r % 24 < 14 {
        let n = 40 + g.below(200);
        for x in 16..16 + n {
            if g.below(3) != 0 {
                let v = 30 + g.below(120) as u8;
                out[x] = pix(v, v, v);
            }
        }
    }
}

/// 固定页眉 + 从 off 开始的列表 + 右侧滚动条（随 off 变）。
fn screen(off: usize) -> Vec<u32> {
    let mut f = vec![0u32; W * H];
    for y in 0..H {
        let row = &mut f[y * W..(y + 1) * W];
        if y < 56 {
            row.fill(pix(30, 90, 200));
            row[20..120].fill(pix(255, 255, 255));
        } else {
            page_row(off + y, row);
            let bar = 56 + (off / 3) % (H - 120);
            if y >= bar && y < bar + 60 {
                row[W - 6..].fill(pix(120, 120, 120));
            }
        }
    }
    f
}

fn rt(enc: &mut Encoder, dec: &mut Decoder, f: Vec<u32>) -> Option<hjvc::Encoded> {
    let want = f.clone();
    let (e, _) = enc.enc(f);
    match &e {
        None => {
            dec.dec(hjvc::Packet { ops: &[], ..Default::default() }).unwrap();
            assert!(dec.fb() == &want[..], "无变化但画面不同");
        }
        Some(e) => {
            dec.dec(e).unwrap();
            assert!(dec.fb() == &want[..], "解码后与原画面不同");
            assert_eq!(dec.hash(), e.hash);
        }
    }
    e
}

fn pair() -> (Encoder, Decoder) {
    (Encoder::new(W, H, Config::default()), Decoder::new(W, H, 4))
}

#[test]
fn first_frame_and_static() {
    let (mut e, mut d) = pair();
    let o = rt(&mut e, &mut d, screen(0)).expect("首帧要发");
    assert!(o.ops.len() < W * H * 3 / 4, "首帧 {} 字节", o.ops.len());
    assert!(rt(&mut e, &mut d, screen(0)).is_none());
}

#[test]
fn solid_frame_is_one_fill() {
    let (mut e, mut d) = pair();
    let o = rt(&mut e, &mut d, vec![pix(1, 2, 3); W * H]).unwrap();
    assert_eq!(o.stat.fills, 1);
    assert!(o.ops.len() < 16);
}

#[test]
fn scroll_uses_copy() {
    let (mut e, mut d) = pair();
    rt(&mut e, &mut d, screen(1000)).unwrap();
    let mut off = 1000;
    for step in [40, 40, 40, 37, 91] {
        off += step;
        let o = rt(&mut e, &mut d, screen(off)).unwrap();
        assert!((1..=3).contains(&o.stat.copies), "off={off} 没用 COPY: {:?}", o.stat);
        assert_eq!(o.stat.shift, -(step as i32));
        // 只有新露出的 step 行 + 滚动条，远小于整屏
        assert!(o.ops.len() < 200 * step + 4000, "off={off} {} 字节 {:?}", o.ops.len(), o.stat);
    }
    // 向上滚回去
    let o = rt(&mut e, &mut d, screen(off - 60)).unwrap();
    assert_eq!(o.stat.shift, 60);
}

#[test]
fn history_ref() {
    let (mut e, mut d) = pair();
    let a = screen(500);
    let mut b = a.clone();
    b[300 * W..400 * W].fill(pix(0, 0, 0)); // 「对话框」
    rt(&mut e, &mut d, a.clone()).unwrap();
    rt(&mut e, &mut d, b.clone()).unwrap();
    let o = rt(&mut e, &mut d, a.clone()).unwrap();
    assert!(o.stat.frame_ref && o.ops.len() == 2, "{:?}", o.stat);
    let o = rt(&mut e, &mut d, b).unwrap();
    assert!(o.stat.frame_ref);
}

#[test]
fn random_edits() {
    let (mut e, mut d) = pair();
    let mut g = Rng(42);
    let mut f = screen(0);
    rt(&mut e, &mut d, f.clone()).unwrap();
    for i in 0..60 {
        match g.below(4) {
            0 => {
                let (x, y, w, h) = (g.below(W - 1), g.below(H - 1), 1 + g.below(120), 1 + g.below(120));
                let c = pix(g.next() as u8, g.next() as u8, g.next() as u8);
                for r in y..(y + h).min(H) {
                    f[r * W + x..r * W + (x + w).min(W)].fill(c);
                }
            }
            1 => {
                for _ in 0..50 {
                    let p = g.below(W * H);
                    f[p] = pix(g.next() as u8, g.next() as u8, g.next() as u8);
                }
            }
            2 => f = screen(g.below(3000)),
            _ => {
                // 整屏平移 k 行，空出的行补色
                let k = 1 + g.below(80);
                f.copy_within(k * W.., 0);
                let n = f.len();
                f[n - k * W..].fill(pix(200, 200, 255));
            }
        }
        rt(&mut e, &mut d, f.clone());
        let _ = i;
    }
}

#[test]
fn resync_restarts_from_black() {
    let (mut e, mut d) = pair();
    rt(&mut e, &mut d, screen(10)).unwrap();
    e.set_hint(hjvc::Hint::Reset);
    d.set_hint(hjvc::DecodeHint::Reset);
    rt(&mut e, &mut d, screen(10)).unwrap();
}

#[test]
fn garbage_never_panics() {
    let mut g = Rng(7);
    let mut d = Decoder::new(64, 64, 4);
    for _ in 0..20000 {
        let n = 1 + g.below(40);
        let mut b: Vec<u8> = (0..n).map(|_| g.next() as u8).collect();
        b[0] = [op::COPY, op::LIT, op::FILL, op::FRAME_REF, 9, op::SPRITE_REF, op::RETAIN, op::DROP][g.below(8)];
        let _ = d.dec(hjvc::Packet { ops: &b, ..Default::default() });
    }
}

#[test]
fn decode_error_leaves_picture_unchanged() {
    let mut d = Decoder::new(W, H, 4);
    let before = d.fb().to_vec();
    assert!(d.dec(hjvc::Packet { ops: &[op::FRAME_REF, 3], ..Default::default() }).is_err());
    assert!(d.dec(hjvc::Packet { ops: &[op::FILL, 0, 0, 10, 10, 1, 2], ..Default::default() }).is_err()); // 缺字节
    assert!(d.dec(hjvc::Packet { ops: &[op::COPY, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x0f, 1], ..Default::default() }).is_err());
    assert!(d.fb() == &before[..]);
}

// ───────────── 合成层 ─────────────

use hjvc::layer;

#[test]
fn owner_map_accounts_every_pixel() {
    let (mut e, mut d) = pair();
    rt(&mut e, &mut d, screen(1000)).unwrap();
    let s = e.snapshot();
    assert!(s.px == screen(1000));
    assert_eq!(s.counts().iter().sum::<u64>() as usize, W * H);
    assert!(s.counts()[layer::LIT_UI as usize] > 0);
    // 滚动之后：搬过去的像素归 scroll-copy，新露出的归字面量
    let o = rt(&mut e, &mut d, screen(1040)).unwrap();
    assert!(o.stat.copies >= 1);
    let c = e.snapshot().counts();
    assert!(c[layer::COPY as usize] as usize > W * H / 2, "{c:?}");
    assert_eq!(c.iter().sum::<u64>() as usize, W * H);
    // 区域列表覆盖这一层的全部像素，且不重叠
    let s = e.snapshot();
    let r = s.rects_of(layer::COPY);
    assert_eq!(r.iter().map(|r| r[2] * r[3]).sum::<usize>() as u64, s.counts()[layer::COPY as usize]);
    // 层图像：只有该层像素不透明
    let img = s.layer_rgba(layer::COPY);
    assert_eq!(img.chunks(4).filter(|p| p[3] == 255).count() as u64, s.counts()[layer::COPY as usize]);
    // FRAME_REF 之后整屏归 history
    rt(&mut e, &mut d, screen(1000)).unwrap();
    rt(&mut e, &mut d, screen(1040)).unwrap();
    let o = rt(&mut e, &mut d, screen(1000));
    if o.is_some_and(|o| o.stat.frame_ref) {
        assert_eq!(e.snapshot().counts()[layer::HIST as usize] as usize, W * H);
    }
}

#[test]
fn image_like_goes_to_image_layer() {
    let (mut e, mut d) = pair();
    // 渐变 + 噪声的「照片」
    let mut g = Rng(5);
    let f: Vec<u32> = (0..W * H).map(|i| if (i / W) > 100 && (i / W) < 300 { pix(g.next() as u8, g.next() as u8, g.next() as u8) } else { pix(240, 240, 240) }).collect();
    rt(&mut e, &mut d, f).unwrap();
    let c = e.snapshot().counts();
    assert!(c[layer::LIT_IMG as usize] as usize >= W * 150, "{c:?}");
}

// ───────────── 精灵池（retained）─────────────

/// 一次「滚动」：从 from 到 to 每步 step 行，时钟每步 +16ms；返回各帧的操作流长度之和与贴池行数。
fn scroll_burst(e: &mut Encoder, d: &mut Decoder, t: &mut u64, from: usize, to: usize, step: usize) -> (usize, u32, u32) {
    let (mut bytes, mut pool_rows, mut retained) = (0, 0, 0);
    let mut off = from;
    while off != to {
        off = if to > from { (off + step).min(to) } else { off.saturating_sub(step).max(to) };
        *t += 16;
        e.set_hint(hjvc::Hint::TimeMs(*t));
        if let Some(o) = rt(e, d, screen(off)) {
            bytes += o.ops.len();
            pool_rows += o.stat.pool_rows;
            retained += o.stat.pool_retained;
        }
    }
    (bytes, pool_rows, retained)
}

/// 下 400 行、停一会、再上 400 行：回程新露出的行都在「滚动前」登记的整屏里。
fn down_then_up(cfg: Config) -> ((usize, u32, u32), (usize, u32, u32)) {
    let mut e = Encoder::new(W, H, cfg);
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    t += 1000;
    let down = scroll_burst(&mut e, &mut d, &mut t, 1000, 1400, 40);
    t += 1000;
    let up = scroll_burst(&mut e, &mut d, &mut t, 1400, 1000, 40);
    (down, up)
}

#[test]
fn pool_serves_scroll_back() {
    let (down, up) = down_then_up(Config::default());
    let (_, up0) = down_then_up(Config { pool_bytes: 0, ..Config::default() });
    assert!(down.2 >= 1, "滚动开始时要登记整屏: {down:?}");
    assert!(up.1 > 0, "回程要贴池: {up:?}");
    assert!(up.0 * 3 < up0.0, "回程字节应显著少于没有池：{} vs {}", up.0, up0.0);
    assert_eq!(up0.1, 0);
}

#[test]
fn pool_off_sends_nothing() {
    // 精灵池关掉（pool_bytes = 0）：滚动不登记也不贴回
    let mut e = Encoder::new(W, H, Config { pool_bytes: 0, ..Config::default() });
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    t += 1000;
    let a = scroll_burst(&mut e, &mut d, &mut t, 1000, 1400, 40);
    t += 1000;
    let b = scroll_burst(&mut e, &mut d, &mut t, 1400, 1000, 40);
    assert_eq!((a.1, a.2, b.1, b.2), (0, 0, 0, 0));
    assert_eq!(e.pool_info(), (0, 0));
}

#[test]
fn pool_eviction_keeps_decoder_in_sync() {
    // 池只放得下两屏：反复滚动会不断登记并淘汰，A 的池必须跟着（贴到已删的条带会报错，rt 里 unwrap 会炸）
    let cfg = Config { pool_bytes: W * H * 4 * 2 + 1, ..Config::default() };
    let mut e = Encoder::new(W, H, cfg);
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    let mut off = 1000;
    let mut retained = 0;
    for _ in 0..8 {
        t += 1000;
        retained += scroll_burst(&mut e, &mut d, &mut t, off, off + 250, 30).2;
        off += 250;
    }
    // 回头：刚登记的最近几屏还在池里，更早的已被淘汰（A 的池必须同步，否则贴到已删的条带会让 rt 里的 unwrap 炸）
    t += 1000;
    let back = scroll_burst(&mut e, &mut d, &mut t, off, off - 250, 30);
    assert!(back.1 > 0, "回头应能贴池: {back:?}");
    assert!(retained >= 6, "{retained}");
    let (_, bytes) = e.pool_info();
    assert!(bytes <= W * H * 4 * 2 + 1, "{bytes} 字节");
}

#[test]
fn pool_cleared_by_resync() {
    let mut e = Encoder::new(W, H, Config::default());
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    t += 1000;
    scroll_burst(&mut e, &mut d, &mut t, 1000, 1200, 40);
    assert!(e.pool_info().0 > 0);
    // A 丢了帧缓冲：B 重发整屏，A 先 reset；之后池是空的，继续滚动要照常 0px
    let o = e.enc(hjvc::Input::Resync).0.expect("整屏");
    assert!(o.reset);
    d.dec(&o).unwrap();
    assert!(d.fb() == &e.snapshot().px[..]);
    assert_eq!(e.pool_info(), (0, 0));
    t += 1000;
    scroll_burst(&mut e, &mut d, &mut t, 1200, 1000, 40);
    scroll_burst(&mut e, &mut d, &mut t, 1000, 1300, 40);
}

#[test]
fn sprite_ref_to_missing_strip_is_an_error() {
    let mut d = Decoder::new(W, H, 4);
    let mut ops = vec![op::SPRITE_REF];
    ops.extend_from_slice(&7u64.to_le_bytes());
    ops.extend_from_slice(&[0, 20, 0]);
    assert_eq!(d.dec(hjvc::Packet { ops: &ops, ..Default::default() }), Err(hjvc::DecodeError::NoSprite(7)));
    assert!(d.fb().iter().all(|&p| p == hjvc::BLACK));
}

#[test]
fn decoder_trace_lists_op_rects() {
    let (mut e, mut d) = pair();
    d.set_hint(hjvc::DecodeHint::Trace(true));
    rt(&mut e, &mut d, screen(1000)).unwrap();
    assert!(!d.ops_trace().is_empty() && d.ops_trace().iter().all(|r| r[0] != 1));
    rt(&mut e, &mut d, screen(1040)).unwrap();
    let t = d.ops_trace();
    assert!(t.iter().any(|r| r[0] == hjvc::layer::COPY as u32 && r[3] as usize >= W - 80), "滚动帧要有（几乎）整行宽的 COPY 矩形（列格版：右缘滚动条那一格可能单独处理）: {t:?}");
    assert!(t.iter().all(|r| (r[1] + r[3]) as usize <= W && (r[2] + r[4]) as usize <= H));
    assert!(rt(&mut e, &mut d, screen(1040)).is_none());
    d.dec(hjvc::Packet { ops: &[], ..Default::default() }).unwrap();
    assert!(d.ops_trace().is_empty(), "无变化的帧没有操作");
    d.set_hint(hjvc::DecodeHint::Trace(false));
    rt(&mut e, &mut d, screen(1080)).unwrap();
    assert!(d.ops_trace().is_empty());
}

// ───────────── 返回栈：整页换掉时登记上一页，返回时整屏命中池 ─────────────

/// 与 `screen(0)` 完全不同的一页（≥ 一半的行不同，且不是平移）。
fn page(n: usize) -> Vec<u32> {
    screen(n * 5000)
}

/// 在 `f` 上画一个小块（页内的细小变化：焦点、光标……）。
fn blink(mut f: Vec<u32>, k: usize) -> Vec<u32> {
    for y in 100..130 {
        f[y * W + 40 + k * 8..y * W + 48 + k * 8].fill(pix(200, 40, 40));
    }
    f
}

/// 进入页面 B、在 B 里变几次（把 A 挤出历史环）、再返回 A；返回 (返回那一帧的操作流字节, 其中贴池行数)。
fn go_and_back(cfg: Config) -> (usize, u32) {
    let (mut e, mut d) = (Encoder::new(W, H, cfg), Decoder::new(W, H, 4));
    e.set_hint(hjvc::Hint::TimeMs(0));
    rt(&mut e, &mut d, page(0));
    e.set_hint(hjvc::Hint::TimeMs(500));
    rt(&mut e, &mut d, page(1));
    for k in 0..6 {
        e.set_hint(hjvc::Hint::TimeMs(600 + 50 * k as u64));
        rt(&mut e, &mut d, blink(page(1), k));
    }
    e.set_hint(hjvc::Hint::TimeMs(1500));
    let back = rt(&mut e, &mut d, page(0)).expect("返回应当有帧");
    (back.ops.len(), back.stat.pool_rows)
}

#[test]
fn back_to_older_page_hits_pool() {
    let (with, rows) = go_and_back(Config::default());
    let (without, rows0) = go_and_back(Config { page_stable_ms: 0, ..Default::default() });
    assert_eq!(rows0, 0);
    assert!(without > 2000, "没有整页登记时返回要重发整页，实际 {without} 字节");
    // 页眉和空白行两页相同，不算脏行，所以贴池行数小于 H
    assert!(rows as usize >= H * 3 / 4, "返回应整屏贴池，实际贴了 {rows} 行");
    assert!(with < 400, "整屏命中池后只剩几个操作，实际 {with} 字节（关掉时 {without}）");
}

#[test]
fn churning_content_does_not_flood_pool() {
    // 视频/动画：每 30ms 整屏换一个新画面，没有一页稳定过 page_stable_ms
    let (mut e, mut d) = pair();
    for i in 0..20 {
        e.set_hint(hjvc::Hint::TimeMs(i * 30));
        rt(&mut e, &mut d, page(i as usize + 1));
    }
    assert_eq!(e.pool_info().0, 0, "每帧都在整屏变的内容不该登记进池");
}

#[test]
fn page_change_with_scroll_is_not_a_page_change() {
    // 滚动里 ≥ 一半的行也会变，但那是滚动（COPY），走滚动自己的登记，不该每帧都登记整页
    let (mut e, mut d) = pair();
    let mut t = 0;
    e.set_hint(hjvc::Hint::TimeMs(t));
    rt(&mut e, &mut d, screen(0));
    for step in 1..=12 {
        t += 40;
        e.set_hint(hjvc::Hint::TimeMs(t));
        rt(&mut e, &mut d, screen(step * 40));
    }
    // 画布只登记滚动区域里的行（内容坐标上每行最多一份），不会每帧把整页存一遍
    let bytes = e.pool_info().1;
    assert!(bytes <= H * W * 4 + 12 * 40 * W * 4, "一次连续滚动只该登记滚动内容本身，实际 {bytes} 字节");
    let mut old = Encoder::new(W, H, Config { canvas: false, ..Config::default() });
    let mut d2 = Decoder::new(W, H, 4);
    old.set_hint(hjvc::Hint::TimeMs(0));
    rt(&mut old, &mut d2, screen(0));
    for step in 1..=12 {
        old.set_hint(hjvc::Hint::TimeMs(step as u64 * 40));
        rt(&mut old, &mut d2, screen(step * 40));
    }
    assert!(old.pool_info().0 <= 1, "老办法：一次连续滚动最多登记滚动前那一屏，实际 {} 条", old.pool_info().0);
}

#[test]
fn whole_pages_use_lru() {
    let cfg = Config { pool_bytes: 3 * W * H * 4, ..Default::default() };
    let (mut e, mut d) = (Encoder::new(W, H, cfg), Decoder::new(W, H, 4));
    let mut hash = Vec::new();
    e.set_hint(hjvc::Hint::TimeMs(0));
    hash.push(rt(&mut e, &mut d, page(0)).unwrap().hash);
    // A(1) → B(2) → C(3) → D(4)：登记 A、B、C（刚好 3 屏，不超限）
    for i in 1..4 {
        e.set_hint(hjvc::Hint::TimeMs(1000 * i as u64));
        hash.push(rt(&mut e, &mut d, page(i)).unwrap().hash);
    }
    assert_eq!(e.pool_info().0, 3, "A、B、C 在池里");
    e.set_hint(hjvc::Hint::TimeMs(4000));
    let f = rt(&mut e, &mut d, page(4)).unwrap();
    let dropped = |h: u64| f.ops.windows(9).any(|w| w[0] == op::DROP && w[1..] == h.to_le_bytes());
    assert!(dropped(hash[0]), "同类应淘汰最久未使用的 A");
    assert!(!dropped(hash[1]) && !dropped(hash[2]));
}

#[test]
fn scroll_strips_go_before_stable_pages() {
    let cfg = Config { pool_bytes: 3 * W * H * 4, ..Default::default() };
    let (mut e, mut d) = (Encoder::new(W, H, cfg), Decoder::new(W, H, 4));
    e.set_hint(hjvc::Hint::TimeMs(0));
    let ha = rt(&mut e, &mut d, page(0)).unwrap().hash;
    e.set_hint(hjvc::Hint::TimeMs(1000));
    rt(&mut e, &mut d, page(1)); // 稳定换页：登记 A
    let mut t = 1000;
    for k in 0..8 {
        // 一次次滚动：每次间隔超过 retain_gap_ms，各登记一屏
        t += 1000;
        e.set_hint(hjvc::Hint::TimeMs(t));
        rt(&mut e, &mut d, screen(k * 200 + 40 + 100000));
        t += 40;
        e.set_hint(hjvc::Hint::TimeMs(t));
        rt(&mut e, &mut d, screen(k * 200 + 80 + 100000));
    }
    assert!(e.pool_info().1 <= 3 * W * H * 4, "池不超限");
    t += 1000;
    e.set_hint(hjvc::Hint::TimeMs(t));
    let back = rt(&mut e, &mut d, page(0)).unwrap();
    assert_eq!(back.hash, ha);
    assert!(back.stat.pool_rows as usize >= H * 3 / 4 && back.ops.len() < 400, "A 应仍在池里整屏命中，实际 {} 行 {} 字节", back.stat.pool_rows, back.ops.len());
}

#[test]
fn press_highlight_before_page_change_still_counts_as_stable() {
    // 点一下列表项：先出一帧按压高亮（小变化），几十毫秒后整页换掉。高亮帧不该让上一页「不稳定」
    let (mut e, mut d) = pair();
    e.set_hint(hjvc::Hint::TimeMs(0));
    rt(&mut e, &mut d, page(0));
    e.set_hint(hjvc::Hint::TimeMs(1000));
    rt(&mut e, &mut d, blink(page(0), 0)); // 按压高亮
    e.set_hint(hjvc::Hint::TimeMs(1040));
    let f = rt(&mut e, &mut d, page(1)).unwrap(); // 换页：上一页（带高亮）登记进池
    assert_eq!(f.stat.pool_retained, 1);
    // 之后返回：高亮之外的行整屏贴池
    for k in 0..6 {
        e.set_hint(hjvc::Hint::TimeMs(1100 + 50 * k));
        rt(&mut e, &mut d, blink(page(1), k as usize));
    }
    e.set_hint(hjvc::Hint::TimeMs(2000));
    let back = rt(&mut e, &mut d, page(0)).unwrap();
    assert!(back.stat.pool_rows as usize >= H / 2 && back.ops.len() < 8_000, "返回应大部分贴池（高亮块把贴池段切开，残差要补；整页重发约 66KB），实际 {} 行 {} 字节", back.stat.pool_rows, back.ops.len());
}

// ───────────── 多位移 / 滚动画布 / 长截图 / 运行时参数 ─────────────

/// 页眉固定；上半区与下半区是两块内容，各自滚动（折叠标题栏 + 列表、分屏的缩影）。
fn split_screen(a: usize, b: usize) -> Vec<u32> {
    let mut f = vec![0u32; W * H];
    for y in 0..H {
        let row = &mut f[y * W..(y + 1) * W];
        if y < 56 {
            row.fill(pix(30, 90, 200));
            row[20..120].fill(pix(255, 255, 255));
        } else if y < 340 {
            page_row(a + y, row);
        } else {
            page_row(500_000 + b + y, row);
        }
    }
    f
}

fn split_burst(rounds: usize) -> (usize, u32) {
    let mut e = Encoder::new(W, H, Config { pool_bytes: 0, shift_rounds: rounds, ..Config::default() });
    let mut d = Decoder::new(W, H, 4);
    rt(&mut e, &mut d, split_screen(1000, 1000)).unwrap();
    let (mut bytes, mut shifts) = (0, 0);
    for i in 1..=10 {
        if let Some(o) = rt(&mut e, &mut d, split_screen(1000 + i * 37, 1000 + i * 61)) {
            bytes += o.ops.len();
            shifts = shifts.max(o.stat.shifts);
        }
    }
    (bytes, shifts)
}

#[test]
fn two_regions_scrolling_at_different_speeds_both_get_copy() {
    let (one, s1) = split_burst(1);
    let (three, s3) = split_burst(3);
    assert_eq!(s1, 1);
    assert_eq!(s3, 2, "两块区域各一个位移");
    assert!(three * 10 < one * 7, "多位移应明显更省：{three} vs {one}");
}

/// 慢滚：每帧只露出 10 行（短于老办法的最短贴池段 16 行）。
fn slow_down_then_up(canvas: bool) -> (usize, usize, u32) {
    let mut e = Encoder::new(W, H, Config { canvas, ..Config::default() });
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    let down = scroll_burst(&mut e, &mut d, &mut t, 1000, 1300, 10);
    let up = scroll_burst(&mut e, &mut d, &mut t, 1300, 1000, 10);
    (down.0, up.0, up.1)
}

#[test]
fn canvas_makes_slow_scroll_back_nearly_free() {
    let (down, up, rows) = slow_down_then_up(true);
    let (_, up_old, _) = slow_down_then_up(false);
    assert!(rows > 0);
    assert!(up * 10 < up_old, "画布回程 {up} 字节，老办法 {up_old}");
    assert!(up * 10 < down, "回程应远少于去程新内容：{up} vs {down}");
}

#[test]
fn canvas_survives_direction_changes() {
    // 来回抖动：上、下、上……步长不一，每一步都必须 0px（rt 校验），池和画布与 A 同步
    let mut e = Encoder::new(W, H, Config::default());
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(2000)).unwrap();
    let mut off = 2000i64;
    let mut g = Rng(7);
    for _ in 0..120 {
        off = (off + g.below(121) as i64 - 60).clamp(1600, 2600);
        t += 16;
        e.set_hint(hjvc::Hint::TimeMs(t));
        rt(&mut e, &mut d, screen(off as usize));
    }
    assert!(e.pool_stats().spans > 0);
}

#[test]
fn long_shot_stitches_scrolled_content() {
    let mut e = Encoder::new(W, H, Config::default());
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    let off0 = 1000;
    rt(&mut e, &mut d, screen(off0)).unwrap();
    let down = scroll_burst(&mut e, &mut d, &mut t, off0, off0 + 500, 25);
    assert!(down.0 > 0);
    // 回头滚一点：已经见过的不会再登记，长截图仍是连续的一整页
    scroll_burst(&mut e, &mut d, &mut t, off0 + 500, off0 + 300, 20);
    let ls = e.long_shot().expect("滚动过");
    assert_eq!((ls.top, ls.bottom, ls.gap), (56, 0, 0));
    assert_eq!(ls.h, 56 + (500 + H - 56), "页眉 + 从起点到最远处的全部内容");
    for i in 0..ls.content {
        let mut want = vec![0u32; W];
        page_row(off0 + 56 + i, &mut want);
        let got = &ls.px[(ls.top + i) * W..(ls.top + i + 1) * W];
        assert!(got[..W - 8] == want[..W - 8], "长截图第 {i} 行与真实页面不同");
    }
}

#[test]
fn shrinking_the_pool_tells_a_to_drop() {
    let mut e = Encoder::new(W, H, Config::default());
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    scroll_burst(&mut e, &mut d, &mut t, 1000, 1400, 20);
    let before = e.pool_info().1;
    assert!(before > (1 << 20), "{before}");
    assert!(e.set_hint(hjvc::Hint::Param("pool_mb", 1.0)));
    assert!(e.pool_info().1 <= 1 << 20, "调小立即生效：{}", e.pool_info().1);
    assert!(!e.set_hint(hjvc::Hint::Param("没有这个", 1.0)));
    // 下一帧的操作流里带 DROP，A 的池跟着缩；之后继续滚、回滚都不能出错（贴到已删条带会让 rt 里的 unwrap 炸）
    scroll_burst(&mut e, &mut d, &mut t, 1400, 1100, 20);
    scroll_burst(&mut e, &mut d, &mut t, 1100, 1400, 20);
    assert!(e.pool_info().1 <= 1 << 20);
    assert!(e.set_hint(hjvc::Hint::Param("pool_mb", 0.0)));
    assert_eq!(e.pool_info().1, 0);
    scroll_burst(&mut e, &mut d, &mut t, 1400, 1000, 20);
    assert_eq!(e.pool_info().1, 0, "容量 0 = 不缓存");
    let p = e.params();
    assert!(p.iter().any(|p| p.key == "pool_mb" && p.val == 0.0));
}

#[test]
fn canvas_reanchors_after_an_unrecognised_jump() {
    // 滚动中夹一帧认不出滚动的整页变化（过度滚动拉伸、跳变）：画布原点丢了，下一个滚动帧按内容重新找回，回程照样命中
    let mut e = Encoder::new(W, H, Config::default());
    let mut d = Decoder::new(W, H, 4);
    let mut t = 0;
    rt(&mut e, &mut d, screen(1000)).unwrap();
    scroll_burst(&mut e, &mut d, &mut t, 1000, 1400, 20);
    let mut noise = screen(1400);
    let mut g = Rng(99);
    for y in 56..H {
        let v = g.next();
        for x in 0..W - 8 {
            noise[y * W + x] = pix(v as u8, (v >> 8) as u8, (x as u32 ^ v) as u8);
        }
    }
    t += 16;
    e.set_hint(hjvc::Hint::TimeMs(t));
    rt(&mut e, &mut d, noise).unwrap();
    // 跳到一个没在历史环里、也没法从上一帧平移得到的位置，再接着往回滚
    t += 16;
    e.set_hint(hjvc::Hint::TimeMs(t));
    rt(&mut e, &mut d, screen(1230)).unwrap();
    let back = scroll_burst(&mut e, &mut d, &mut t, 1230, 1000, 10);
    assert!(back.1 > 0, "找回原点后回程应命中画布：{back:?}");
    assert!(back.0 < 12_000, "回程 {} 字节", back.0);
}

#[test]
fn moving_scrollbar_thumb_is_a_few_fills() {
    // 只有右边缘滚动条滑块挪了位置：旧位置擦成底色 + 新位置画滑块，应该是几条 FILL，不走 zstd
    let (mut e, mut d) = pair();
    let mut a = screen(0);
    rt(&mut e, &mut d, a.clone()).unwrap();
    let thumb = |f: &mut Vec<u32>, y0: usize, on: bool| {
        for y in y0..y0 + 60 {
            f[y * W + W - 6..(y + 1) * W].fill(if on { pix(120, 120, 120) } else { pix(250, 250, 250) });
        }
    };
    // screen(0) 的滑块在 y=56..116；这里把它擦掉，在 200..260 重画（背景该行是页面底色，只要整行右 6 像素一致即可）
    for y in 56..116 {
        a[y * W + W - 6..(y + 1) * W].copy_from_slice(&vec![pix(250, 250, 250); 6]);
    }
    thumb(&mut a, 200, true);
    let o = rt(&mut e, &mut d, a.clone()).unwrap();
    assert!(o.stat.lits == 0 && o.stat.fills >= 2, "{:?}", o.stat);
    assert!(o.ops.len() < 80, "{} 字节", o.ops.len());
}

#[test]
fn protocol_md_lists_every_tunable() {
    let doc = include_str!("../PARAMS.md");
    let rows: Vec<Vec<&str>> = doc.lines().filter(|l| l.starts_with("| `")).map(|l| l.split('|').map(str::trim).collect()).collect();
    let params = Encoder::new(W, H, Config::default()).params();
    for p in &params {
        let key = format!("`{}`", p.key);
        let r = rows.iter().find(|r| r[1] == key).unwrap_or_else(|| panic!("PARAMS.md 的可调参数表里没有 {}", p.key));
        assert_eq!(r[2], p.val.to_string(), "{} 默认值", p.key);
        assert_eq!(r[3], format!("{}–{}", p.min, p.max), "{} 范围", p.key);
        assert_eq!(r[4], p.step.to_string(), "{} 步长", p.key);
        assert_eq!(r[5], p.group, "{} 组", p.key);
    }
    // 反过来：表里不能有代码里已经没有的参数（只看带「组」列的行，即前 6 列都有内容的）
    for r in rows.iter().filter(|r| r.len() == 8 && ["缓存", "滚动", "编码", "有损"].contains(&r[5])) {
        assert!(params.iter().any(|p| format!("`{}`", p.key) == r[1]), "PARAMS.md 里有已不存在的参数 {}", r[1]);
    }
}

/// 抗锯齿的圆头滑块（每行颜色不唯一，FILL 拆不了）：高 `len` 行，宽 11 像素，位于右边缘带。
fn thumb_screen(top: usize, len: usize) -> Vec<u32> {
    let mut f = screen(0);
    for y in 56..H {
        f[y * W + W - 12..(y + 1) * W].fill(pix(250, 250, 250));
    }
    for k in 0..len {
        let cap = k.min(len - 1 - k).min(5);
        let (a, b) = (W - 12 + (5 - cap) / 2, W - 1 - (5 - cap) / 2);
        for x in a..b {
            let v = 90 + (x - a) as u8 * 6 + cap as u8 * 10;
            f[(top + k) * W + x] = pix(v, v, v);
        }
    }
    f
}

fn thumb_burst(edge_copy: bool) -> (usize, u32) {
    let mut e = Encoder::new(W, H, Config { edge_copy, ..Config::default() });
    let mut d = Decoder::new(W, H, 4);
    rt(&mut e, &mut d, thumb_screen(100, 200)).unwrap();
    let (mut bytes, mut rows) = (0, 0);
    for i in 1..=10 {
        let o = rt(&mut e, &mut d, thumb_screen(100 + i * 23, 200)).unwrap();
        bytes += o.ops.len();
        rows += o.stat.edge_copy_rows;
    }
    (bytes, rows)
}

#[test]
fn moving_antialiased_thumb_is_one_small_copy() {
    let (on, rows) = thumb_burst(true);
    let (off, rows_off) = thumb_burst(false);
    assert!(rows > 0 && rows_off == 0, "{rows} {rows_off}");
    assert!(on * 3 < off, "边缘 COPY 开 {on} 字节，关 {off}");
}

#[test]
fn edge_copy_with_scrolling_content_stays_zero_px() {
    // 内容滚动（行 COPY）+ 滑块另外挪动 + 偶尔随机改动：每帧 0px（rt 校验）
    let mut e = Encoder::new(W, H, Config::default());
    let mut d = Decoder::new(W, H, 4);
    let mut g = Rng(5);
    let mut off = 1000usize;
    let mut top = 100usize;
    rt(&mut e, &mut d, screen(off));
    for _ in 0..60 {
        off += g.below(60) + 5;
        top = (top + g.below(40) + 3) % 280 + 60;
        let mut f = screen(off);
        let t = thumb_screen(top, 200);
        for y in 56..H {
            f[y * W + W - 12..(y + 1) * W].copy_from_slice(&t[y * W + W - 12..(y + 1) * W]);
        }
        if g.below(4) == 0 {
            let y = 60 + g.below(H - 80);
            f[y * W + 30] = pix(1, 2, 3);
        }
        rt(&mut e, &mut d, f);
    }
}

/// 内容坐标 (x, cy) 处的“照片”像素：平滑渐变 + 确定性噪声，三通道各不相关（不在任何两色线段上）。
fn photo_px(x: usize, cy: usize) -> u32 {
    let n = |k: usize| ((x * 7919 + cy * 104729 + k * 31) % 61) as i32 - 30;
    let c = |v: i32| v.clamp(0, 255) as u8;
    pix(c((x * 255 / W) as i32 + n(1)), c(((cy * 3) % 256) as i32 + n(2)), c(128 + ((x + cy) % 97) as i32 + n(3)))
}

/// 页面滚动 off 行；内容坐标 [200, 420) × [40, 260) 是一张照片。
fn photo_screen(off: usize) -> Vec<u32> {
    let mut f = screen(off);
    for y in 56..H {
        let cy = off + y;
        if (200..420).contains(&cy) {
            for x in 40..260 {
                f[y * W + x] = photo_px(x, cy);
            }
        }
    }
    f
}

#[test]
fn lossy_photo_only_and_mirror_hash() {
    let mut cfg = Config::default();
    cfg.jpeg_ok = true;
    cfg.lossy_q = 60;
    let mut enc = Encoder::new(W, H, cfg);
    let mut dec = Decoder::new(W, H, 4);
    let mut lossy_bytes = 0;
    let check = |dec: &Decoder, truth: &[u32]| {
        let mut bl = hjvc::lossy::Blocks::new(truth, W, H);
        let mut diff = 0;
        for (k, (a, b)) in dec.fb().iter().zip(truth).enumerate() {
            if a != b {
                diff += 1;
                assert!(bl.near(k % W, k / W), "照片区以外不同 ({}, {})", k % W, k / W);
            }
        }
        diff
    };
    let mut t = 0;
    for off in [0usize, 0, 12, 24, 36, 48, 60, 60] {
        let f = photo_screen(off);
        t += 33;
        enc.set_hint(hjvc::Hint::TimeMs(t));
        let (e, _) = enc.enc(f.clone());
        if let Some(e) = e {
            lossy_bytes += e.stat.bytes[layer::LOSSY as usize];
            dec.dec(&e).unwrap();
            assert_eq!(dec.hash(), e.hash, "A 的哈希 ≠ 镜像");
        }
        check(&dec, &f);
    }
    assert!(lossy_bytes > 0, "没发 JPEG");
    let before = check(&dec, &photo_screen(60));
    assert!(before > 0, "照片应当是有损的");
    // 停稳补发：误差变小，哈希仍一致；再补一次没有东西
    let r = enc.enc(hjvc::Input::Refine).0.expect("应当补发");
    dec.dec(&r).unwrap();
    assert_eq!(dec.hash(), r.hash);
    check(&dec, &photo_screen(60));
    assert!(enc.enc(hjvc::Input::Refine).0.is_none());
    // 关掉能力：同样的画面全无损
    let mut enc = Encoder::new(W, H, Config { lossy_q: 60, ..Config::default() });
    let (e, _) = enc.enc(photo_screen(0));
    assert_eq!(e.unwrap().stat.bytes[layer::LOSSY as usize], 0);
}

/// S4：解码器从大块竖直 COPY 认出滚动带；按「未来原点 − 现在原点」平移后的带内画面 == 未来真值（滚动条列除外）。
#[test]
fn reprojection_shift_matches_future_frame() {
    let mut enc = Encoder::new(W, H, Config::default());
    let mut dec = Decoder::new(W, H, 4);
    let mut snaps = Vec::new();
    for (k, off) in [0usize, 10, 20, 30, 40, 50].into_iter().enumerate() {
        enc.set_hint(hjvc::Hint::TimeMs(k as u64 * 33));
        let (e, _) = enc.enc(screen(off));
        let e = e.unwrap();
        dec.dec(&e).unwrap();
        snaps.push((dec.fb().to_vec(), dec.band(), dec.origin()));
    }
    let (lo, hi) = dec.band().expect("应认出滚动带");
    assert!(lo <= 60 && hi >= H - 8, "滚动带 {lo}..{hi}");
    let mut view = Vec::new();
    for back in 1..=3 {
        let (fb, band, o) = &snaps[snaps.len() - 1 - back];
        let d = dec.origin() - o;
        assert!(d > 0);
        let miss = hjvc::render_shift(fb, W, H, *band, d, &mut view, 0);
        assert_eq!(miss as i64, d, "前沿占位行数 = 位移");
        let truth = screen(50);
        let (lo, hi) = band.unwrap();
        for y in lo..hi - d as usize {
            assert_eq!(&view[y * W..y * W + W - 8], &truth[y * W..y * W + W - 8], "第 {y} 行（回看 {back} 帧）");
        }
    }
}
