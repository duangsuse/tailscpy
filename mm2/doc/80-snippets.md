# 80 · 参考代码片段

只放“读了能少走弯路”的部分。完整实现在来源文件里（`[mm1]` = `/home/aa/app_hj/…`，`[v2]` = `git show b541186:<路径>`，`[lit-scroll]` = `lit-scroll.md`）。**片段是参考，不是要原样粘贴的补丁**；标“适配”的是为 mm1 的数据结构改过的版本，没有编译验证过。

## 1. 抓帧：`Capture::take`（帧率的关键）[mm1 `mm1/host/src/server.rs:183-260`]

设计点：最新帧槽 + 先等帧、再等时刻、最后才取 + 与 `spare` 交换缓冲。

```rust
pub fn submit(&self, src: &[u8], w: usize, h: usize, stride: usize) -> bool {
    let mut m = self.m.lock().unwrap();
    if w != m.w || h != m.h || stride < w * 4 || src.len() < (h - 1) * stride + w * 4 { return false; }
    // 逐行：memcpy 去跨距，趁这一行（≈4KB）还在 L1 里把 alpha 置 255——整屏不会被读第二遍
    for (y, drow) in m.latest.chunks_exact_mut(w).enumerate() {
        hj_codec::as_bytes_mut(drow).copy_from_slice(&src[y * stride..y * stride + w * 4]);
        for p in drow { *p |= 0xFF00_0000; }
    }
    m.seq += 1; m.at = Instant::now();
    self.cv.notify_all();
    true
}

/// 等到有比 last 更新的帧，与 spare 交换缓冲（零拷贝）。`not_before` = 帧率上限：最早在这个时刻交出帧。
/// 先等帧再等时刻、最后才取，所以交出的永远是此刻最新的一帧。
fn take(&self, last: u64, spare: &mut Vec<u32>, stop: &AtomicBool, wake: &AtomicBool, not_before: Instant) -> Take {
    let mut m = self.m.lock().unwrap();
    while m.seq == last {                                   // ① 等新帧
        if stop.load(Acquire) { return Take::Stop; }
        if wake.load(Acquire) { return Take::Wake; }
        m = self.cv.wait_timeout(m, Duration::from_millis(100)).unwrap().0;
    }
    while let Some(left) = not_before.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        /* ② 等帧率上限（同样响应 stop / wake） */
        m = self.cv.wait_timeout(m, left).unwrap().0;
    }
    std::mem::swap(&mut m.latest, spare);                   // ③ 最后才取
    Take::Frame(m.seq, m.at, m.fm)
}
```

背压在调用 `take` 之前算：`sent_fid − shown_fid > inflight_unshown` 时把 `not_before` 推迟（或不调用）。

## 2. mm1 的预设与位移投票

### 2.1 按 App 的预设 [mm1 `server.rs` `PRESETS`，实测依据见 mm1 `doc/10 §6`]

```rust
pub const PRESETS: &[(&str, &[(&str, f64)])] = &[
    ("com.google.android.calendar",     &[("zstd_level", 1.0), ("pool_mb", 32.0)]),  // 照片图形重：压缩吃亏，优先速度
    ("com.sirma.mobile.bible.android",  &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.aefyr.sai",                   &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.android.settings",            &[("zstd_level", 5.0), ("pool_mb", 64.0)]),  // 文字列表重：文字压得动
    ("org.qpython.qpy",                 &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    /* libchecker、activitylauncher、audioconnect、aggregator_news、calculator 同上 */
];
```

注意 IDEA 白名单里写的是 `com.android.calendar`，mm1 语料里是 `com.google.android.calendar`，PRESETS 的键按**设备上实际包名**；N3.2 之后用 `pm list packages` 核对。

### 2.2 `find_motion` 的核心循环 [mm1 `codec/src/enc.rs:1141`]

```rust
// 哈希 → 上一帧里出现这个哈希的行（最多 WAYS=6 个，定长槽免分配）
// 平凡行（几乎纯色）会匹配到任意位移，不投票
let voters: Vec<usize> = (0..h).filter(|&r| dirty[r] && !plain(&cur[r*w+lo..r*w+hi])).collect();
for _ in 0..rounds {
    let mut votes: HashMap<i32, u32> = HashMap::new();
    for &r in voters.iter().filter(|&&r| !claimed[r]) {          // 已认下的行退出下一轮
        if let Some((rs, n)) = where_.get(&hc[r]) {
            for &r0 in &rs[..*n as usize] { let s = r as i32 - r0 as i32; if s != 0 && (s.unsigned_abs() as usize) < h { *votes.entry(s).or_default() += 1 } }
        }
    }
    let best = votes.iter().filter(|(s, _)| !out.iter().any(|o| o.0 == **s)).max_by_key(|(&s, &v)| (v, Reverse(s.unsigned_abs())));
    let Some((&s, &v)) = best else { break };
    if v < min_votes { break }                                    // min_votes = 24
    /* 取连续命中的行段，长度 ≥ min_seg(16) 且段内脏行 ≥ 8 才输出 COPY；其行标记为 claimed */
}
```

符号约定：`s > 0` 表示内容向下，`cur[r] == prev[r − s]`。行 hash 只用中间带 `band(w)`，让右边缘滚动条不破坏匹配。

## 3. 有损图片（N5）

### 3.1 A11y 提案 [lit-scroll §1.2，`host-adb/src/A11y.kt:127-141`，原样可用]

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

只有变了才推（`if (h != lastHints) { lastHints = h; Native.hints(h) }`）。**注意**：矩形可能超出屏幕或与其他提案重叠，Rust 侧要夹到屏幕并去重。

### 3.2 JNI：提案晚到时 `kick` [lit-scroll §1.2，适配 mm1 的 `SERVER` 单例]

```rust
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_hints<'l>(mut env: JNIEnv<'l>, _c: JClass<'l>, json: JString<'l>) {
    let Some(srv) = SERVER.get() else { return };
    let Ok(v) = serde_json::from_str::<Vec<[u32; 4]>>(&jstr(&mut env, &json)) else { return };
    srv.set_hints(v);          // 存进当前会话的编码器（Mutex），换页时由编码器自己清
    srv.poke_encoder();        // 叫醒编码线程重编一次：已按无损发出的照片要改发 JPEG，压后的条带也可以放行了
}
```

### 3.3 像素确认 `is_photo`（适配 u32 帧缓冲）[lit-scroll §1.3 的核心判据不变]

像素格式：`0xFF_BB_GG_RR`，比较前去掉 alpha。

```rust
/// A11y 说是图片，像素上也要“颜色多、几乎没有长游程”。采样点约 4096 个。
pub fn is_photo(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4], min_colors: usize) -> bool {
    let step = (((rw * rh) as f64 / 4096.0).sqrt().ceil() as usize).max(1);
    let mut set = std::collections::HashSet::new();
    let (mut n, mut eq) = (0u32, 0u32);
    let mut yy = 0;
    while yy < rh {
        let mut xx = 0;
        while xx + 1 < rw {
            let o = (y + yy) * w + x + xx;
            let (c, c2) = (cur[o] & 0x00FF_FFFF, cur[o + 1] & 0x00FF_FFFF);
            set.insert(c); n += 1; if c == c2 { eq += 1 }          // 相邻相同 = 长游程的代理
            xx += step;
        }
        yy += step;
    }
    // 至少 16 个样本；颜色数 ≥ min_colors（按采样数缩放）；相邻相同像素 < 50%
    n >= 16 && set.len() as f64 >= min_colors as f64 * (n as f64 / 4096.0).min(1.0) && (eq as f64) < 0.5 * n as f64
}
```

### 3.4 JPEG 与签名（适配）

```rust
pub fn jpeg(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4], q: u8) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(rw * rh * 3);
    for r in 0..rh { for &p in &cur[(y + r) * w + x..][..rw] { rgb.extend_from_slice(&rgb_of(p)) } }   // rgb_of：mm1 `hj_codec::rgb_of`
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, q).encode(&rgb, rw as u16, rh as u16, jpeg_encoder::ColorType::Rgb).expect("jpeg 编码");
    out
}

/// 矩形源像素的签名（FNV-1a 64）：同一块没变就不再发
pub fn rect_sig(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for r in 0..rh { for &p in &cur[(y + r) * w + x..][..rw] { h = (h ^ p as u64).wrapping_mul(0x100000001b3) } }
    h
}
```

### 3.5 插入 `encode()` 的伪代码（N5.1）

```rust
// ── 步骤 3 开头（mm1 enc.rs 的 “3. 残差” 之前）──
let rect_list = rects(&Base{…}, &cur, w, h, &dirty);                 // mm1 原有
let mut images: Vec<[usize;4]> = vec![];
if cfg.img_lossy {
    for hint in &self.hints {
        let r = clamp_to_screen(*hint, w, h);
        if r.area() < cfg.img_min_area { continue }
        let hit = rect_list.iter().any(|d| intersects(d, &r));         // 确实变了（晚到转换见 N5.5）
        if !hit || !is_photo(&cur, w, r, cfg.img_min_colors) { continue }
        if !images.iter().any(|i| intersects(i, &r)) { images.push(r) }
    }
}
// 把图片从脏矩形里挖掉，剩下的照旧走 split_uniform_rows → FILL / LIT
let rect_list: Vec<_> = rect_list.into_iter().flat_map(|d| subtract(d, &images)).collect();
/* …… 原有的 FILL / LIT 循环 …… */
for r in &images {
    let sig = rect_sig(&cur, w, *r);
    if self.img_sig.get(r) == Some(&sig) { continue }                  // 已发过且没变
    // 覆盖失效：先让与它重叠的旧签名失效（其它操作覆盖了 A 的这块），再写自己的
    self.img_sig.insert(*r, sig);
    ops.push(op::IMAGE); for v in [r[0], r[1], r[2], r[3], jpeg.len()] { put_varint(&mut ops, v as u32) } ops.extend_from_slice(&jpeg);
    for row in r[1]..r[1]+r[3] { own[row*w + r[0]..][..r[2]].fill(layer::LOSSY_IMG) }
    stat.bytes[layer::LOSSY_IMG as usize] += …;
}
// 任何非 IMAGE 的覆盖写入：self.img_sig.retain(|k, _| !intersects(k, &written_rect));
// 换页（epoch += 1）/ Resync：self.img_sig.clear();
```

### 3.6 `subtract`（矩形减若干矩形）

```rust
/// 从 d 里挖掉 holes，返回剩下的矩形（至多 4×|holes| 块）。
fn subtract(d: [usize;4], holes: &[[usize;4]]) -> Vec<[usize;4]> {
    let mut out = vec![d];
    for h in holes {
        out = out.into_iter().flat_map(|r| {
            let (x0, y0, x1, y1) = (r[0], r[1], r[0]+r[2], r[1]+r[3]);
            let (hx0, hy0, hx1, hy1) = (h[0].max(x0), h[1].max(y0), (h[0]+h[2]).min(x1), (h[1]+h[3]).min(y1));
            if hx0 >= hx1 || hy0 >= hy1 { return vec![r] }                    // 不相交
            let mut v = vec![];
            if hy0 > y0 { v.push([x0, y0, x1-x0, hy0-y0]) }                  // 上
            if hy1 < y1 { v.push([x0, hy1, x1-x0, y1-hy1]) }                  // 下
            if hx0 > x0 { v.push([x0, hy0, hx0-x0, hy1-hy0]) }                // 左
            if hx1 < x1 { v.push([hx1, hy0, x1-hx1, hy1-hy0]) }               // 右
            v
        }).collect();
    }
    out
}
```

### 3.7 `rect_lossless_known`（N5.5，适配）[lit-scroll §1.3 末]

```rust
/// A 现在这个矩形里是不是全是无损内容（`a_layer` 是 B 维护的“A 当前每像素来自哪一层”）
fn rect_lossless_known(&self, [x, y, rw, rh]: [usize; 4]) -> bool {
    (y..y + rh).all(|row| self.a_layer[row * self.w + x..][..rw].iter()
        .all(|&l| matches!(l, layer::FILL | layer::LIT_UI | layer::LIT_IMG)))
}
```

## 4. 位移改进（N6）

### 4.1 `detect_shift` [lit-scroll §2.3，`rd/src/heuristics.rs:41-76`；适配时注意符号约定]

```rust
/// 检测 cur 相对 prev 的竖直位移（两者都是逐行 hash，等长）。
/// info[r]：cur 第 r 行有信息量（非纯色行）——纯色行和周期性分隔线会产生大量假匹配，不拿它们当证据。
/// expected：刚注入了滚动时的预期位移，先验证它附近的候选；否则 / 不成立时投票。
pub fn detect_shift(prev: &[u64], cur: &[u64], info: &[bool], expected: Option<i32>, cfg: &ShiftCfg) -> Option<Shift> {
    /* … n<4 返回 None；ok(m,t) = m>=min_rows && m>=min_ratio*t；ok_exp 用放宽的 exp_ratio … */
    // 1. 已知预期位移：验证 e±near 附近的候选，取匹配最多的
    if let Some(e) = expected {
        let best = (e - cfg.near..=e + cfg.near).filter(|&d| d != 0 && (d.unsigned_abs() as usize) < n)
            .map(|d| (d, score(prev, cur, info, d))).filter(|&(_, (m, t))| ok_exp(m, t)).max_by_key(|&(_, (m, _))| m);
        if let Some((d, (m, t))) = best { return Some(Shift { dy: d, matched: m, total: t }) }
    }
    // 2. 投票：每个有信息量的行，在上一帧里找 hash 相同的行，给 dy 投票，权重 = 1 / 该 hash 在上一帧的出现次数
    for r in 0..n { if !info[r] { continue }
        let Some(ps) = pos.get(&cur[r]) else { continue }; if ps.len() > cfg.max_dup { continue }
        let w = 1.0 / ps.len() as f64;
        for &p in ps { let d = p as i32 - r as i32; if d != 0 { *votes.entry(d).or_insert(0.0) += w } }
    }
    // 排序后取第一名 d1；第二名只看离第一名 ≥3 像素的：小数像素滚动会让一部分条目平移 d、另一部分 d±1，是同一次滚动
    let s2 = v.iter().find(|(d, _)| (d - d1).abs() > 2).map_or(0.0, |x| x.1);
    if s1 < cfg.margin * s2 { return None }
    let (m, t) = score(prev, cur, info, d1);
    // 刚注入过滚动：位移很可能发生，只是实际量和预期差得多或有一部分行还在加载，比例按放宽的算
    let fits = if expected.is_some() { ok_exp(m, t) && s1 >= 2.0 * s2 } else { ok(m, t) };
    fits.then_some(Shift { dy: d1, matched: m, total: t })
}
```

符号：`dy = p − r`（上一帧行号 − 本帧行号）。mm1 的 `s = r − r0`，**二者相反**；适配层 `s = −dy`。

调用方式的关键一行（lit-scroll §2.4）：**只拿“和上一帧同位置不同”的行当证据**——吸顶的行不动，不该拖低匹配比例。

```rust
let ev: Vec<bool> = (0..rh).map(|i| info[i] && ch[i] != prev_h[i]).collect();
detect_shift(&prev_h, &ch, &ev, expect, &cfg)
```

### 4.2 认不出位移时按住（N6.3 的判据）[lit-scroll §2.4]

```rust
} else if expect.is_some() && shift_like(&info, &ch, &prev_h) && now_ms - hold_since < hold_ms {
    // 注入了滚动、画面也变了，但认不出位移：多半是缩略图 / 异步内容还在加载的中间帧。
    // 这一帧不当“上一帧”、不写任何东西，等稳定帧
    // （拿中间帧当基准会让后面的位移全认不出，连锁换页；认不出位移就当原地变化写画布则会把整屏错位写进画布）
    hold = true;
}
```

在 mm1 里对应：`encode()` 返回 `(None, Some(cur))` 且**不 `commit`**，下一帧仍对“最后发出的帧”求差——A 的画面保持上一次发出的状态，正确性不受影响。

### 4.3 精确滚轮公式与因子学习 [v2 `rd/src/heuristics.rs:49-58`]

```rust
/// 要滚 n 像素（内容上移为正），注入的 AXIS_VSCROLL 轴值。factor = 每格像素数。Android 的滚轮向下（内容上移）是负轴值。
pub fn wheel_axis(n: i64, factor: f64) -> f64 { if n == 0 { 0.0 } else { -(n.signum() as f64) * (n.abs() as f64 + 0.5) / factor } }

/// 因子学习：注入 asked 像素实际（精确对齐后）只走了 got 像素 → 修正每格像素数。只在两者同号且都不小时更新，并平滑。
pub fn learn_factor(factor: f64, asked: i64, got: i64) -> f64 {
    if asked.signum() != got.signum() || asked.abs() < 32 || got.abs() < 16 { return factor }
    let f = factor * (asked.abs() as f64 + 0.5) / (got.abs() as f64 + 0.5);
    (factor * 0.5 + f * 0.5).clamp(16.0, 4096.0)
}
```

`got` 来自 `find_motion` 认出的位移（像素为真），不是来自注入值。

## 5. Palette 格式 [v2 `rd/src/lit.rs`，N5 之后评估]

```
Palette：[n u16 LE][esc u8][调色板 RGB × n][token 流字节数 u32][token 流][RUN 索引流][转义像素 RGB…]，整体过 zstd
  n ≤ 256 无转义；否则 n = 255，索引 255 表示“转义”（该像素 RGB 从末尾转义区顺序取）
  调色板按亮度排序（索引相邻 = 颜色相近，zstd 更容易压）
  token = varint v，len = (v>>1)+1：v&1 = 0 → RUN（从索引流取 1 字节，len 个像素同一索引）；
                                  v&1 = 1 → COPY_ABOVE（len 个像素照抄上一行同列，首行不能用）；token 不跨行
  两条流（token / 索引）分开存，zstd 压得更好
Residual：RGB 去相关（G, R−G, B−G）后每通道平面做 Paeth 预测，三个平面依次拼接，过 zstd
```

mm1 的 `xform`（通道去相关 + 行差分）对照片 −30%，与 Residual 同类；N5 之后的消融决定谁留。

## 6. 设置还原看门狗 [v2 `host-adb/src/Settings.kt`，N3.1]

```kotlin
// 先写盘再改：restore.json 里 JSON null 表示原来没设置过该项（还原时 delete）
val orig = JSONObject(); for (k in KEYS) orig.put(k, get(k) ?: JSONObject.NULL)
restoreFile.writeText(orig.toString())
startWatchdog()
put("window_animation_scale", "0"); put("transition_animation_scale", "0")
put("animator_duration_scale", animator); put("disable_window_blurs", "1")

// 看门狗：一个 sh 循环，host 死了（含 kill -9）1–2 秒内还原；restore.json 消失 = 已正常还原，看门狗自己退出
"""#!/system/bin/sh
PID=$1; F=<restore.json>
while kill -0 $PID 2>/dev/null && [ -f $F ]; do sleep 0.5; done
[ -f $F ] || exit 0
(sed 's/[{}"]//g; s/,/\n/g' $F; echo) | while IFS=: read k v; do
  [ -z "$k" ] && continue
  if [ "$v" = null ]; then settings delete global $k; else settings put global $k $v; fi
done
rm -f $F
"""
// 启动：Runtime.getRuntime().exec(arrayOf("sh","-c","setsid nohup sh <watchdog.sh> <pid> >/dev/null 2>&1 &"))
```

合并 mm1 `Anim` 时：多实例引用计数（`anim.users/<端口>`）放在“是否真的还原”的判断前——只有最后一个释放的实例才还原，且看门狗读到 `restore.json` 时也要先看是否还有**活着的**其他实例。

## 7. 租约（e2e 与 `dev.sh` 的占用守卫）[v2]

### 7.1 Kotlin 端 `gate`（`host-adb/src/Debug.kt:50-84`，核心规则）

```kotlin
"lease" -> {
    val h = holder
    if (h != null && h !== c && !r.optBoolean("force") && !idle(h)) return err("busy: 会话正被 ${h.owner} 驱动").put("busy", true).put("lease", leaseInfo())
    if (h != null && h !== c) lostBy[h.id] = r.optString("owner", "?")      // 被抢占：原持有者之后的驱动命令收到 lost
    c.owner = …; c.idleMs = r.optLong("idle_ms", 0); c.last = now
    holder = c; …
}
"release" -> { if (holder === c) holder = null; return ok() }
"lease_info" -> return ok().put("lease", leaseInfo()).put("viewer", session?.active == true)
// 只有 DRIVE 集合里的命令（open/close/tap/swipe/touch/wheel/back/key/text/…）受租约约束；租约绑在 TCP 连接上，断开即释放
```

mm2 里 `viewer` 字段不能再来自 Kotlin 的 `Session`（mm2 没有它）：新增 `Native.viewerActive(): Boolean` 问 Rust host 有没有查看端连接 / 会话在跑。

### 7.2 Node 客户端 [v2 `e2e/lib/host.mjs`]

```js
const h = await new Host(7702).connect()
await h.lease(ownerName('replay'), { force: false, waitMs: +(process.env.HJ_LEASE_WAIT_MS ?? 0) })   // 别人持有：等 waitMs，仍不行就抛错，不抢
// 人工录制器才用 { force: true }
```

### 7.3 `dev.sh` 的占用守卫 [v2 `dev.sh` `in_use()`]

`stop` / 重启前问调试口 `lease_info`：有持有者且没闲置、或有查看端连接、或录制器有未保存草稿 → 拒绝，除非 `--force`。端口归属用 `ss -ltnpH "sport = :$port"` 查，被别的进程占着就报出占用者而不是杀。

## 8. WebTransport 开流 [v2 `host-net/src/net.rs:83-140`，wtransport 0.7]

```rust
let (mut ctl_send, mut ctl_recv) = conn.accept_bi().await?;           // A 先开 ctl，先发 Hello
/* 读 Hello（10 s 超时）→ 校验 version / token → 新连接顶掉旧连接（旧的先收到 Replaced，300 ms 后关） */
let mut tx_send = conn.open_uni().await?.await?;                      // B→A 单向流：frames
ctl_send.set_priority(10); tx_send.set_priority(0);                   // ctl 的优先级高于 frames
// 上行：A 开的 up 单向流 + ctl 同一个处理函数
// 端点：Endpoint::server(ServerConfig::builder().with_bind_address(addr).with_custom_transport(identity, tc).build())
//       tc = QuicTransportConfig::default().initial_mtu(1200).mtu_discovery_config(None)
//              .keep_alive_interval(Some(5 s)).max_idle_timeout(Some(30 s))      // Tailscale MTU 1280
```
