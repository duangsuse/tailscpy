//! 会话层核心：连接、会话、输入、编码线程。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use hj_codec::{Encoder, layer, msg as fmsg};
use hj_proto::*;

use crate::capture::{Capture, Take};
use crate::iface::{Chan, OpenReq, Platform, Transport};
use crate::marks::{FrameMarks, Marks};
use crate::presets;
use crate::rec::Recorder;
use crate::stats::{Chain, FrameRec, Stats};

/// 未被 Shown 确认的帧超过这个数就暂停编码（A 端大帧解码要几十 ms，别让字节在队列里排队）。
const MAX_INFLIGHT: u32 = 3;

pub struct Config {
    /// None = 开发模式：不验令牌（只应绑回环，见 hj-host 的 JNI 启动参数 `dev`）。
    pub token: Option<Token>,
    /// 只允许这些包（用户限定的测试 App）。
    pub whitelist: Vec<String>,
    pub fps: u32,
    pub zstd_level: i32,
    pub hist: usize,
    pub sdk: u16,
    pub device: String,
}

pub struct Session {
    pub(crate) sid: Sid,
    pub(crate) w: usize,
    pub(crate) h: usize,
    fps: u32,
    stop: AtomicBool,
    resync: AtomicBool,
    /// 叫醒编码线程（resync 或调试命令到了）。
    poke: AtomicBool,
    debug: Mutex<VecDeque<DebugReq>>,
    pub(crate) pkg: String,
    /// 最近一次查到的 Activity 栈深度（0 = 未知）。编码线程每帧读一次，给精灵池里的页面打标签。
    depth: AtomicU32,
    /// 最近一次输入到达时的栈深度：输入开始时屏幕上那一页的深度（给被换掉的页面打标签，见 `Encoder::set_depth`）。
    depth_in: AtomicU32,
    sent_fid: AtomicU32,
    shown_fid: AtomicU32,
    ack: (Mutex<()>, Condvar),
    /// 最近发出的帧的哈希，等 A 的 Verify 对照。
    hashes: Mutex<VecDeque<(Fid, u64)>>,
}

impl Session {
    pub(crate) fn poke(&self, host: &Host) {
        self.poke.store(true, Release);
        host.cap.wake();
        // 编码线程可能正卡在背压等待里（A 还没确认的帧太多）：也要叫醒，否则 Resync / 调参永远处理不到
        self.ack.1.notify_all();
    }
}

enum Dbg {
    /// 只读层列表。
    List,
}

struct DebugReq {
    cmd: Dbg,
    conn: Arc<Conn>,
    rid: Rid,
}

pub struct Conn {
    id: u64,
    tr: Arc<dyn Transport>,
    authed: AtomicBool,
    pub(crate) sess: Mutex<Option<Arc<Session>>>,
    /// 客户端握手时声明能解的字面量编码（`Hello.caps.lit`）。
    lit_caps: Mutex<Vec<Lit>>,
}

impl Conn {
    pub fn id(&self) -> u64 {
        self.id
    }

    fn send(&self, chan: Chan, parts: &[&[u8]]) -> std::io::Result<()> {
        self.tr.send(chan, parts)
    }

    fn send_ctl(&self, m: &ServerMsg) {
        if let Ok(b) = wire::encode(m) {
            let _ = self.send(Chan::Ctl, &[&b]);
        }
    }
}

/// 调试面板的运行时调参（`GET/POST /tune`）：参数表由编码线程发布，改动经 `pending` 交给编码线程应用，`saved` 让新会话沿用。
#[derive(Default)]
pub(crate) struct Tune {
    /// 编码器的**默认**参数表（会话建立时的样子）。全局与分应用的覆盖都基于它算。
    pub(crate) base: Vec<hj_codec::Param>,
    /// 编码器当前生效的参数表（= base + 已应用的覆盖）。
    pub(crate) params: Vec<hj_codec::Param>,
    pub(crate) pending: Vec<(String, f64)>,
    /// 全局参数（所有 App 通用）。
    pub(crate) saved: Vec<(String, f64)>,
    /// **分应用的优化参数**：包名 → 参数覆盖。新会话开这个 App 时套用；页面按 App 调。
    pub(crate) by_app: HashMap<String, Vec<(String, f64)>>,
    pub(crate) want_shot: bool,
    /// 长截图结果：None = 还在等编码线程；Some(None) = 没有（还没滚动过）。
    pub(crate) shot: Option<Option<Vec<u8>>>,
    /// B 端长截图里"没记住"的行数（黑带），随图片一起告诉页面
    pub(crate) shot_gap: Option<usize>,
}

pub struct Host {
    pub cfg: Config,
    pub(crate) platform: Arc<dyn Platform>,
    pub cap: Capture,
    pub marks: Arc<Marks>,
    pub stats: Mutex<Stats>,
    pub(crate) tune: Mutex<Tune>,
    pub(crate) conn: Mutex<Option<Arc<Conn>>>,
    next_conn: AtomicU64,
    next_sid: AtomicU32,
    /// WebTransport 自签证书的 SHA-256（base64），页面用它固定证书（`GET /cert`）。
    pub qt_cert: Mutex<Option<String>>,
    /// 语料录制器（S0）：POST /rec/start?dir=… 开，/rec/stop 关
    pub(crate) rec: Mutex<Option<Recorder>>,
    /// 会话还没开时收到的 /rec/start：（目录, 场景名），下一个会话的编码线程起来时接手
    pub(crate) rec_pending: Mutex<Option<(String, String)>>,
    /// 最近一次录制的结果 JSON（会话先结束时 /rec/stop 返回它）
    pub(crate) rec_last: Mutex<String>,
    t0: Instant,
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn fail<T>(code: ErrCode, msg: impl Into<String>) -> Result<T, Failure> {
    Err(Failure { code, msg: msg.into() })
}

impl Host {
    pub fn new(cfg: Config, platform: Arc<dyn Platform>) -> Arc<Self> {
        let marks = Arc::new(Marks::new());
        Arc::new(Self {
            cfg,
            platform,
            cap: Capture::new(marks.clone()),
            marks,
            stats: Mutex::new(Stats::default()),
            tune: Mutex::new(Tune::default()),
            conn: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            next_sid: AtomicU32::new(1),
            qt_cert: Mutex::new(None),
            rec: Mutex::new(None),
            rec_pending: Mutex::new(None),
            rec_last: Mutex::new(String::new()),
            t0: Instant::now(),
        })
    }

    pub fn token(&self) -> Option<&Token> {
        self.cfg.token.as_ref()
    }

    pub(crate) fn start_rec(&self, dir: String, scenario: &str, w: usize, h: usize, pkg: &str) -> Result<(), String> {
        let meta = format!("{{\"pkg\":{pkg:?},\"scenario\":{scenario:?}}}");
        let r = Recorder::start(dir.into(), w, h, &meta).map_err(|e| e.to_string())?;
        if let Some(old) = self.rec.lock().unwrap().replace(r) {
            old.stop();
        }
        self.rec_last.lock().unwrap().clear();
        Ok(())
    }

    /// 结束录制；返回结果 JSON（同时存进 rec_last）。
    pub(crate) fn stop_rec(&self) -> Option<String> {
        let r = self.rec.lock().unwrap().take()?;
        let (f, d) = r.stop();
        let j = format!("{{\"frames\":{f},\"dropped\":{d}}}");
        *self.rec_last.lock().unwrap() = j.clone();
        Some(j)
    }

    fn now_ms(&self) -> u32 {
        self.t0.elapsed().as_millis() as u32
    }

    /// 平台层查到的 Activity 栈（深度 ≥ 1，栈顶 `包/类`）：记下、告诉编码线程（给登记进池的页面打标签），变了就通知 A。
    pub fn stack(&self, depth: u32, top: String) {
        let Some(conn) = self.conn.lock().unwrap().clone() else { return };
        let Some(s) = conn.sess.lock().unwrap().clone() else { return };
        {
            let mut st = self.stats.lock().unwrap();
            if st.stack == (depth, top.clone()) {
                return;
            }
            st.stack = (depth, top.clone());
        }
        s.depth.store(depth, Release);
        conn.send_ctl(&ServerMsg::Ev(Event::Stack { sid: s.sid, depth: depth.min(u16::MAX as u32) as u16, top }));
    }

    /// 传输层接入一条新连接（握手前）。
    pub fn connect(&self, tr: Arc<dyn Transport>) -> Arc<Conn> {
        Arc::new(Conn { id: self.next_conn.fetch_add(1, Relaxed), tr, authed: AtomicBool::new(false), sess: Mutex::new(None), lit_caps: Mutex::new(Vec::new()) })
    }

    /// 连接断开（读线程退出）：关会话、释放连接。
    pub fn disconnect(&self, conn: &Arc<Conn>) {
        self.kill(conn);
    }

    fn close_session(&self, conn: &Conn) {
        if let Some(s) = conn.sess.lock().unwrap().take() {
            s.stop.store(true, Release);
            s.ack.1.notify_all();
            self.cap.wake();
            self.platform.close();
            eprintln!("[hj] 会话 {} 关闭", s.sid);
        }
    }

    fn kill(&self, conn: &Arc<Conn>) {
        self.close_session(conn);
        conn.tr.close();
        let mut c = self.conn.lock().unwrap();
        if c.as_ref().is_some_and(|x| x.id == conn.id) {
            *c = None;
        }
    }

    /// 传输层收到一条消息（1 字节通道标签 + 载荷）。返回 false = 关连接。
    pub fn on_message(self: &Arc<Self>, conn: &Arc<Conn>, b: &[u8]) -> bool {
        let Some((&tag, body)) = b.split_first() else { return true };
        match tag {
            wire::stream::CTL => {
                let Ok(m) = wire::decode::<ClientMsg>(body) else { return false };
                self.ctl(conn, m)
            }
            wire::stream::UP => {
                if !conn.authed.load(Acquire) {
                    return false;
                }
                let Ok(u) = wire::decode::<Up>(body) else { return false };
                self.up(conn, u);
                true
            }
            _ => true,
        }
    }

    fn ctl(self: &Arc<Self>, conn: &Arc<Conn>, m: ClientMsg) -> bool {
        match m {
            ClientMsg::Hello(h) => {
                if h.version != VERSION {
                    conn.send_ctl(&ServerMsg::Reject(Reject { reason: RejectReason::Version, version: VERSION }));
                    return false;
                }
                if self.cfg.token.as_ref().is_some_and(|t| !ct_eq(&h.token, t)) {
                    conn.send_ctl(&ServerMsg::Reject(Reject { reason: RejectReason::Token, version: VERSION }));
                    return false;
                }
                // 新连接顶掉旧连接：adb 转发后的半开 TCP 可能很久不断，Busy 会把自己锁在外面。
                // 先告诉旧连接"会话结束了"再关它：A 端收到这个事件就不自动重连（否则两边互相踢）。
                let old = self.conn.lock().unwrap().replace(conn.clone());
                if let Some(o) = old {
                    eprintln!("[hj] 连接 {} 顶掉旧连接 {}", conn.id, o.id);
                    let sid = o.sess.lock().unwrap().as_ref().map(|s| s.sid).unwrap_or(0);
                    o.send_ctl(&ServerMsg::Ev(Event::Session { sid, state: SessionState::Ended(EndReason::Closed) }));
                    self.kill(&o);
                    *self.conn.lock().unwrap() = Some(conn.clone());
                }
                conn.authed.store(true, Release);
                *conn.lit_caps.lock().unwrap() = h.caps.lit.clone();
                eprintln!("[hj] 连接 {}：{}", conn.id, h.name);
                conn.send_ctl(&ServerMsg::Welcome(Welcome { version: VERSION, host: self.cfg.device.clone(), sdk: self.cfg.sdk, tier: Tier::Shell, host_ms: self.now_ms(), files: None }));
                true
            }
            _ if !conn.authed.load(Acquire) => false,
            ClientMsg::Ping { t } => {
                conn.send_ctl(&ServerMsg::Pong { t, host: self.now_ms() });
                true
            }
            ClientMsg::Req { rid, req: Req::Debug(d) } => {
                // 应答由编码线程发（要读它手里的编码器状态）
                let Some(s) = conn.sess.lock().unwrap().clone() else {
                    conn.send_ctl(&ServerMsg::Res { rid, res: fail(ErrCode::NoSession, "没有会话") });
                    return true;
                };
                let cmd = match d {
                    DebugCmd::List => Dbg::List,
                };
                s.debug.lock().unwrap().push_back(DebugReq { cmd, conn: conn.clone(), rid });
                s.poke(self);
                true
            }
            ClientMsg::Req { rid, req: Req::ClipGet } => {
                if conn.sess.lock().unwrap().is_none() {
                    conn.send_ctl(&ServerMsg::Res { rid, res: fail(ErrCode::NoSession, "没有会话") });
                    return true;
                }
                // 要等 Kotlin 读完剪贴板（几十毫秒，最长几秒）：别占着传输的读线程，应答由这个线程发
                let (host, conn) = (self.clone(), conn.clone());
                let spawned = std::thread::Builder::new().name("hj-clip".into()).spawn({
                    let conn = conn.clone();
                    move || {
                        let res = host.platform.clip_get().map(Res::Clip).map_err(|msg| Failure { code: ErrCode::Internal, msg });
                        conn.send_ctl(&ServerMsg::Res { rid, res });
                    }
                });
                if let Err(e) = spawned {
                    conn.send_ctl(&ServerMsg::Res { rid, res: fail(ErrCode::Internal, e.to_string()) });
                }
                true
            }
            ClientMsg::Req { rid, req } => {
                let res = self.request(conn, req);
                conn.send_ctl(&ServerMsg::Res { rid, res });
                true
            }
        }
    }

    fn request(self: &Arc<Self>, conn: &Arc<Conn>, req: Req) -> Result<Res, Failure> {
        match req {
            Req::ListApps => Ok(Res::Apps(self.cfg.whitelist.iter().map(|p| AppInfo { pkg: p.clone(), label: p.clone(), user: 0, icon: [0; 8] }).collect())),
            Req::OpenSession(o) => self.open_session(conn, o),
            Req::CloseSession { .. } => {
                self.close_session(conn);
                Ok(Res::Ok)
            }
            Req::Resync { what: Resync::Frame, .. } => match &*conn.sess.lock().unwrap() {
                Some(s) => {
                    s.resync.store(true, Release);
                    s.poke(self);
                    Ok(Res::Ok)
                }
                None => fail(ErrCode::NoSession, "没有会话"),
            },
            other => fail(ErrCode::Unsupported, format!("{:?} 尚未实现", std::mem::discriminant(&other))),
        }
    }

    fn open_session(self: &Arc<Self>, conn: &Arc<Conn>, o: OpenSession) -> Result<Res, Failure> {
        if !self.cfg.whitelist.contains(&o.pkg) {
            return fail(ErrCode::Denied, format!("{} 不在白名单", o.pkg));
        }
        let Display { w, h, dpi } = o.display;
        if !(64..=4096).contains(&w) || !(64..=4096).contains(&h) || !(80..=640).contains(&dpi) {
            return fail(ErrCode::BadRequest, "display 超出范围");
        }
        self.close_session(conn);
        let fps = if o.fps_cap == 0 { self.cfg.fps } else { o.fps_cap as u32 }.clamp(1, 120);
        self.cap.expect(w as usize, h as usize);
        let t = Instant::now();
        let display_id = self.platform.open(&OpenReq { w: w as u32, h: h as u32, dpi: dpi as u32, fps, pkg: o.pkg.clone() }).map_err(|m| Failure { code: ErrCode::NoApp, msg: m })?;
        let sid = self.next_sid.fetch_add(1, Relaxed) as Sid;
        let sess = Arc::new(Session {
            sid,
            w: w as usize,
            h: h as usize,
            fps,
            stop: AtomicBool::new(false),
            resync: AtomicBool::new(false),
            poke: AtomicBool::new(false),
            debug: Mutex::new(VecDeque::new()),
            pkg: o.pkg.clone(),
            depth: AtomicU32::new(0),
            depth_in: AtomicU32::new(0),
            sent_fid: AtomicU32::new(0),
            shown_fid: AtomicU32::new(0),
            ack: (Mutex::new(()), Condvar::new()),
            hashes: Mutex::new(VecDeque::new()),
        });
        *conn.sess.lock().unwrap() = Some(sess.clone());
        self.stats.lock().unwrap().new_session(w, h, fps, &o.pkg);
        eprintln!("[hj] 会话 {sid}：{} {w}x{h}@{dpi} display={display_id} fps≤{fps}（{}ms）", o.pkg, t.elapsed().as_millis());
        let (host, conn2) = (self.clone(), conn.clone());
        std::thread::Builder::new().name("hj-encode".into()).spawn(move || host.encode_loop(&conn2, &sess)).map_err(|e| Failure { code: ErrCode::Internal, msg: e.to_string() })?;
        Ok(Res::Opened(Opened { sid, resumed: false, display: o.display, resume: [0; 16] }))
    }

    fn up(&self, conn: &Arc<Conn>, u: Up) {
        let sess = conn.sess.lock().unwrap().clone();
        let Some(s) = sess else { return };
        match u {
            Up::Input(f) => {
                self.marks.input();
                if let Some(r) = self.rec.lock().unwrap().as_ref() {
                    r.event(Instant::now(), "input", &format!("\"n\":{}", f.ev.len()));
                }
                s.depth_in.store(s.depth.load(Acquire), Release);
                let mut st = self.stats.lock().unwrap();
                let mut refused = None;
                for ev in &f.ev {
                    match crate::keys::vet(ev) {
                        Ok(ev) => {
                            st.inputs += 1;
                            self.platform.inject(&ev);
                        }
                        Err(r) => refused = Some(r),
                    }
                }
                drop(st);
                // 被拦的按键 / 过长的文字：一批只回报一次（按住不放的键不会刷屏）
                if let Some((code, msg)) = refused {
                    conn.send_ctl(&ServerMsg::Ev(Event::Fault { sid: s.sid, code, msg }));
                }
            }
            Up::Shown(sh) => {
                s.shown_fid.fetch_max(sh.fid, AcqRel);
                s.ack.1.notify_all();
                if sh.t != 0 {
                    // t=0：查看器对「画面没变的帧」的纯确认，不进解码耗时统计
                    self.stats.lock().unwrap().shown(sh.decode_us);
                }
            }
            Up::Verify(v) => {
                let mut hs = s.hashes.lock().unwrap();
                while hs.front().is_some_and(|(f, _)| *f < v.fid) {
                    hs.pop_front();
                }
                match hs.front() {
                    Some(&(f, h)) if f == v.fid => {
                        let ok = h == v.hash;
                        self.stats.lock().unwrap().verify(v.fid, ok);
                        if !ok {
                            eprintln!("[hj] !!!!!! 0px 校验失败：帧 {} B 镜像哈希 {h:016x} ≠ A 帧缓冲 {:016x}", v.fid, v.hash);
                        }
                    }
                    _ => self.stats.lock().unwrap().verify_lost += 1,
                }
            }
            Up::Miss(_) => {}
        }
    }

    /// 当前会话（给 admin 用）。
    pub(crate) fn current_session(&self) -> Option<Arc<Session>> {
        self.conn.lock().unwrap().as_ref().and_then(|c| c.sess.lock().unwrap().clone())
    }

    /// 参数表：base（默认）+ 全局覆盖 + 该 App 的覆盖（`app` 非空时套上）。
    pub(crate) fn tune_json(&self, app: Option<&str>) -> String {
        let t = self.tune.lock().unwrap();
        let base = if t.base.is_empty() { &t.params } else { &t.base };
        let val_of = |k: &str| -> Option<f64> {
            // 分 App 覆盖 > 全局覆盖 > 预设
            let per_app = app.and_then(|a| t.by_app.get(a)).and_then(|o| o.iter().find(|(n, _)| n == k)).map(|(_, v)| *v);
            let global = t.saved.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
            let preset = app.and_then(|a| presets::PRESETS.iter().find(|(pkg, _)| *pkg == a)).and_then(|(_, kv)| kv.iter().find(|(n, _)| *n == k)).map(|(_, v)| *v);
            per_app.or(global).or(preset)
        };
        let ps: Vec<String> = base
            .iter()
            .map(|p| {
                let val = val_of(p.key).unwrap_or(p.val);
                format!("{{\"key\":{:?},\"label\":{:?},\"group\":{:?},\"val\":{},\"min\":{},\"max\":{},\"step\":{}}}", p.key, p.label, p.group, val, p.min, p.max, p.step)
            })
            .collect();
        format!("{{\"params\":[{}]}}", ps.join(","))
    }
}

// ───────────── 编码线程 ─────────────

struct Pump<'a> {
    host: &'a Arc<Host>,
    conn: &'a Arc<Conn>,
    s: &'a Arc<Session>,
    enc: Encoder,
    fid: u32,
    last_enc: Instant,
    /// 下一帧最早可以开始编码的时刻（帧率上限）。按**开始编码**的节拍推进：每取一帧 +1 个间隔，
    /// 但不早于“这帧开始 + 半个间隔”（来晚了不攒额度）。平均帧率严格 ≤ 上限，又能吃下采集抖动。
    /// 旧做法按编码**结束** + 间隔算：每帧周期 = 编码耗时 + 间隔，再被 60 Hz 采集量化成 2 个 vsync
    /// （真机拖动只有 ~40 fps、一半采到的帧在槽里被覆盖，编码慢 1 ms 就掉好几 fps）。
    next_at: Instant,
    /// 正在编码的这帧的 Kotlin→Rust 打点与编码开始时刻（非抓屏帧：全 0）。
    fm: FrameMarks,
    enc_start: u64,
}

impl Pump<'_> {
    /// 发一条帧消息并记统计。返回 false = 连接已断。
    fn send(&mut self, e: Option<hj_codec::Encoded>, flags: u8, cap_at: Instant, t_enc: Instant) -> bool {
        self.last_enc = Instant::now();
        let enc_us = (self.last_enc - t_enc).as_micros() as u32;
        let (ops, hash, st, origin, epoch) = match e {
            Some(e) => (e.ops, e.hash, e.stat, e.origin, e.epoch),
            None if flags != 0 => (Vec::new(), 0, Default::default(), 0, 0),
            None => return true,
        };
        let s = self.s;
        self.fid += 1;
        let fid = self.fid;
        {
            let mut hs = s.hashes.lock().unwrap();
            hs.push_back((fid, hash));
            while hs.len() > 64 {
                hs.pop_front();
            }
        }
        let t = Instant::now();
        s.sent_fid.store(fid, Release);
        let head = fmsg::frame(fid, flags, epoch, origin, &[]);
        if self.conn.send(Chan::Frames, &[&head, &ops]).is_err() {
            return false;
        }
        let send_us = t.elapsed().as_micros() as u32;
        let mk = &self.host.marks;
        let (now, fm) = (mk.now(), self.fm);
        let d = |a: u64, b: u64| a.saturating_sub(b) as u32;
        let queue_us = if fm.done != 0 { d(self.enc_start, fm.done) } else { 0 };
        // 输入链：只有「回调晚于注入」的帧才是输入引起的（之前的是在途的旧帧，不消耗这次输入）
        let mut chain = None;
        let t0 = mk.t0.load(Acquire);
        if t0 != 0 && fm.cb != 0 {
            let (dr, inj) = (mk.drained.load(Acquire), mk.injected.load(Acquire));
            if dr >= t0 && inj >= dr && fm.cb >= inj {
                chain = Some(Chain { drain: d(dr, t0), inject: d(inj, dr), render: d(fm.cb, inj), acq: d(fm.sub, fm.cb), copy: d(fm.done, fm.sub), queue: queue_us, enc: enc_us, send: send_us, total: d(now, t0) });
                mk.t0.store(0, Release);
            }
        }
        let pool = self.enc.pool_stats();
        let segments = self.enc.canvas_segments();
        let mut stats = self.host.stats.lock().unwrap();
        stats.pool = pool;
        stats.segments = segments;
        stats.frame(FrameRec {
            fid,
            t_us: now,
            bytes: ops.len() as u32 + 6,
            enc_us,
            send_us,
            cap_to_sent_us: cap_at.elapsed().as_micros() as u32,
            acq_us: d(fm.sub, fm.cb),
            copy_us: d(fm.done, fm.sub),
            queue_us,
            chain,
            st,
        });
        true
    }

    /// 应用调试面板排队的参数改动、做长截图，并发布最新参数表。
    fn apply_tune(&mut self) {
        let (pending, want) = {
            let mut t = self.host.tune.lock().unwrap();
            (std::mem::take(&mut t.pending), std::mem::take(&mut t.want_shot))
        };
        for (k, v) in pending {
            if self.enc.set_param(&k, v) {
                eprintln!("[hj] 调参 {k} = {v}");
            }
        }
        let gap = want.then(|| self.enc.long_shot().map(|l| l.gap)).flatten();
        let shot = want.then(|| self.enc.long_shot().and_then(|l| long_shot_png(&l).ok()));
        let mut t = self.host.tune.lock().unwrap();
        if shot.is_some() {
            t.shot = shot;
            t.shot_gap = gap;
        }
        t.params = self.enc.params();
    }

    fn layer_list(&self) -> Vec<LayerInfo> {
        let snap = self.enc.snapshot();
        let counts = snap.counts();
        (0..layer::N as u8)
            .map(|l| LayerInfo {
                idx: l,
                name: layer::NAMES[l as usize].into(),
                kind: if layer::is_sprite(l) { Layer::Sprite } else { Layer::Layout },
                px: counts[l as usize],
                rects: snap.rects_of(l).len() as u32,
            })
            .collect()
    }

    /// 处理调试命令队列。
    fn debug(&mut self) {
        loop {
            let Some(req) = self.s.debug.lock().unwrap().pop_front() else { return };
            let res: Result<Res, Failure> = match req.cmd {
                Dbg::List => Ok(Res::LayerList(self.layer_list())),
            };
            req.conn.send_ctl(&ServerMsg::Res { rid: req.rid, res });
        }
    }
}

fn long_shot_png(l: &hj_codec::LongShot) -> Result<Vec<u8>, png::EncodingError> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, l.w as u32, l.h as u32);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    e.write_header()?.write_image_data(hj_codec::as_bytes(&l.px))?;
    Ok(out)
}

impl Host {
    fn encode_loop(self: &Arc<Self>, conn: &Arc<Conn>, s: &Arc<Session>) {
        let srv = self;
        let mut layer_tick = 0u32;
        // 图片类字面量的可逆变换要客户端支持（握手时声明 Lit::ZstdXform）
        let (xform, delta, jpeg) = {
            let caps = conn.lit_caps.lock().unwrap();
            (caps.contains(&Lit::ZstdXform), caps.contains(&Lit::ZstdDelta), caps.contains(&Lit::Jpeg))
        };
        let mut cfg = presets::base_config(srv.cfg.hist, srv.cfg.zstd_level, xform, delta);
        cfg.jpeg_ok = jpeg;
        let enc = Encoder::new(s.w, s.h, cfg);
        let interval = Duration::from_micros(1_000_000 / s.fps as u64);
        let mut p = Pump { host: srv, conn, s, enc, fid: 0, last_enc: Instant::now() - interval, next_at: Instant::now(), fm: FrameMarks::default(), enc_start: 0 };
        // 参数：预设（按 App） → 全局覆盖 → 分 App 覆盖（用户显式设的优先）
        {
            let mut t = srv.tune.lock().unwrap();
            t.base = p.enc.params(); // 默认值（还没套任何覆盖）
            for (k, v) in presets::preset_for(&s.pkg) {
                t.pending.retain(|(n, _)| *n != k);
                t.pending.push((k, v));
            }
            for (k, v) in t.saved.clone() {
                t.pending.retain(|(n, _)| *n != k);
                t.pending.push((k, v));
            }
            if let Some(over) = t.by_app.get(&s.pkg).cloned() {
                for (k, v) in over {
                    t.pending.retain(|(n, _)| *n != k);
                    t.pending.push((k, v));
                }
            }
        }
        p.apply_tune();
        if let Some((d, sc)) = srv.rec_pending.lock().unwrap().take() {
            match srv.start_rec(d, &sc, s.w, s.h, &s.pkg) {
                Ok(()) => eprintln!("[hj] 开始录制语料"),
                Err(e) => eprintln!("[hj] 录制没开起来: {e}"),
            }
        }
        let (mut spare, mut last_seq) = (Vec::new(), 0u64);
        let t_base = Instant::now();
        // 会话的第一条有内容的帧带 RESET：B 的编码器从全黑起步，A 必须也从全黑起步。
        // A 的 hj_open 虽然新建了解码器，但上一个会话在途的帧可能晚于 hj_open 才被应用，把旧画面留在新解码器里
        // （首帧只发变化的行，黑色行不发，旧像素就永远留着：真机上表现为整个会话每帧 0px 校验失败）。
        let mut first = true;
        while !s.stop.load(Acquire) {
            // 1. 背压：A 还没确认的帧太多就等
            {
                let mut g = s.ack.0.lock().unwrap();
                let t_wait = Instant::now();
                // 被 poke 叫醒（A 请求整屏重发 / 调参）要跳出去处理：A 在等 RESET 时会丢掉在途帧、不再确认，
                // 只等确认就是死锁（画面永久冻住）
                while s.sent_fid.load(Acquire).saturating_sub(s.shown_fid.load(Acquire)) >= MAX_INFLIGHT && !s.stop.load(Acquire) && !s.poke.load(Acquire) {
                    g = s.ack.1.wait_timeout(g, Duration::from_millis(50)).unwrap().0;
                    // 兜底：确认丢了（连接半死、A 页面卡住）也不能永远停在这里
                    if t_wait.elapsed() > Duration::from_secs(3) {
                        eprintln!("[hj] 背压等待超过 3s（已发 {} / 已确认 {}），放行", s.sent_fid.load(Acquire), s.shown_fid.load(Acquire));
                        s.shown_fid.fetch_max(s.sent_fid.load(Acquire), AcqRel);
                        break;
                    }
                }
                let w = t_wait.elapsed().as_micros() as u64;
                if w > 200 {
                    srv.stats.lock().unwrap().bp_wait_us += w;
                }
            }
            // 2. 被叫醒：调试命令、A 请求重发整屏（镜像里的当前画面整屏重发，带 RESET 标志）
            if s.poke.swap(false, AcqRel) {
                p.apply_tune();
                p.debug();
                if s.resync.swap(false, AcqRel) {
                    // A 在等 RESET 时丢掉的在途帧不会再确认：在途计数清零
                    eprintln!("[hj] A 请求整屏重发（已发 {} / 已确认 {}）", s.sent_fid.load(Acquire), s.shown_fid.load(Acquire));
                    s.shown_fid.fetch_max(s.sent_fid.load(Acquire), AcqRel);
                    let t = Instant::now();
                    let e = p.enc.resync();
                    if !p.send(e, fmsg::RESET, t, t) {
                        break;
                    }
                }
                continue;
            }
            // S2：有损区还没补发高质量 → 静止 refine_ms 后醒来补发
            let idle = p.enc.refine_due().map(|ms| p.last_enc + Duration::from_millis(ms));
            let (seq, at, fm) = match srv.cap.take(last_seq, &mut spare, &s.stop, &s.poke, p.next_at, idle) {
                Take::Frame(seq, at, fm) => (seq, at, fm),
                Take::Idle => {
                    let t = Instant::now();
                    let e = p.enc.refine();
                    if !p.send(e, 0, t, t) {
                        break;
                    }
                    continue;
                }
                Take::Wake | Take::Stop => continue,
            };
            {
                let mut st = srv.stats.lock().unwrap();
                st.slot_skip += seq.saturating_sub(last_seq + 1);
                st.cap_frames = seq;
            }
            last_seq = seq;
            if let Some(r) = srv.rec.lock().unwrap().as_ref() {
                r.frame(at, &spare);
            }
            let t_enc = Instant::now();
            p.next_at = (p.next_at + interval).max(t_enc + interval / 2);
            (p.fm, p.enc_start) = (fm, srv.marks.now());
            p.enc.set_time(at.duration_since(t_base).as_millis() as u64);
            p.enc.set_depth(s.depth.load(Acquire), s.depth_in.load(Acquire));
            let (e, rec) = p.enc.encode(std::mem::take(&mut spare));
            spare = rec.unwrap_or_default();
            // None（画面还是全黑，没有任何要发的）不消耗“首帧”：空的 RESET 帧哈希是 0，会让 A 的校验误报
            let flags = if first && e.is_some() { fmsg::RESET } else { 0 };
            first &= e.is_none();
            let ok = p.send(e, flags, at, t_enc);
            p.fm = FrameMarks::default();
            if !ok {
                break;
            }
            // 只读层列表定期刷新（页面左上角那份）：每 ~0.5 秒推一次，
            // 否则只在开面板时拿一次，数字会是"还没编码任何帧"的 0。
            layer_tick += 1;
            if layer_tick >= 30 {
                layer_tick = 0;
                let list = p.layer_list();
                conn.send_ctl(&ServerMsg::Res { rid: 0, res: Ok(Res::LayerList(list)) });
            }
        }
        srv.stop_rec();
        eprintln!("[hj] 编码线程结束（会话 {}）", s.sid);
    }
}
