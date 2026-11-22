# lit 层图片检测 + 历史滚动衔接（failed @ 509afbe）

来源：`failed`（`509afbe`）。行号按 `git show failed:<path>`。

当前分支 `goal-v2` 没有 `rd/`，下面的代码按原文件路径贴出，方便对照移植。

相关文件：

| 文件 | 内容 |
|---|---|
| `rd/src/enc.rs` | B 端编码器：图片提案→像素确认→JPEG；Scroll 的 `known` 行表、建区 `Copy`、缺行拼接 |
| `rd/src/lit.rs` | `histogram`（颜色数 / 游程）、Palette / Residual |
| `rd/src/dec.rs` | A 端 `Copy` / `Head` / `Known` 的落画布语义 |
| `rd/src/heuristics.rs` | `detect_shift`：把这一帧和上一帧接起来（历史滚动的前提） |
| `host-adb/src/A11y.kt`、`Session.kt`、`Native.kt` | A11y 只给图片矩形提案 |
| `host-net/src/lib.rs` | JNI `hints` → `set_hints` + `kick`（提案晚到时重编） |
| `rd/src/params.rs` | 图片 / 滚动参数 |

```mermaid
flowchart LR
  A[A11y ImageView 矩形] -->|hints 提案| B{像素确认 is_photo}
  B -->|颜色多、长游程少| C[JPEG Op::Image → LAYER_LIT]
  B -->|纯色/少色| D[Lit 条带]
  E[当前帧] --> F{是否在缺行带里 / 已按无损发过}
  F -->|是 + 是照片| C
  F -->|否| D
```

---

## 1. 图片检测（lit 层）

### 1.1 参数（`rd/src/params.rs:13-17`）

```rust
p("img_lossy", "图片有损", "图片", 1.0, 0.0, 1.0, 1.0),
p("img_q", "JPEG 质量", "图片", 70.0, 10.0, 95.0, 1.0),
p("img_min_colors", "判为照片的最少颜色数", "图片", 400.0, 16.0, 5000.0, 16.0),
p("img_min_area", "图片最小面积(px²)", "图片", 3600.0, 256.0, 1000000.0, 256.0),
p("img_defer_ms", "疑似图片等 A11y 确认的上限(ms)", "图片", 1000.0, 0.0, 3000.0, 50.0),
```

### 1.2 A11y 只给提案

`host-adb/src/A11y.kt:127-141`

```kotlin
/** A11y 的图片节点矩形提案 [[x,y,w,h]…]（rd 要再过像素确认才会走 JPEG）：ImageView 类、没有文本、可见、面积 ≥ minArea。 */
fun imageRects(display: Int, minArea: Int): JSONArray {
    val out = JSONArray()
    fun walk(n: AccessibilityNodeInfo, d: Int) {
        val cls = n.className?.toString() ?: ""
        if (cls.endsWith("ImageView") && n.text == null && n.isVisibleToUser) {
            val r = Rect(); n.getBoundsInScreen(r)
            if (r.width() * r.height() >= minArea) out.put(JSONArray().put(r.left).put(r.top).put(r.width()).put(r.height()))
        }
        if (d < 40) for (i in 0 until n.childCount) n.getChild(i)?.let { walk(it, d + 1) }
    }
    for (w in windowsOn(display)) w.root?.let { walk(it, 0) }
    return out
}
```

`host-adb/src/Session.kt:231-239`

```kotlin
private fun refreshHints() {
    if (!a11y.connected || pf.displayId < 0) return
    val h = a11y.imageRects(pf.displayId, 3600).toString()
    if (h != lastHints) { lastHints = h; Native.hints(h) }
    val rg = a11y.scrollRegion(pf.displayId).toString()
    if (rg != lastRegion) { lastRegion = rg; Native.scrollRegion(rg) }
    val ed = a11y.editableFocus(pf.displayId)
    if (ed != lastEditable) { lastEditable = ed; down(JSONObject().put("Focus", JSONObject().put("editable", ed))) }
}
```

`host-net/src/lib.rs:96-106`（提案晚到时 `kick`，让已按无损发过的照片改发 JPEG）

```rust
/// A11y 图片矩形提案：`[[x,y,w,h],…]`
#[no_mangle]
pub extern "system" fn Java_hj_Native_hints(mut env: JNIEnv, _c: JClass, json: JString) {
    let j = s(&mut env, &json);
    let Some(c) = core() else { return };
    let Ok(v) = serde_json::from_str::<Vec<[u32; 4]>>(&j) else { return };
    if let Some(e) = c.enc.lock().unwrap().as_mut() { e.set_hints(v.into_iter().map(|r| Rect { x: r[0], y: r[1], w: r[2], h: r[3] }).collect()) }
    c.kick();   // 提案晚到：已按无损发出的照片要改发 JPEG，压后的条带也可以放行了
}
```

`rd/src/enc.rs:154`、`180`、`120-122`（提案只记录，不直接决定编码）

```rust
/// A11y 给的图片矩形提案（屏幕像素）。只是提案：要过像素确认才会走 JPEG。
pub fn set_hints(&mut self, h: Vec<Rect>) { self.hints = h }
```

```rust
/// 已发出的 JPEG：(区域, 起始 y, x, w, h) → 源像素签名。同一块没变就不再发（同一行里别的部分被压后时，图片不能每帧重发）
img_sig: HashMap<(u16, i64, u32, u32, u32), u64>,
...
/// 这个矩形里 A 现在是不是全是无损内容（没有有损像素，且已经写过）：晚到的 A11y 图片提案据此决定要不要改发 JPEG
```

### 1.3 像素确认（核心）

`rd/src/enc.rs:203-220`

```rust
/// 像素确认：A11y 说是图片，像素上也要“颜色多、几乎没有长游程”。
fn is_photo(&self, r: &Rect, p: &Params) -> bool {
    let rb = self.w * 4; let (w, h) = (r.w as usize, r.h as usize);
    let step = (((w * h) as f64 / 4096.0).sqrt().ceil() as usize).max(1);
    let mut set: FxMap<u32, ()> = FxMap::default(); let (mut n, mut eq) = (0u32, 0u32);
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x + 1 < w {
            let o = (r.y as usize + y) * rb + (r.x as usize + x) * 4;
            let c = u32::from_le_bytes([self.cur[o], self.cur[o + 1], self.cur[o + 2], 0]);
            let c2 = u32::from_le_bytes([self.cur[o + 4], self.cur[o + 5], self.cur[o + 6], 0]);
            set.insert(c, ()); n += 1; if c == c2 { eq += 1 }
            x += step;
        }
        y += step;
    }
    n >= 16 && set.len() as f64 >= p.get("img_min_colors") * (n as f64 / 4096.0).min(1.0) && (eq as f64) < 0.5 * n as f64
}
```

- 采样点约 4096 个（`step` 按面积开方），左右相邻像素比较统计“长游程比例”。
- 判定：至少 16 个样本；颜色数 ≥ `img_min_colors`（按采样数缩放）；相邻相同像素 < 50%。
- 纯色块、少色图标、文字块都会被这一步否掉（见测试 `flat_hint_is_not_trusted`）。

辅助：

`rd/src/enc.rs:222-244`

```rust
fn rect_differs(&self, r: &Rect) -> bool {
    let rb = self.w * 4;
    (r.y..r.y + r.h).any(|y| {
        let y = y as usize;
        !self.a_valid[y] || self.cur[y * rb + r.x as usize * 4..y * rb + (r.x + r.w) as usize * 4] != self.shadow[y * rb + r.x as usize * 4..y * rb + (r.x + r.w) as usize * 4]
    })
}

/// 矩形源像素的签名（FNV）
fn rect_sig(&self, r: &Rect) -> u64 {
    let rb = self.w * 4; let mut h: u64 = 0xcbf29ce484222325;
    for y in r.y..r.y + r.h { let o = y as usize * rb + r.x as usize * 4; for &b in &self.cur[o..o + r.w as usize * 4] { h = (h ^ b as u64).wrapping_mul(0x100000001b3) } }
    h
}

fn jpeg(&self, r: &Rect, q: u8) -> Vec<u8> {
    let rb = self.w * 4; let mut rgb = Vec::with_capacity((r.w * r.h * 3) as usize);
    for y in r.y..r.y + r.h { let o = y as usize * rb + r.x as usize * 4; for px in self.cur[o..o + r.w as usize * 4].chunks_exact(4) { rgb.extend_from_slice(&px[..3]) } }
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, q).encode(&rgb, r.w as u16, r.h as u16, jpeg_encoder::ColorType::Rgb).expect("jpeg 编码");
    out
}

/// `defer_photo`：颜色多得放弃直方图（像照片）的条带返回 None，由调用方压后
```

`rd/src/enc.rs:269-272`（晚到提案：只在整块仍是 bg 无损时改发）

```rust
/// 这个矩形里 A 现在是不是全是无损内容（没有有损像素，且已经写过）：晚到的 A11y 图片提案据此决定要不要改发 JPEG
fn rect_lossless_known(&self, r: &Rect) -> bool {
    (r.y..r.y + r.h).all(|y| { let o = y as usize * self.w + r.x as usize; self.layer[o..o + r.w as usize].iter().all(|&l| l == LAYER_BG) })
}
```

### 1.4 lit 条带怎么让开图片

`rd/src/enc.rs:246-263`（颜色数超上限 = 像照片：没有 A11y 确认就先压后）

```rust
fn lit_rect(&self, x: usize, y: usize, w: usize, h: usize, level: i32, defer_photo: bool) -> Option<Op> {
    let rb = self.w * 4; let dst = Dst { region: 0, x: x as u32, y: y as u32, w: w as u32, h: h as u32 };
    let hist = le::histogram(&self.cur, rb, x, y, w, h, 4096);
    if hist.is_none() && defer_photo { return None }
    Some(match hist {
        Some(m) if m.len() == 1 => { let c = *m.keys().next().unwrap(); Op::Fill { dst, color: [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255] } }
        Some(m) if m.len() <= 256 => {
            let raw = le::palette_raw(&self.cur, rb, x, y, w, h, &m, 1.0).expect("palette");
            Op::Lit { dst, enc: LitEnc::Palette, dict: None, data: le::zstd_encode(&raw, level) }
        }
        Some(m) => {
            // 颜色多：Palette+转义 与 Residual 两种都编，取小（40 §6）
            let res = le::zstd_encode(&le::residual_raw(&self.cur, rb, x, y, w, h), level);
            match le::palette_raw(&self.cur, rb, x, y, w, h, &m, 0.03) {
                Some(raw) => { let pal = le::zstd_encode(&raw, level); if pal.len() <= res.len() { Op::Lit { dst, enc: LitEnc::Palette, dict: None, data: pal } } else { Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: res } } }
                None => Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: res },
            }
        }
        None => Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: le::zstd_encode(&le::residual_raw(&self.cur, rb, x, y, w, h), level) },
    })
}
```

`rd/src/lit.rs:91-105`（颜色数超过 `cap` 即视为照片候选）

```rust
pub fn histogram(src: &[u8], stride: usize, x: usize, y: usize, w: usize, h: usize, cap: usize) -> Option<FxMap<u32, u32>> {
    let mut m: FxMap<u32, u32> = FxMap::default();
    let mut last = u32::MAX; let mut run = 0u32;
    for yy in y..y + h { for xx in x..x + w {
        let c = px(src, stride, xx, yy);
        if c == last { run += 1; continue }
        if run > 0 { *m.entry(last).or_insert(0) += run }
        last = c; run = 1;
        if m.len() > cap { return None }
    } }
    if run > 0 { *m.entry(last).or_insert(0) += run }
    if m.len() > cap { None } else { Some(m) }
}
```

`rd/src/enc.rs:294-316`（按图片矩形的上下边界切条带，横向把图片挖空；剩下的才是 Lit）

```rust
fn lit_band(&self, y0: usize, y1: usize, x0: usize, x1: usize, images: &[Rect], level: i32, strip: usize, defer_on: bool, deferred: &mut [bool], ops: &mut Vec<Op>) {
    let mut cuts = vec![y0, y1];
    for r in images { for c in [r.y as usize, (r.y + r.h) as usize] { if c > y0 && c < y1 { cuts.push(c) } } }
    cuts.sort(); cuts.dedup();
    for sg in cuts.windows(2) {
        let (s0, s1) = (sg[0], sg[1]);
        let mut cover: Vec<(usize, usize)> = images.iter().filter(|r| (r.y as usize) <= s0 && ((r.y + r.h) as usize) >= s1).map(|r| (r.x as usize, (r.x + r.w) as usize)).collect();
        cover.sort();
        let mut xs = x0; let mut free: Vec<(usize, usize)> = vec![];
        for (a, b) in cover { if a > xs { free.push((xs, a.min(x1))) } xs = xs.max(b) }
        if xs < x1 { free.push((xs, x1)) }
        for (a, b) in free { if a >= b { continue }
            let mut yy = s0;
            while yy < s1 { let hh = strip.min(s1 - yy);
                match self.lit_rect(a, yy, b - a, hh, level, defer_on) { Some(op) => ops.push(op), None => for r in yy..yy + hh { deferred[r] = true } }
                yy += hh }
        }
    }
}
```

### 1.5 选图、晚到转换、去重

`rd/src/enc.rs:488-514`（Fixed 区域）

```rust
// 图片：A11y 提案 + 像素确认 + 确实有变化（或晚到：已按无损发过）
let mut images: Vec<Rect> = vec![];
if p.get("img_lossy") > 0.5 {
    for hnt in self.hints.clone() {
        let r = Rect { x: hnt.x.min(w as u32), y: hnt.y.min(h as u32), w: hnt.w.min((w as u32).saturating_sub(hnt.x)), h: hnt.h.min((h as u32).saturating_sub(hnt.y)) };
        if r.w == 0 || r.h == 0 || r.w * r.h < p.get("img_min_area") as u32 { continue }
        if (r.y..r.y + r.h).any(|y| scroll_rows.contains(&(y as usize))) { continue }   // Scroll 区域里的图片在 encode_scroll 里处理
        let hit = bands.iter().any(|b| (b.0 as u32) < r.y + r.h && (b.1 as u32) > r.y) && self.rect_differs(&r);
        // A11y 晚到：这块已经按无损发过了，确认是照片就改发 JPEG（只损失省流，不出错图，50/60 规则 1）
        let late = !hit && self.rect_lossless_known(&r);
        if !(hit || late) || !self.is_photo(&r, p) { continue }
        if !images.iter().any(|i| i.x < r.x + r.w && r.x < i.x + i.w && i.y < r.y + r.h && r.y < i.y + i.h) { images.push(r) }
    }
}
...
for &(y0, y1, x0, x1) in &bands { self.lit_band(y0, y1, x0, x1, &images, level, strip, defer_on, &mut deferred, &mut fixed_ops) }
let in_defer = deferred.iter().any(|&d| d);
let fo = self.dedupe_strips(0, &|y| y as i64, in_defer, fixed_ops); ops.extend(fo);
for r in &images {
    let (key, sig) = ((0u16, r.y as i64, r.x, r.w, r.h), self.rect_sig(r));
    if self.img_sig.get(&key) == Some(&sig) { continue }   // 这块图片已经发过且没变
    self.img_sig.insert(key, sig);
    ops.push(Op::Image { dst: Dst { region: 0, x: r.x, y: r.y, w: r.w, h: r.h }, sprite: None, q: p.get("img_q") as u8, mask: vec![], data: self.jpeg(r, p.get("img_q") as u8) })
}
```

`rd/src/enc.rs:653-685`（Scroll 区域：只取落在缺行带里的部分）

```rust
// 图片（A11y 提案 ∩ 缺的行，像素确认）
let mut images: Vec<Rect> = vec![];
if p.get("img_lossy") > 0.5 {
    for hnt in self.hints.clone() {
        let (hx, hw) = (hnt.x.min(xmax as u32), hnt.w.min((xmax as u32).saturating_sub(hnt.x)));
        let ry0 = hnt.y.max(rect.y); let ry1 = (hnt.y + hnt.h).min(rect.y + rect.h);
        if hw == 0 || ry1 <= ry0 || hw * (ry1 - ry0) < p.get("img_min_area") as u32 { continue }
        // 只取落在某条缺行带里的部分
        for &(i0, i1, _, _) in &bands {
            let (a, b) = (ry0.max((y0 + i0) as u32), ry1.min((y0 + i1) as u32));
            if b <= a || hw * (b - a) < p.get("img_min_area") as u32 { continue }
            let r = Rect { x: hx, y: a, w: hw, h: b - a };
            if self.is_photo(&r, p) && !images.iter().any(|i| i.x < r.x + r.w && r.x < i.x + i.w && i.y < r.y + r.h && r.y < i.y + i.h) { images.push(r) }
        }
    }
}
...
for r in &images {
    let (key, sig) = ((1u16, to_canvas(r.y) as i64, r.x, r.w, r.h), self.rect_sig(r));
    if self.img_sig.get(&key) == Some(&sig) { continue }
    self.img_sig.insert(key, sig);
    img_ops.push(remap(Op::Image { dst: Dst { region: 0, x: r.x, y: r.y, w: r.w, h: r.h }, sprite: None, q: p.get("img_q") as u8, mask: vec![], data: self.jpeg(r, p.get("img_q") as u8) }, 1, &to_canvas))
}
```

### 1.6 压后（等 A11y 确认）

`rd/src/enc.rs:439-440`、`449-455`

```rust
let defer_ms = p.get("img_defer_ms") as u64;
let defer_on = p.get("img_lossy") > 0.5 && defer_ms > 0 && now_ms.saturating_sub(*self.defer_since.get_or_insert(now_ms)) < defer_ms;
...
let mut deferred = vec![false; h];
...
let defer = deferred.iter().any(|&d| d);
if !defer { self.defer_since = None; self.defer_sent.clear() }
Out { ops, rows, defer, regions, ov_pending: !self.ovs.is_empty() }
```

`rd/src/enc.rs:272-289`（压后期间已发的条带 / JPEG 签名失效）

```rust
/// 压后期间：已经发过、源像素没变的条带不再发；同时让和它重叠的旧 JPEG 签名失效（画布内容被别的东西覆盖了，之后同样的图片要重发）
fn dedupe_strips(&mut self, region: u16, key_of: &dyn Fn(u32) -> i64, in_defer: bool, ops: Vec<Op>) -> Vec<Op> {
    let mut out = vec![];
    for op in ops {
        if let Some(d) = op.dst() {
            let key = (region, key_of(d.y), d.x, d.w, d.h); let r = Rect { x: d.x, y: d.y, w: d.w, h: d.h }; let sig = self.rect_sig(&r);
            if !matches!(op, Op::Image { .. }) {
                if in_defer && self.dedupe_on && self.defer_sent.get(&key) == Some(&sig) { continue }   // 压后期间已发过且没变
                let (k0, k1) = (key.1, key.1 + d.h as i64);
                // 写了这一块：和它重叠的旧记录（JPEG 签名、压后期间的条带签名）都失效——画布里现在是新内容了
                self.img_sig.retain(|k, _| !(k.0 == region && k.1 < k1 && k.1 + k.4 as i64 > k0 && k.2 < d.x + d.w && k.2 + k.3 > d.x));
                self.defer_sent.retain(|k, _| !(k.0 == region && k.1 < k1 && k.1 + k.4 as i64 > k0 && k.2 < d.x + d.w && k.2 + k.3 > d.x));
                if in_defer { self.defer_sent.insert(key, sig); }
            }
        }
        out.push(op);
    }
    out
}
```

### 1.7 证明“最准确”的测试（`rd/src/enc.rs:798-857`）

```rust
#[test] fn photo_hint_goes_jpeg_and_rest_stays_lossless() {
    let mut p = Params::new(); p.set("verify", 1.0);
    let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
    let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
    e.set_hints(vec![r]);
    let o = run(&mut e, &mut c, &p, &f);
    let imgs: Vec<_> = o.ops.iter().filter(|op| matches!(op, Op::Image { .. })).collect();
    assert_eq!(imgs.len(), 1);
    let Op::Image { data, .. } = imgs[0] else { unreachable!() };
    assert_eq!(&data[..2], &[0xff, 0xd8]);   // JPEG SOI
    // 图片矩形内的像素这里（没有 JPEG 解码）保持占位，其余逐像素一致
    assert!(rows_equal(&c.px, &f, &[r]));
}
#[test] fn photo_without_hint_is_deferred_then_sent_lossless_after_timeout() {
    let p = Params::new();
    let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
    let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
    e.push_frame(&f, W * 4);
    let o1 = e.encode(&p, 0); c.apply(&o1.ops).unwrap();
    assert!(o1.defer, "没有 A11y 提案的照片条带先压后");
    assert!(o1.ops.iter().all(|op| op.dst().map_or(true, |d| d.y + d.h <= 145 || d.y >= 192)), "文字部分照发，照片行不发");
    let o2 = e.encode(&p, 10_000); c.apply(&o2.ops).unwrap();   // 超时：照片按无损发
    assert!(!o2.defer); assert!(rows_equal(&c.px, &f, &[]));
}
#[test] fn deferred_photo_becomes_jpeg_when_hint_arrives() {
    let p = Params::new();
    let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
    let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
    e.push_frame(&f, W * 4); let o1 = e.encode(&p, 0); c.apply(&o1.ops).unwrap(); assert!(o1.defer);
    e.set_hints(vec![r]);
    let o2 = e.encode(&p, 50); c.apply(&o2.ops).unwrap();
    assert!(o2.ops.iter().any(|op| matches!(op, Op::Image { .. })) && !o2.defer);
    assert!(rows_equal(&c.px, &f, &[r]));
}
#[test] fn late_hint_converts_already_sent_lossless_photo_to_jpeg() {
    let mut p = Params::new(); p.set("img_defer_ms", 0.0);
    let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
    let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
    e.push_frame(&f, W * 4); let o1 = e.encode(&p, 0); c.apply(&o1.ops).unwrap();
    assert!(!o1.ops.iter().any(|op| matches!(op, Op::Image { .. })));
    e.set_hints(vec![r]);
    let o2 = e.encode(&p, 100); c.apply(&o2.ops).unwrap();
    assert_eq!(o2.ops.iter().filter(|op| matches!(op, Op::Image { .. })).count(), 1);
    let o3 = e.encode(&p, 200); assert!(o3.ops.is_empty(), "只转一次，不反复重发");
}
#[test] fn flat_hint_is_not_trusted() {
    // A11y 说是图片，像素却是纯色 / 少色：以像素为准，走 Lit（40 §11）
    let p = Params::new();
    let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
    let f = text_frame(0); e.set_hints(vec![Rect { x: 0, y: 0, w: 100, h: 90 }]);
    let o = run(&mut e, &mut c, &p, &f);
    assert!(o.ops.iter().all(|op| !matches!(op, Op::Image { .. })));
    assert!(rows_equal(&c.px, &f, &[]));
}
```

---

## 2. 历史滚动的衔接恢复

### 2.1 B 端状态：内容坐标 + known 行表（`rd/src/enc.rs:24-41`）

```rust
struct ScrollEnc {
    rect: Rect,
    smask: Mask,
    sb: u32,
    /// 屏幕第一行（rect.y）对应的画布 y
    head: i64,
    known: HashMap<i64, u64>,
    lit: HashSet<i64>,
    /// 已知内容行上的原地变化先压住：行 → (新 hash, 首次看到的时刻)。稳定超过 `hold_known_ms` 才发；中途变回 A 已有的版本就一个字节都不用发
    pending: HashMap<i64, (u64, u64)>,
    prev_h: Vec<u64>,
    prev_ok: bool,
    at_top: bool,
    at_bottom: bool,
    last_known: (i32, i32, bool, bool),
    last_head: i64,
}
```

`known` 是“A 在这些内容行上已经有什么”的唯一账本：滚回同一内容坐标时 hash 相等 → 零像素。

### 2.2 建 Scroll 区时，把已发的 Fixed 像素 `Copy` 进去（`rd/src/enc.rs:383-414`）

```rust
/// 提案和当前 Scroll 区域对不上：建 / 撤 / 重建。首次建时把已按 Fixed 发出的行用同页 `Copy` 搬进去，不重发像素。
fn sync_scroll(&mut self, p: &Params, ops: &mut Vec<Op>, now_ms: u64) -> Option<Vec<Region>> {
    let want = self.proposal;
    if self.scroll.as_ref().map(|s| s.rect) == want { return None }
    if self.scroll.is_some() && now_ms > self.allow_change_until { return None }   // 页面生命周期内区域固定
    self.allow_change_until = 0;
    let old = self.scroll.take();
    self.stale.fill(true); self.ovs.retain(|o| o.region != 1); self.img_sig.retain(|k, _| k.0 != 1); self.defer_sent.clear();
    let Some(rect) = want else {
        if let Some(o) = old { for y in o.rect.y..o.rect.y + o.rect.h { self.a_valid[y as usize] = false } }   // 撤销后这些行按 Fixed 重发
        return Some(self.regions_msg());
    };
    let sb = p.get("sb_w") as u32; let rb = self.w * 4;
    let mut s = ScrollEnc { rect, smask: column_mask(self.w as u32, sb, &[]), sb, head: ORIGIN as i64, known: HashMap::new(), lit: HashSet::new(), pending: HashMap::new(), prev_h: vec![], prev_ok: false,
        at_top: false, at_bottom: false, last_known: (0, 0, false, false), last_head: i64::MIN };
    if old.is_none() {
        // 已按 Fixed 发出、A 里有的行 → Copy 进 Scroll 画布，known 里记 hash
        let (y0, y1) = (rect.y as usize, (rect.y + rect.h) as usize);
        let mut y = y0;
        while y < y1 {
            if !self.a_valid[y] { y += 1; continue }
            let st = y; while y < y1 && self.a_valid[y] { y += 1 }
            for yy in st..y {
                let cy = ORIGIN as i64 + (yy - y0) as i64;
                s.known.insert(cy, row_hash_masked(&self.shadow[yy * rb..(yy + 1) * rb], &s.smask));
                if self.layer[yy * self.w..(yy + 1) * self.w].iter().any(|&l| l == LAYER_LIT) { s.lit.insert(cy); }
            }
            ops.push(Op::Copy { src: Src::Canvas { page: 0, region: 0, x: 0, y: st as u32 }, dst: Dst { region: 1, x: 0, y: ORIGIN + (st - y0) as u32, w: self.w as u32, h: (y - st) as u32 } });
        }
    }
    for y in rect.y..rect.y + rect.h { self.a_valid[y as usize] = false }
    if old.is_some() { ops.push(Op::Clear { region: 1 }); self.obs.n_clear += 1 }   // 换了区域（换页）：A 的 Scroll 画布清空重来
    ops.push(Op::Head { region: 1, y: ORIGIN as i32 });
    self.scroll = Some(s);
    Some(self.regions_msg())
}
```

### 2.3 位移识别：把这一帧接回上一帧（`rd/src/heuristics.rs:41-76`）

```rust
/// 检测 `cur` 相对 `prev` 的竖直位移（两者都是滚动区内逐行 hash，等长）。
/// `info[r]`：cur 第 r 行有信息量（非纯色行）——纯色行和周期性分隔线会产生大量假匹配，不拿它们当证据（40 §2）。
/// `expected`：刚注入了滚动时的预期位移，先验证它附近的候选；否则 / 不成立时投票。
/// 返回 None = 没有位移（或认不出来）。
pub fn detect_shift(prev: &[u64], cur: &[u64], info: &[bool], expected: Option<i32>, cfg: &ShiftCfg) -> Option<Shift> {
    let n = cur.len().min(prev.len());
    if n < 4 { return None }
    let (prev, cur, info) = (&prev[..n], &cur[..n], &info[..n]);
    let ok = |m: u32, t: u32| t > 0 && m >= cfg.min_rows && m as f64 >= cfg.min_ratio * t as f64;
    let ok_exp = |m: u32, t: u32| t > 0 && m >= cfg.min_rows && m as f64 >= cfg.exp_ratio * t as f64;
    // 1. 已知预期位移：验证它附近的候选，取匹配最多的
    if let Some(e) = expected {
        let mut best: Option<Shift> = None;
        for d in e - cfg.near..=e + cfg.near {
            if d == 0 || d.unsigned_abs() as usize >= n { continue }
            let (m, t) = score(prev, cur, info, d);
            if ok_exp(m, t) && best.map_or(true, |b| m > b.matched) { best = Some(Shift { dy: d, matched: m, total: t }) }
        }
        if best.is_some() { return best }
    }
    // 2. 投票：每个有信息量的行，在上一帧里找 hash 相同的行，给 dy 投票，权重 = 1 / 该 hash 在上一帧的出现次数（稀有度）
    let mut pos: HashMap<u64, Vec<u32>> = HashMap::new();
    for (i, &h) in prev.iter().enumerate() { pos.entry(h).or_default().push(i as u32) }
    let mut votes: HashMap<i32, f64> = HashMap::new();
    for r in 0..n {
        if !info[r] { continue }
        let Some(ps) = pos.get(&cur[r]) else { continue };
        if ps.len() > cfg.max_dup { continue }
        let w = 1.0 / ps.len() as f64;
        for &p in ps { let d = p as i32 - r as i32; if d != 0 { *votes.entry(d).or_insert(0.0) += w } }
    }
    let mut v: Vec<(i32, f64)> = votes.into_iter().collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap().then(a.0.abs().cmp(&b.0.abs())));
    let (d1, s1) = *v.first()?;
    // 第二名只看离第一名 ≥3 像素的：小数像素的滚动会让一部分条目平移 d、另一部分平移 d±1，两者是同一次滚动，不是竞争对手
    let s2 = v.iter().find(|(d, _)| (d - d1).abs() > 2).map_or(0.0, |x| x.1);
    if s1 < cfg.margin * s2 { return None }
    let (m, t) = score(prev, cur, info, d1);
    // 刚注入过滚动（有预期位移）：位移本来就很可能发生，只是实际量和预期差得多（滚轮因子没量准）或有一部分行还在加载，比例按放宽的算
    let fits = if expected.is_some() { ok_exp(m, t) && s1 >= 2.0 * s2 } else { ok(m, t) };
    if fits { Some(Shift { dy: d1, matched: m, total: t }) } else { None }
}
```

### 2.4 一帧 Scroll：求位移 → 缺行 → 接回已知内容（`rd/src/enc.rs:552-584`）

```rust
/// Scroll 区域一帧：求位移 → 采集头 → 缺的行（内容坐标）→ 编码。返回写了多少行。
fn encode_scroll(&mut self, p: &Params, now_ms: u64, defer_on: bool, level: i32, strip: usize, ops: &mut Vec<Op>, img_ops: &mut Vec<Op>, deferred: &mut [bool]) -> u32 {
    let (w, rb) = (self.w, self.w * 4);
    let hold_ms = p.get("shift_hold_ms") as u64;
    let cfg = ShiftCfg { min_ratio: p.get("shift_min_ratio"), min_rows: p.get("shift_min_rows") as u32, near: self.expect.map_or(3, |e| (e.abs() / 25).max(3)), ..Default::default() };
    let page_change = p.get("page_change_ratio");
    let (rect, sb) = { let s = self.scroll.as_ref().unwrap(); (s.rect, s.sb as usize) };
    let (y0, rh) = (rect.y as usize, rect.h as usize);
    let ch: Vec<u64> = self.cur_hash[y0..y0 + rh].to_vec(); let info: Vec<bool> = self.info[y0..y0 + rh].to_vec();
    let expect = self.expect;
    let s = self.scroll.as_mut().unwrap();
    let mut dy = 0i32; let mut reset = false; let mut hold = false;
    let mut evs: Vec<String> = vec![];
    if s.prev_ok {
        let same = ch.iter().zip(&s.prev_h).filter(|(a, b)| a == b).count();
        if same == rh {
            // 一点没变。预期了滚动却没动 → 到边的迹象由调用方的超时处理（expect_timeout）
        } else if let Some(sh) = { let ev: Vec<bool> = (0..rh).map(|i| info[i] && ch[i] != s.prev_h[i]).collect(); detect_shift(&s.prev_h, &ch, &ev, expect, &cfg) } {   // 只拿“和上一帧同位置不同”的行当证据：吸顶的行不动，不该拖低匹配比例
            dy = sh.dy; s.head += dy as i64; self.last_dy = dy; self.n_shift += 1; self.last_shift_ms = now_ms;
            if let Some(e) = expect { if (dy.abs() as f64) < 0.5 * e.abs() as f64 { if e > 0 { s.at_bottom = true } else { s.at_top = true } } else { s.at_top = false; s.at_bottom = false } }
            evs.push(format!("shift dy={dy} expect={expect:?} match={}/{} edges=({},{})", sh.matched, sh.total, s.at_top, s.at_bottom));
            self.expect = None;
        } else if expect.is_some() && shift_like(&info, &ch, &s.prev_h) && now_ms.saturating_sub(*self.hold_since.get_or_insert(now_ms)) < hold_ms {
            // 注入了滚动、画面也变了，但认不出位移：多半是缩略图 / 异步内容还在加载的中间帧。这一帧不当“上一帧”、不写任何东西，等稳定帧
            // （拿中间帧当基准会让后面的位移全认不出，连锁换页；认不出位移就当原地变化写画布则会把整屏错位写进画布）
            hold = true; evs.push(format!("hold changed={} expect={expect:?}", rh - same));
        } else if (rh - same) as f64 > page_change * rh as f64 { reset = true; evs.push(format!("RESET changed={} expect={expect:?}", rh - same)) }
        else {
            self.n_unexplained += 1; self.last_unexplained = (rh - same, rh); evs.push(format!("unexplained changed={} expect={expect:?}", rh - same));
            // 画面变了只是认不出位移：不是“滚不动”，别记到边。变化不像位移（缩略图 / 光标在原地变）时滚动可能还没发生，预期位移留着给后面的帧用；
            // 像位移却一直认不出（按住超时）才放弃预期
            if shift_like(&info, &ch, &s.prev_h) { self.expect = None }
        }
    }
    if !hold { self.hold_since = None }
    if hold { self.holding = true }
    for e in evs { self.dbg(now_ms, e) }
    if hold { return 0 }
```

### 2.5 缺行、附近漂移诊断、已知行原地变化（`rd/src/enc.rs:613-645`）

```rust
if reset { self.n_reset += 1; self.allow_change_until = now_ms + 1500; let s = self.scroll.as_mut().unwrap(); s.known.clear(); s.lit.clear(); s.pending.clear(); self.ovs.retain(|o| o.region != 1); self.img_sig.retain(|k, _| k.0 != 1); self.defer_sent.clear(); let s = self.scroll.as_mut().unwrap(); s.head = ORIGIN as i64; s.at_top = false; s.at_bottom = false; dy = 0; ops.push(Op::Clear { region: 1 }); self.obs.n_clear += 1; self.expect = None; }
let s = self.scroll.as_mut().unwrap();
// 缺的行（内容坐标）
let mut missing: Vec<bool> = (0..rh).map(|i| s.known.get(&(s.head + i as i64)) != Some(&ch[i])).collect();
// O1：A 在这里已有别的版本的有信息量行，是不是就在附近（坐标漂移）
for i in 0..rh { let cy = s.head + i as i64;
    if !missing[i] || !info[i] || !s.known.contains_key(&cy) { continue }
    let k = (1..=8i64).flat_map(|d| [d, -d]).find(|&k| s.known.get(&(cy + k)) == Some(&ch[i]));
    self.obs.hist[k.map_or(17, |k| (k + 8) as usize)] += 1 }
// 已知内容行上的原地变化：别直接写画布，先包成 Overlay（20 §5）。刚滚动过的那一阵，列表异步出图 / 条目重新绑定会先闪一个占位态再变回已缓存的样子，
// 这类变化先压住 `hold_known_ms`：中途变回已缓存的版本就一个字节都不用发
let hold = p.get("hold_known_ms") as u64; let use_ov = p.get("overlay") > 0.5;
let recently_shifted = now_ms.saturating_sub(self.last_shift_ms) < 800;
let mut cand_s: Vec<(i64, usize, u64)> = vec![];
for i in 0..rh {
    let cy = s.head + i as i64;
    let known_same = s.known.get(&cy) == Some(&ch[i]);
    if missing[i] && s.known.contains_key(&cy) {
        if hold > 0 && recently_shifted {
            let e = s.pending.entry(cy).or_insert((ch[i], now_ms));
            if e.0 != ch[i] { *e = (ch[i], now_ms) }
            if now_ms.saturating_sub(e.1) < hold { missing[i] = false; deferred[y0 + i] = true; continue }
        }
        let sy = y0 + i;
        let in_img = self.hints.iter().any(|r| sy >= r.y as usize && sy < (r.y + r.h) as usize);
        if use_ov && !in_img && !s.lit.contains(&cy) { missing[i] = false; cand_s.push((cy, sy, ch[i])) }   // 图片行 / overlay 关：按画布写
    } else if known_same { s.pending.remove(&cy); }
}
if cand_s.len() as f64 > p.get("overlay_max_frac") * rh as f64 { for c in cand_s.drain(..) { missing[c.1 - y0] = true } }   // 变化面积大：内容刷新，按画布写
```

### 2.6 写 missing 行并记账（`rd/src/enc.rs:668-706`）

```rust
// 记入状态
let s = self.scroll.as_mut().unwrap();
for &(i0, i1, _, _) in &bands { for ii in i0..i1 {
    if deferred[y0 + ii] { continue }
    s.pending.remove(&(s.head + ii as i64));
    if s.known.insert(s.head + ii as i64, ch[ii]).is_some() { self.n_rows_changed += 1 } else { self.n_rows_new += 1 }
    written += 1;
} }
for r in &images { for sy in r.y..r.y + r.h { s.lit.insert(s.head + (sy as i64 - y0 as i64)); } }
// Overlay（Scroll）
let head_now = s.head;
let committed_s = if use_ov || self.ovs.iter().any(|o| o.region == 1) { self.overlay_pass(1, &cand_s, Some((head_now, y0)), p, now_ms, level, strip, ops) } else { vec![] };
let s = self.scroll.as_mut().unwrap();
for &(k, _, hsh) in &committed_s { s.known.insert(k, hsh); s.pending.remove(&k); }
// Head / Known
if s.head != s.last_head { ops.push(Op::Head { region: 1, y: s.head as i32 }); s.last_head = s.head }
let (kmin, kmax) = (s.known.keys().min().copied().unwrap_or(0) as i32, s.known.keys().max().map_or(0, |&m| m as i32 + 1));
let kn = (kmin, kmax, s.at_top, s.at_bottom);
if kn != s.last_known { ops.push(Op::Known { region: 1, y_min: kmin, y_max: kmax, at_top: s.at_top, at_bottom: s.at_bottom, total_h: None }); s.last_known = kn }
```

### 2.7 A 端：`Copy` 搬画布、`Head` / `Known` 记范围（`rd/src/dec.rs:168-198`）

```rust
Op::Copy { src: Src::Canvas { region: 0, x, y, .. }, dst } if dst.region == 1 => {
    // 同页搬移：Fixed 画布（屏幕坐标）→ Scroll 画布（内容坐标）。B 在“Scroll 区域新建、已发过的像素搬进去”时用
    self.check(dst)?;
    if (*x + dst.w) as usize > self.w || (*y + dst.h) as usize > self.h { return Err("Copy 源越界".into()) }
    let mut rgba = Vec::with_capacity((dst.w * dst.h * 4) as usize); let mut lay = Vec::new();
    for r in 0..dst.h as usize { let o = ((*y as usize + r) * self.w + *x as usize) * 4; rgba.extend_from_slice(&self.px[o..o + dst.w as usize * 4]);
        let l = (*y as usize + r) * self.w + *x as usize; lay.extend_from_slice(&self.layer[l..l + dst.w as usize]) }
    self.blit(dst, &rgba, LAYER_BG);
    // 有损像素的层标记跟着搬
    let cw = self.w; let sc = self.scroll.as_mut().unwrap();
    for r in 0..dst.h as usize { for c in 0..dst.w as usize { if lay[r * dst.w as usize + c] == LAYER_LIT {
        sc.set_layer(cw, &Dst { region: 1, x: dst.x + c as u32, y: dst.y + r as u32, w: 1, h: 1 }, LAYER_LIT) } } }
    ap.rects.push((*dst, "Copy", LAYER_BG));
}
...
Op::Head { region: 1, y } => { if let Some(s) = self.scroll.as_mut() { s.head = *y } }
Op::Known { region: 1, at_top, at_bottom, total_h, .. } => { if let Some(s) = self.scroll.as_mut() { s.at_top = *at_top; s.at_bottom = *at_bottom; s.total_h = *total_h } }
```

### 2.8 衔接正确的测试（`rd/src/enc.rs:912-935`）

```rust
#[test] fn scroll_sends_only_new_rows_and_back_is_free() {
    let p = sp(); let (mut e, mut c) = (Encoder::new(SW, SH), Canvas::new(SW, SH)); c.sb = 20;
    e.set_scroll_proposal(Some(srect()));
    let o0 = srun(&mut e, &mut c, &p, &scroll_frame(0), 0); assert!(compose_equals(&mut c, &scroll_frame(0), 20));
    let first = sbytes(&o0);
    let o1 = srun(&mut e, &mut c, &p, &scroll_frame(30), 10); assert!(compose_equals(&mut c, &scroll_frame(30), 20));
    assert!(sbytes(&o1) * 3 < first, "往下滚 30 行只该发新露出的 30 行：{} vs 首屏 {}", sbytes(&o1), first);
    assert_eq!(e.scroll_head().unwrap().0, ORIGIN as i64 + 30);
    let o2 = srun(&mut e, &mut c, &p, &scroll_frame(0), 20); assert!(compose_equals(&mut c, &scroll_frame(0), 20));
    assert_eq!(sbytes(&o2), 0, "滚回已见内容：零像素流量");
    let o3 = srun(&mut e, &mut c, &p, &scroll_frame(-25), 30); assert!(compose_equals(&mut c, &scroll_frame(-25), 20));
    assert!(sbytes(&o3) > 0 && sbytes(&o3) * 3 < first, "往上滚出没见过的 25 行：只发这 25 行");
}
#[test] fn scroll_region_created_after_fixed_frame_reuses_pixels_with_copy() {
    let p = sp(); let (mut e, mut c) = (Encoder::new(SW, SH), Canvas::new(SW, SH)); c.sb = 20;
    let f = scroll_frame(0); let o0 = srun(&mut e, &mut c, &p, &f, 0);
    e.set_scroll_proposal(Some(srect()));
    let o1 = srun(&mut e, &mut c, &p, &f, 10);
    assert!(o1.regions.is_some() && o1.ops.iter().any(|op| matches!(op, Op::Copy { .. })));
    assert!(sbytes(&o1) * 5 < sbytes(&o0), "已发出的像素搬进 Scroll 画布，不重发：{} vs {}", sbytes(&o1), sbytes(&o0));
    assert!(compose_equals(&mut c, &f, 20));
    let o2 = srun(&mut e, &mut c, &p, &scroll_frame(40), 20); assert!(compose_equals(&mut c, &scroll_frame(40), 20));
    assert!(sbytes(&o2) * 3 < sbytes(&o0));
}
```

---

## 3. 移植时不能丢的约束

- `is_photo` 的像素确认是“准确”的来源：A11y 只给矩形，**永远不能**单独决定走 JPEG。
- 图片必须先于 `lit_band` 确定，条带编码时把图片矩形挖掉，否则同一像素会按 Lit 再发一遍。
- 晚到提案只在 `rect_lossless_known`（整块仍是 `LAYER_BG`）时转换；转换后写 `img_sig`，同一块不重复转换。
- 任何覆盖写入都要让重叠的 `img_sig` / `defer_sent` 失效（`dedupe_strips` 里的 `retain`），否则图片改了不重发。
- Scroll 的 `known` 键是**内容坐标**（`head + 屏幕行`），不是屏幕行；比较用带 `sb_w` 列掩码的 `row_hash_masked`。
- 建区时 `Copy` + 填 `known` 是“衔接”的关键；少了它，第一帧会把整屏当新内容重发。
- `detect_shift` 只拿“和上一帧同位置不同”的行当证据，吸顶行不拖低比例；认不出位移时宁可按住（`holding`）也不写画布。
- `O1`（±8 行 hash 查找）只是 `Obs.hist` 诊断，**不改变编码**；真正省流量的是 `known` 命中。
- 页面切换 / 复位时 `known`、`lit`、`pending`、`img_sig`、`defer_sent` 一起清，并 `Clear` Scroll 画布。
