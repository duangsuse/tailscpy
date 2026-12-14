//! 活镜 mm1 查看器（WASM，无 wasm-bindgen）。
//!
//! 分工：**协议编解码、帧解码、输入编码、脏矩形统计、0px 自检**都在这里；
//! 页面里的 JS（`web/hj.js`）只做 I/O：WebSocket 收发、canvas 贴图、指针事件、面板 DOM。
//!
//! 与旧版（`viewer/`）的差别：
//! - **没有合成层调试**：只保留只读的层列表（`hj_debug(0)` → `Res::LayerList`）与 `r` 键的"每帧操作"线框；
//!   层开关、层导出、层归属全部去掉（协议侧也删了 blob 通道）。
//! - 导出符号精简（见文件末尾的清单），JS 侧相应变短。
//! - 字面量编码器多了 `Lit::ZstdXform`（zstd + 可逆变换），握手时要报上去。

use std::cell::RefCell;

mod smooth;

use hjvc::Decoder;
use hj_proto::frame as fmsg;
use hj_proto::wire::{self, stream};
use hj_proto::*;

/// FRAME_REF 的历史环（含当前画面）。每帧 w×h×4 字节；1080×2400 ≈ 10MB，手机上别开太大。
const HIST: usize = 4;

/// 返回给 JS 的事件位。
pub mod flag {
    pub const FRAME: u32 = 1; // 画面有变化，dirty 可用
    pub const WELCOME: u32 = 2;
    pub const OPENED: u32 = 4;
    pub const APPS: u32 = 8;
    pub const ERROR: u32 = 16; // status 里是原因
    pub const CLOSED: u32 = 32; // B 端结束了会话/拒绝
    pub const LAYERS: u32 = 64; // 只读层列表更新
    pub const STACK: u32 = 128; // Activity 栈深度变了
    pub const CLIP: u32 = 256; // 收到 B 的剪贴板文字（`hj_clip_ptr/len`）
}

struct Viewer {
    dec: Option<Decoder>,
    out: Vec<u8>,
    sid: Sid,
    rid: Rid,
    verify: bool,
    events: Vec<Input>,
    status: String,
    apps: String,
    /// 最近一次 `Res::Clip`（B 剪贴板里的文字）。
    clip: String,
    fid: Fid,
    hash: u64,
    frames: u32,
    resyncing: bool,
    /// `?rndr=` 不是 hjvc：帧载荷由页面（WebCodecs）解码，wasm 只记账、不解码、不校验（见 `hj_set_opaque`）。
    opaque: bool,
    seen: Fid,
    /// 层列表：每行 `idx\tname\ton\tpx\trects`。
    layers: String,
    stack_depth: u32,
    stack_top: String,
    /// 这条连接是不是"要的"（被踢掉 / 会话结束后置 0 → 不再自动重连）。
    want: bool,
    pred: Pred,
    /// §4B 显示端滚动平滑（touch 拖动 / 惯性；滚轮仍走 `pred`）。
    smooth: smooth::Smooth,
}

/// S4 重投影（只是显示层，不进任何缓存、不进哈希账）：滚轮发出去后 A 立即把滚动带按「还在路上的位移」平移显示。
/// 预测原点 = B 帧带来的当前内容原点 + 最近 `lat` ms 内发出的滚轮位移。更早的输入应当已经体现在 B 的帧里；
/// 没体现（到头了、App 不跟手）就不再预测它，偏移在 `lat` 内自己衰减到 0 = 回弹。不需要猜 B 什么时候停。
struct Pred {
    on: bool,
    active: bool,
    epoch: u32,
    /// (发出时刻 ms, dy)
    recent: std::collections::VecDeque<(f64, f64)>,
    lat: f64,
    /// 增益：最近 400 ms 里 B 原点实际走的 / 对应（早 lat）的输入位移。到头了 → 0，预测自己关掉；跟手 → ≈1。
    /// 按方向分开（[往下, 往上]）：一端到头不影响反方向
    gain: [f64; 2],
    /// (时刻, B 原点) —— 原点变了才记
    origins: std::collections::VecDeque<(f64, i64)>,
    /// 最近 1 s 的全部滚轮输入（算增益用；`recent` 只留在途的）
    inputs: std::collections::VecDeque<(f64, f64)>,
    view: Vec<u32>,
    /// 最近一次 `hj_view` 的偏移与占位行数（HUD / 测试用）
    d: i64,
    miss: u32,
}

thread_local! {
    static V: RefCell<Viewer> = const { RefCell::new(Viewer {
        dec: None, out: Vec::new(), sid: 0, rid: 0, verify: false, events: Vec::new(),
        status: String::new(), apps: String::new(), clip: String::new(), fid: 0, hash: 0, frames: 0,
        resyncing: false, opaque: false, seen: 0, layers: String::new(), stack_depth: 0, stack_top: String::new(), want: true,
        pred: Pred { on: true, active: false, epoch: 0, recent: std::collections::VecDeque::new(), lat: 80.0, gain: [1.0, 1.0], origins: std::collections::VecDeque::new(), inputs: std::collections::VecDeque::new(), view: Vec::new(), d: 0, miss: 0 },
        smooth: smooth::Smooth::new(),
    }) };
}

fn with<R>(f: impl FnOnce(&mut Viewer) -> R) -> R {
    V.with(|v| f(&mut v.borrow_mut()))
}

/// 返回的指针在 WASM 线性内存里，JS 侧要立刻用完（内存增长会让旧视图失效）。
fn bytes<'a>(p: *const u8, n: usize) -> &'a [u8] {
    unsafe { std::slice::from_raw_parts(p, n) }
}

fn text(p: *const u8, n: usize) -> String {
    String::from_utf8_lossy(bytes(p, n)).into_owned()
}

impl Viewer {
    fn queue(&mut self, tag: u8, body: Vec<u8>) {
        self.out.extend_from_slice(&(body.len() as u32 + 1).to_le_bytes());
        self.out.push(tag);
        self.out.extend_from_slice(&body);
    }

    fn ctl(&mut self, m: &ClientMsg) {
        self.queue(stream::CTL, wire::encode(m).unwrap());
    }

    fn up(&mut self, u: &Up) {
        self.queue(stream::UP, wire::encode(u).unwrap());
    }

    fn req(&mut self, req: Req) {
        self.rid += 1;
        let rid = self.rid;
        self.ctl(&ClientMsg::Req { rid, req });
    }

    /// 每个 JS tick 一次：把攒下的触摸/手势合成一条 `InputFrame`（20B/条，合批更划算）。
    fn flush_input(&mut self) {
        if self.events.is_empty() || self.sid == 0 {
            self.events.clear();
            return;
        }
        let ev = std::mem::take(&mut self.events);
        let f = InputFrame { sid: self.sid, seen: self.seen, ev };
        self.up(&Up::Input(f));
    }

    fn on_server(&mut self, m: ServerMsg) -> u32 {
        match m {
            ServerMsg::Welcome(w) => {
                self.status = format!("已连接 {}（sdk {}）", w.host, w.sdk);
                flag::WELCOME
            }
            ServerMsg::Reject(r) => {
                self.status = format!("被拒绝：{:?}（B 端版本 {}）", r.reason, r.version);
                flag::ERROR | flag::CLOSED
            }
            ServerMsg::Res { res: Ok(Res::Opened(o)), .. } => {
                self.sid = o.sid;
                self.stack_depth = 0;
                self.stack_top.clear();
                self.status = format!("会话 {} 已打开 {}x{}", o.sid, o.display.w, o.display.h);
                flag::OPENED
            }
            ServerMsg::Res { res: Ok(Res::Apps(a)), .. } => {
                self.apps = a.iter().map(|x| x.pkg.as_str()).collect::<Vec<_>>().join("\n");
                flag::APPS
            }
            ServerMsg::Res { res: Ok(Res::LayerList(l)), .. } => {
                self.layers = l.iter().map(|i| format!("{}\t{}\t{}\t{}\n", i.idx, i.name, i.px, i.rects)).collect();
                flag::LAYERS
            }
            ServerMsg::Res { res: Ok(Res::Clip(t)), .. } => {
                self.clip = t;
                flag::CLIP
            }
            ServerMsg::Res { res: Err(f), .. } => {
                self.status = format!("请求失败：{:?} {}", f.code, f.msg);
                flag::ERROR
            }
            ServerMsg::Ev(Event::Session { state: SessionState::Ended(_), .. }) => {
                // 会话被结束（多半是另一个客户端接管了）：不要再自动重连，否则两边互相踢
                self.want = false;
                self.status = "会话已结束（可能被另一个客户端接管）".into();
                flag::CLOSED
            }
            ServerMsg::Ev(Event::Stack { depth, top, .. }) => {
                self.stack_depth = depth as u32;
                self.stack_top = top;
                flag::STACK
            }
            ServerMsg::Ev(Event::Fault { code, msg, .. }) => {
                self.status = format!("B 端报告：{code:?} {msg}");
                flag::ERROR
            }
            _ => 0,
        }
    }

    fn on_frame(&mut self, b: &[u8]) -> u32 {
        let Some((fid, flags, epoch, origin, ops)) = fmsg::parse(b) else {
            self.status = "帧消息过短".into();
            return flag::ERROR;
        };
        let Some(dec) = self.dec.as_mut() else { return 0 };
        if flags & fmsg::RESET != 0 {
            self.resyncing = false;
        } else if self.resyncing {
            return 0; // 已请求重发：丢掉在途的旧流，等带 RESET 的那条
        }
        if self.opaque {
            // 页面自己解码：这里只记 fid / 帧数；确认（Shown）由页面在解码完成后调 `hj_shown`
            self.fid = fid;
            self.seen = fid;
            self.frames += 1;
            return flag::FRAME;
        }
        if let Err(e) = dec.dec(hjvc::Packet { epoch, origin, ops, reset: flags & fmsg::RESET != 0 }) {
            // 画面与 B 的镜像已经失步：请求整屏重发，在 RESET 到达前忽略后续帧
            self.status = format!("解码失败（{e}），已请求重发整屏");
            self.resyncing = true;
            let sid = self.sid;
            self.req(Req::Resync { sid, what: Resync::Frame });
            return flag::ERROR;
        }
        let changed = dec.dirty.is_some();
        let h = if self.verify { Some(dec.hash()) } else { None };
        self.fid = fid;
        self.seen = fid;
        self.frames += 1;
        if let Some(h) = h {
            self.hash = h;
            let sid = self.sid;
            self.up(&Up::Verify(Verify { sid, fid, hash: h }));
        }
        if changed {
            flag::FRAME
        } else {
            // 画面没变的帧（只有登记 / 删池之类）JS 不会画、也就不会调 hj_shown：这里直接确认，否则 B 的在途计数只增不减，攒够 3 条就卡死
            let sid = self.sid;
            self.up(&Up::Shown(Shown { sid, fid, t: 0, decode_us: 0 }));
            0
        }
    }
}

// ───────────── 导出给 JS 的 C ABI ─────────────

#[unsafe(no_mangle)]
pub extern "C" fn hj_alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `p`/`n` 必须是 `hj_alloc(n)` 返回的。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_free(p: *const u8, n: usize) {
    drop(unsafe { Vec::from_raw_parts(p as *mut u8, 0, n.max(1)) });
}

/// verify=1：每应用一帧就把帧缓冲哈希发给 B 对照（验收用，手机上会多花几毫秒）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_init(verify: u32) {
    with(|v| {
        v.verify = verify != 0;
        v.out.clear();
    });
}

/// token 是 32 字节（hj_alloc 的缓冲）。
///
/// # Safety
/// `token` 必须是 `hj_alloc` 出来的、至少 32 字节的缓冲；`name` 指向 `name_len` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_hello(token: *const u8, name: *const u8, name_len: usize) {
    let mut t = [0u8; 32];
    t.copy_from_slice(unsafe { std::slice::from_raw_parts(token, 32) });
    let name = text(name, name_len);
    with(|v| {
        v.ctl(&ClientMsg::Hello(Hello {
            version: VERSION,
            token: t,
            name,
            caps: Caps { video: vec![], lit: vec![Lit::Zstd, Lit::ZstdXform, Lit::ZstdDelta, Lit::Jpeg], datagram: false },
        }))
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_list_apps() {
    with(|v| v.req(Req::ListApps));
}

/// 打开会话：虚拟屏 w×h（设备像素，查看器不缩放）。同时建好解码器。
///
/// # Safety
/// `pkg` 指向 `pkg_len` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_open(pkg: *const u8, pkg_len: usize, w: u32, h: u32, dpi: u32, fps: u32) {
    let pkg = text(pkg, pkg_len);
    with(|v| {
        v.dec = Some(Decoder::new(w as usize, h as usize, HIST));
        v.sid = 0;
        v.frames = 0;
        v.resyncing = false;
        v.req(Req::OpenSession(OpenSession {
            pkg,
            user: 0,
            display: Display { w: w as u16, h: h as u16, dpi: dpi as u16 },
            fps_cap: fps as u8,
            resume: None,
        }));
    });
}

/// 处理一条 WS 消息（含通道标签）。返回 `flag::*` 位集。
///
/// # Safety
/// `p` 指向 `n` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_on_message(p: *const u8, n: usize) -> u32 {
    let b = bytes(p, n);
    let Some((&tag, body)) = b.split_first() else { return 0 };
    with(|v| match tag {
        stream::CTL => match wire::decode::<ServerMsg>(body) {
            Ok(m) => v.on_server(m),
            Err(e) => {
                v.status = format!("控制消息解码失败：{e}");
                flag::ERROR
            }
        },
        stream::FRAMES => v.on_frame(body),
        _ => 0,
    })
}

/// JS 把一帧贴到 canvas 之后调：回 Shown（B 据此做背压）。
/// `?rndr=` 不是 hjvc 时调用：之后的帧消息不进 `hjvc::Decoder`，由 JS 取载荷解码。
#[unsafe(no_mangle)]
pub extern "C" fn hj_set_opaque(on: u32) {
    with(|v| v.opaque = on != 0);
}

/// 页面读回的 RGBA 画布像素（`w` 由会话尺寸给定）的帧哈希：与 B 的 `hjvc::frame_hash` 同一口径。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_frame_hash_rgba(p: *const u8, n: usize, w: u32) -> u64 {
    let b = bytes(p, n);
    let px: Vec<u32> = b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    hjvc::frame_hash(&px, w as usize)
}

/// opaque 模式下由页面回报一帧的校验哈希（hjvc 模式 wasm 自己算）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_send_verify(fid: u32, hash: u64) {
    with(|v| {
        if v.sid != 0 {
            let u = Up::Verify(Verify { sid: v.sid, fid, hash });
            v.up(&u);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_shown(t_ms: u32, decode_us: u32) {
    with(|v| {
        if v.sid != 0 {
            let u = Up::Shown(Shown { sid: v.sid, fid: v.fid, t: t_ms, decode_us });
            v.up(&u);
        }
    });
}

// ───────────── 输入 ─────────────

/// phase: 0 Down 1 Move 2 Up 3 Cancel
#[unsafe(no_mangle)]
pub extern "C" fn hj_touch(phase: u32, id: u32, x: f32, y: f32, pressure: u32, t_ms: u32) {
    with(|v| {
        v.events.push(Input::Touch(Touch { id: id as u8, phase: Phase::from_u8(phase), x, y, pressure: pressure as u8, t: t_ms }));
    });
}


#[unsafe(no_mangle)]
pub extern "C" fn hj_wheel(x: f32, y: f32, dx: f32, dy: f32, t_ms: u32) {
    with(|v| {
        v.events.push(Input::Wheel(Wheel { at: Pt { x, y }, dx, dy, t: t_ms }));
        let Some(dec) = v.dec.as_ref() else { return };
        let p = &mut v.pred;
        if !p.on || dec.band().is_none() {
            return;
        }
        if !p.active || p.epoch != dec.epoch() {
            p.active = true;
            p.recent.clear();
            p.inputs.clear();
            p.origins.clear();
            if p.epoch != dec.epoch() {
                p.gain = [1.0, 1.0];
            }
            p.origins.push_back((t_ms as f64, dec.origin()));
            p.epoch = dec.epoch();
        }
        p.recent.push_back((t_ms as f64, dy as f64));
        p.inputs.push_back((t_ms as f64, dy as f64));
    });
}

/// S4：开 / 关重投影（页面面板）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_predict(on: u32, lat_ms: u32) {
    with(|v| {
        v.pred.on = on != 0;
        v.pred.active &= on != 0;
        if lat_ms > 0 {
            v.pred.lat = lat_ms as f64;
        }
    });
}

/// S4：此刻该显示的画面。返回 null = 没在预测，照常画帧缓冲；否则是 w×h 的 RGBA（滚动带已平移）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_view(now_ms: f64) -> *const u8 {
    with(|v| {
        let Some(dec) = v.dec.as_ref() else { return std::ptr::null() };
        let p = &mut v.pred;
        if !p.active {
            return smooth_view(v, now_ms);
        }
        if p.epoch != dec.epoch() || dec.band().is_none() {
            p.active = false;
            return std::ptr::null();
        }
        while p.recent.front().is_some_and(|&(t, _)| t < now_ms - p.lat) {
            p.recent.pop_front();
        }
        let o = dec.origin();
        if p.origins.back().is_none_or(|&(_, x)| x != o) {
            p.origins.push_back((now_ms, o));
        }
        while p.origins.len() > 1 && p.origins[1].0 < now_ms - 400.0 {
            p.origins.pop_front();
        }
        while p.inputs.front().is_some_and(|&(t, _)| t < now_ms - 1000.0) {
            p.inputs.pop_front();
        }
        // 增益：窗口 [now-400, now] 里 B 走的 vs 窗口 [now-400-lat, now-lat] 里发的
        let moved = (o - p.origins.front().map_or(o, |&(_, x)| x)) as f64;
        let sent: f64 = p.inputs.iter().filter(|&&(t, _)| t >= now_ms - 400.0 - p.lat && t < now_ms - p.lat).map(|&(_, dy)| dy).sum();
        if sent.abs() >= 50.0 {
            p.gain[(sent < 0.0) as usize] = (moved / sent).clamp(0.0, 1.2);
        }
        let fly: f64 = p.recent.iter().map(|&(_, dy)| dy).sum();
        let d = (p.gain[(fly < 0.0) as usize] * fly).round() as i64;
        if p.recent.is_empty() {
            p.active = false;
            p.d = 0;
            return std::ptr::null();
        }
        let (lo, hi) = dec.band().unwrap();
        let span = (hi - lo) as i64;
        let d = d.clamp(-span, span);
        let (w, _) = dec.size();
        // 占位：滚动带边缘那一行左侧的颜色（多半是列表底色）
        let edge = if d > 0 { hi - 1 } else { lo };
        let ph = dec.fb()[edge * w + 1];
        p.miss = dec.render_shift(d, &mut p.view, ph) as u32;
        p.d = d;
        p.view.as_ptr().cast()
    })
}

/// §4B：记一次真实提交（时刻 ms、当前内容原点、epoch）。页面在直接画这一帧之前调用。
#[unsafe(no_mangle)]
pub extern "C" fn hj_smooth_commit(now_ms: f64) {
    with(|v| {
        if let (Some(dec), false) = (v.dec.as_ref(), v.opaque) {
            let (o, e) = (dec.origin(), dec.epoch());
            v.smooth.commit(now_ms, o, e);
        }
    });
}

/// §4B：开 / 关滚动平滑（页面 `?smooth=1`）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_smooth(on: u32) {
    with(|v| {
        v.smooth.on = on != 0;
        if on == 0 {
            v.smooth.reset();
        }
    });
}

/// §4B：此刻是否该由 rAF 循环接管显示（在平滑地滚、且滚轮预测没在跑）。页面据此决定要不要开 `hj_view` 循环。
#[unsafe(no_mangle)]
pub extern "C" fn hj_smooth_armed(now_ms: f64) -> u32 {
    with(|v| (!v.pred.active && v.smooth.armed(now_ms)) as u32)
}

fn smooth_view(v: &mut Viewer, now_ms: f64) -> *const u8 {
    let Some(dec) = v.dec.as_ref() else { return std::ptr::null() };
    let sm = &mut v.smooth;
    sm.stat[8] += 1;
    let Some((back, dd)) = dec.prev_distinct() else {
        sm.active = false;
        return std::ptr::null();
    };
    if dec.band().is_none() {
        sm.active = false;
        return std::ptr::null();
    }
    let cur = dec.origin();
    let Some(d) = sm.target(now_ms, cur, cur - dd) else {
        sm.stat[9] += 1;
        return std::ptr::null();
    };
    let (lo, hi) = dec.band().unwrap();
    let (w, _) = dec.size();
    let edge = if d > 0 { hi - 1 } else { lo };
    let ph = dec.fb()[edge * w + 1];
    sm.miss = dec.render_between(d, back, dd, &mut sm.view, ph) as u32;
    sm.d = d;
    sm.view.as_ptr().cast()
}

/// S4：现在 B 的内容原点（预测误差统计用：预测原点 = 它 + 偏移）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_pred_origin() -> f64 {
    with(|v| v.dec.as_ref().map_or(0.0, |d| d.origin() as f64))
}

/// S4：最近一次 `hj_view` 的偏移（行）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_pred_d() -> i32 {
    with(|v| if v.pred.active { v.pred.d as i32 } else if v.smooth.active { v.smooth.d as i32 } else { 0 })
}

/// §4B 调试计数（trace 报告用）：0 armed 调用、1 armed 成功、2 提交数、3.. 失败原因（3 = 没开，4 = 变化不足两次，5 = 换向，6 = 太旧）、8 smooth_view 调用、9 smooth_view 返回 null。
#[unsafe(no_mangle)]
pub extern "C" fn hj_smooth_stat(i: u32) -> u32 {
    with(|v| v.smooth.stat[(i as usize).min(11)])
}

/// 最近一次显示偏移的前沿占位行数（trace 用；没在平滑 / 预测时 0）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_pred_miss() -> u32 {
    with(|v| if v.pred.active { v.pred.miss } else if v.smooth.active { v.smooth.miss } else { 0 })
}

/// kind: 0 Tap(x,y) 1 Swipe(x,y→a,b) 2 Scroll(x,y,dx=a,dy=b,ms) 3 Back
#[unsafe(no_mangle)]
pub extern "C" fn hj_gesture(kind: u32, x: f32, y: f32, a: f32, b: f32, ms: u32) {
    let g = match kind {
        0 => Gesture::Tap { at: Pt { x, y } },
        1 => Gesture::Swipe { from: Pt { x, y }, to: Pt { x: a, y: b }, ms: ms.max(50) as u16 },
        2 => Gesture::Scroll { at: Pt { x, y }, dx: a, dy: b, ms: ms.max(50) as u16 },
        _ => Gesture::Back,
    };
    with(|v| v.events.push(Input::Gesture(g)));
}

/// 键盘：`code` = Android KEYCODE_*，`meta` = Android META_*_ON 位。B 只放行白名单键码（`hj_session::keys`），其余回 `Event::Fault`。
#[unsafe(no_mangle)]
pub extern "C" fn hj_key(code: u32, down: u32, meta: u32, t_ms: u32) {
    with(|v| v.events.push(Input::Key(Key { code: code as u16, down: down != 0, meta: meta as u16, t: t_ms })));
}

/// 在 B 的焦点处输入一段 UTF-8 文字（IME 提交的内容 / 可打印字符）。
///
/// # Safety
/// `p` 指向 `n` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_text(p: *const u8, n: usize) {
    let t = text(p, n);
    with(|v| v.events.push(Input::Text(t)));
}

/// 把 B 的剪贴板设成这段 UTF-8 文字（和后面的按键在同一批输入里按序执行）。
///
/// # Safety
/// `p` 指向 `n` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hj_clip_set(p: *const u8, n: usize) {
    let t = text(p, n);
    with(|v| v.events.push(Input::Clip(t)));
}

/// 读 B 的剪贴板：应答到了 `hj_on_message` 返回 `flag::CLIP`，文字在 `hj_clip_ptr/len`。
#[unsafe(no_mangle)]
pub extern "C" fn hj_clip_get() {
    with(|v| {
        if v.sid != 0 {
            v.req(Req::ClipGet);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_clip_ptr() -> *const u8 {
    with(|v| v.clip.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_clip_len() -> usize {
    with(|v| v.clip.len())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_input_flush() {
    with(|v| v.flush_input());
}

// ───────────── 调试（只读） ─────────────

/// 记录每帧执行的操作矩形（`hj_oprects_*`），给 `r` 键线框用。
#[unsafe(no_mangle)]
pub extern "C" fn hj_trace(on: u32) {
    with(|v| {
        if let Some(d) = v.dec.as_mut() {
            d.set_hint(hjvc::DecodeHint::Trace(on != 0));
        }
    });
}

/// 最近一帧的操作矩形：u32 数组 [层,x,y,w,h]…；长度按 u32 个数。
#[unsafe(no_mangle)]
pub extern "C" fn hj_oprects_ptr() -> *const u32 {
    with(|v| v.dec.as_ref().map_or(std::ptr::null(), |d| d.ops_trace().as_ptr().cast()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_oprects_len() -> usize {
    with(|v| v.dec.as_ref().map_or(0, |d| d.ops_trace().len() * 5))
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_quality(q: u8) {
    with(|v| v.req(Req::Debug(DebugCmd::Quality(q))));
}

/// 只读层列表（0 = 列表）。旧版的开关/导出/归属都去掉了。
#[unsafe(no_mangle)]
pub extern "C" fn hj_layer_list() {
    with(|v| v.req(Req::Debug(DebugCmd::List)));
}

// ───────────── 读出 ─────────────

#[unsafe(no_mangle)]
pub extern "C" fn hj_out_ptr() -> *const u8 {
    with(|v| v.out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_out_len() -> usize {
    with(|v| v.out.len())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_out_clear() {
    with(|v| v.out.clear());
}

/// 当前帧缓冲（RGBA8，w×h×4）。每次变化后重新取：内存增长会让旧视图失效。
#[unsafe(no_mangle)]
pub extern "C" fn hj_fb_ptr() -> *const u8 {
    with(|v| v.dec.as_ref().map_or(std::ptr::null(), |d| d.fb().as_ptr().cast()))
}

/// 最近一帧触及的外接矩形：i = 0..4 → x0 y0 x1 y1。
#[unsafe(no_mangle)]
pub extern "C" fn hj_dirty(i: u32) -> u32 {
    with(|v| v.dec.as_ref().and_then(|d| d.dirty).map_or(0, |r| r[(i & 3) as usize]))
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_fid() -> u32 {
    with(|v| v.fid)
}

/// 当前帧缓冲的哈希（高/低 32 位）。不管 verify 开没开都现算，手机上要几毫秒，只在需要时调。
#[unsafe(no_mangle)]
pub extern "C" fn hj_fb_hash(hi: u32) -> u32 {
    with(|v| {
        let h = v.dec.as_ref().map_or(0, |d| d.hash());
        if hi != 0 { (h >> 32) as u32 } else { h as u32 }
    })
}

/// Activity 栈深度（1 = 根页面；0 = 还没收到）。新会话打开时清零。
#[unsafe(no_mangle)]
pub extern "C" fn hj_stack_depth() -> u32 {
    with(|v| v.stack_depth)
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_stack_top_ptr() -> *const u8 {
    with(|v| v.stack_top.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_stack_top_len() -> usize {
    with(|v| v.stack_top.len())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_status_ptr() -> *const u8 {
    with(|v| v.status.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_status_len() -> usize {
    with(|v| v.status.len())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_apps_ptr() -> *const u8 {
    with(|v| v.apps.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_apps_len() -> usize {
    with(|v| v.apps.len())
}

/// 当前的内容原点（屏幕第 0 行 = 内容第几行）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_origin() -> i64 {
    with(|v| v.dec.as_ref().map_or(0, |d| d.origin()))
}

/// 这条连接是不是"要的"（0 = 被踢掉/会话结束 → JS 不再自动重连）。
#[unsafe(no_mangle)]
pub extern "C" fn hj_want() -> u32 {
    with(|v| v.want as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_layers_ptr() -> *const u8 {
    with(|v| v.layers.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hj_layers_len() -> usize {
    with(|v| v.layers.len())
}
