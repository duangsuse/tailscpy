//! B 端服务：HTTP（静态页面 + /stats）与 WebSocket（控制、输入、帧）共用一个 TCP 端口，只绑 127.0.0.1。
//! 经 adb forward/reverse 到达；Tailscale + WebTransport 是正式传输，不在这里（见 PROTOCOL.md）。
//!
//! WebSocket 消息 = 1 字节通道标签（`wire::stream`）+ 载荷：0 ctl 与 1 up 是 postcard（不带长度前缀，消息边界由 WS 给），
//! 2 frames 是 `hj_codec::msg` 帧消息。

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use hj_codec::{Config, Encoder, layer, msg as fmsg};
use hj_proto::*;

use crate::stats::{Chain, FrameRec, Stats};
use crate::ws;

/// 未被 Shown 确认的帧超过这个数就暂停编码（A 端大帧解码要几十 ms，别让字节在 TCP 里排队）。
const MAX_INFLIGHT: u32 = 3;

pub struct Cfg {
    pub port: u16,
    pub webdir: PathBuf,
    pub token: Token,
    /// 只允许这些包（用户限定的 11 个测试 App）。
    pub whitelist: Vec<String>,
    pub fps: u32,
    pub zstd_level: i32,
    pub hist: usize,
    pub sdk: u16,
    pub device: String,
    /// 是否同时监听 Tailscale 网卡（产品路径：另一台手机直连）。默认开；没有 tailscale0 就只留回环。
    pub tailscale: bool,
    /// 命令管道文件（FIFO）：`echo 3t > 文件`。None 不开。
    pub pipe: Option<PathBuf>,
}

// ───────────── 给 Kotlin 的命令队列 ─────────────

pub mod cmd {
    pub const OPEN: u8 = 1;
    pub const CLOSE: u8 = 2;
    pub const TOUCH: u8 = 3;
    pub const KEY: u8 = 4;
    pub const WHEEL: u8 = 5;
    pub const GESTURE: u8 = 6;
}

#[derive(Default)]
pub struct Cmds {
    q: Mutex<VecDeque<Vec<u8>>>,
    cv: Condvar,
    closed: AtomicBool,
}

impl Cmds {
    /// 记录 = kind u8 | 0 | 载荷长度 u16 小端 | 载荷
    pub fn push(&self, kind: u8, payload: &[u8]) {
        let mut r = vec![kind, 0];
        r.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        r.extend_from_slice(payload);
        self.q.lock().unwrap().push_back(r);
        self.cv.notify_one();
    }

    /// 阻塞到有记录，尽量多地写进 buf；队列关闭返回 None。
    pub fn drain(&self, buf: &mut [u8]) -> Option<usize> {
        let mut q = self.q.lock().unwrap();
        loop {
            if self.closed.load(Acquire) {
                return None;
            }
            if !q.is_empty() {
                break;
            }
            q = self.cv.wait(q).unwrap();
        }
        let mut n = 0;
        while let Some(r) = q.front() {
            if n + r.len() > buf.len() {
                break;
            }
            buf[n..n + r.len()].copy_from_slice(r);
            n += r.len();
            q.pop_front();
        }
        Some(n)
    }

    pub fn close(&self) {
        self.closed.store(true, Release);
        self.cv.notify_all();
    }
}

// ───────────── 输入 → 画面 链路打点 ─────────────

/// 一次输入到它引起的第一帧发出之间，各环节的时间戳。单位微秒、自 `epoch` 起并 +1（0 = 未设）。
/// 同一时钟（Rust 的 Instant）盖所有环节：Kotlin 经 JNI `mark` 报「注入完成」与「ImageReader 回调」。
/// 一次只跟踪最近一次输入；拖动时每个输入包都会重置，所以测的是「最近一个输入包 → 之后第一个新帧」。
pub struct Marks {
    epoch: Instant,
    /// B 收到输入包。
    pub t0: AtomicU64,
    /// Kotlin 取走命令（waitEvents 返回）。
    pub drained: AtomicU64,
    /// 第一个事件注入完。
    pub injected: AtomicU64,
    /// 最近一次 ImageReader 回调入口。
    pub cb: AtomicU64,
}

impl Marks {
    fn new() -> Self {
        Self { epoch: Instant::now(), t0: AtomicU64::new(0), drained: AtomicU64::new(0), injected: AtomicU64::new(0), cb: AtomicU64::new(0) }
    }

    pub fn now(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64 + 1
    }

    /// 输入包到了：重新开始一条链。
    pub fn input(&self) {
        self.drained.store(0, Release);
        self.injected.store(0, Release);
        self.t0.store(self.now(), Release);
    }

    /// 只在有输入在途时记「第一次」。
    pub fn first(&self, a: &AtomicU64) {
        if self.t0.load(Acquire) != 0 {
            let _ = a.compare_exchange(0, self.now(), AcqRel, Acquire);
        }
    }

    /// Kotlin 报的环节：2 = 注入完成，3 = ImageReader 回调入口。
    pub fn mark(&self, kind: i32) {
        match kind {
            2 => self.first(&self.injected),
            3 => self.cb.store(self.now(), Release),
            _ => {}
        }
    }
}

/// 一帧像素在 Kotlin→Rust 这一段的打点。
#[derive(Clone, Copy, Default)]
pub struct FrameMarks {
    /// ImageReader 回调入口。
    pub cb: u64,
    /// submit 入口（= acquireLatestImage 返回、JNI 进来之后）。
    pub sub: u64,
    /// submit 写完（去行跨距 + 置 alpha）。
    pub done: u64,
}

// ───────────── 抓屏 → 编码线程 ─────────────

struct CapInner {
    latest: Vec<u32>,
    seq: u64,
    at: Instant,
    fm: FrameMarks,
    w: usize,
    h: usize,
}

enum Take {
    Frame(u64, Instant, FrameMarks),
    Wake,
    Stop,
}

pub struct Capture {
    m: Mutex<CapInner>,
    cv: Condvar,
    marks: Arc<Marks>,
}

impl Capture {
    fn new(marks: Arc<Marks>) -> Self {
        Self { m: Mutex::new(CapInner { latest: Vec::new(), seq: 0, at: Instant::now(), fm: FrameMarks::default(), w: 0, h: 0 }), cv: Condvar::new(), marks }
    }

    fn expect(&self, w: usize, h: usize) {
        let mut m = self.m.lock().unwrap();
        m.w = w;
        m.h = h;
        m.latest = vec![0; w * h];
        m.seq = 0;
    }

    /// Kotlin 每拿到一帧 ImageReader 的像素就调一次：去掉行跨距，alpha 置 255，放进「最新帧」。返回 false = 尺寸不符被丢弃。
    pub fn submit(&self, src: &[u8], w: usize, h: usize, stride: usize) -> bool {
        let sub = self.marks.now();
        let cb = self.marks.cb.load(Acquire);
        let mut m = self.m.lock().unwrap();
        if w != m.w || h != m.h || stride < w * 4 || src.len() < (h - 1) * stride + w * 4 {
            return false;
        }
        // 逐行：memcpy 去跨距，趁这一行（≈4KB）还在 L1 里把 alpha 置 255——整屏不会被读第二遍
        for (y, drow) in m.latest.chunks_exact_mut(w).enumerate() {
            hj_codec::as_bytes_mut(drow).copy_from_slice(&src[y * stride..y * stride + w * 4]);
            for p in drow {
                *p |= 0xFF00_0000;
            }
        }
        m.seq += 1;
        m.at = Instant::now();
        m.fm = FrameMarks { cb, sub, done: self.marks.now() };
        self.cv.notify_all();
        true
    }

    /// 等到有比 last 更新的帧，与 spare 交换缓冲（零拷贝）；stop 或 wake 置位时提前返回对应结果。
    /// `not_before`：帧率上限，最早在这个时刻交出帧。先等帧再等时刻、最后才取，所以交出的永远是此刻最新的一帧
    /// （空闲后的第一帧不会被白白多等一个间隔，限流期间到的旧帧也不会被编码）。
    fn take(&self, last: u64, spare: &mut Vec<u32>, stop: &AtomicBool, wake: &AtomicBool, not_before: Instant) -> Take {
        let mut m = self.m.lock().unwrap();
        while m.seq == last {
            if stop.load(Acquire) {
                return Take::Stop;
            }
            if wake.load(Acquire) {
                return Take::Wake;
            }
            m = self.cv.wait_timeout(m, Duration::from_millis(100)).unwrap().0;
        }
        while let Some(left) = not_before.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            if stop.load(Acquire) {
                return Take::Stop;
            }
            if wake.load(Acquire) {
                return Take::Wake;
            }
            m = self.cv.wait_timeout(m, left).unwrap().0;
        }
        if spare.len() != m.w * m.h {
            *spare = vec![0; m.w * m.h];
        }
        std::mem::swap(&mut m.latest, spare);
        Take::Frame(m.seq, m.at, m.fm)
    }

    pub fn size(&self) -> (usize, usize) {
        let m = self.m.lock().unwrap();
        (m.w, m.h)
    }

    fn wake(&self) {
        let _g = self.m.lock().unwrap();
        self.cv.notify_all();
    }
}

// ───────────── 连接与会话 ─────────────

pub struct Session {
    sid: Sid,
    w: usize,
    h: usize,
    fps: u32,
    stop: AtomicBool,
    resync: AtomicBool,
    /// 叫醒编码线程（resync 或调试命令到了）。
    poke: AtomicBool,
    debug: Mutex<VecDeque<DebugReq>>,
    pkg: String,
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
    fn poke(&self, srv: &Server) {
        self.poke.store(true, Release);
        srv.cap.wake();
    }
}

pub enum Dbg {
    /// 只读层列表。
    List,
}

pub enum Reply {
    Ctl(Arc<Conn>, Rid),
    /// 管道：文本结果写进 `<管道>.out`。
    Pipe,
}

pub struct DebugReq {
    pub cmd: Dbg,
    pub reply: Reply,
}

/// **分 App 的参数预设**（按语料实测的 App 特性分的两类；用户/客户端的显式设置优先）。
///
/// 语料（786 帧，Rust 实现）的下行字节 / 设备 PNG：
/// 照片图形重：calendar 64%、qpython 46%、settings 37%、sai 37%；
/// 文字列表重：aggregator_news 30%、bible 26%、calculator 15%；libchecker/activitylauncher/audioconnect 12%。
///
/// - 照片图形重：压缩本来就吃亏（zstd 对照片弱），**优先速度**（zstd 级别 1），池别占太多内存；
/// - 文字列表重：文字压得动，**级别调高换字节**（5），滚动条带多留一点（池 64MB）。
pub const PRESETS: &[(&str, &[(&str, f64)])] = &[
    ("com.google.android.calendar", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.sirma.mobile.bible.android", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.aefyr.sai", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.android.settings", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("org.qpython.qpy", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.absinthe.libchecker", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("de.szalkowski.activitylauncher", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.azefsw.audioconnect", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.and96.aggregator_news", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.miui.calculator", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
];

/// 连接的写端：WebSocket（TCP）或 WebTransport（QUIC）。
pub enum Sink {
    Ws(Mutex<TcpStream>),
    /// QUIC：一条消息 = `u32 小端长度 | 通道标签 | 载荷`（和 WASM 侧 out 缓冲同格式）。
    /// quinn 的写是异步的 → 同步路径只往队列里塞（`blocking_send`），专门的写任务负责发。
    Quic(tokio::sync::mpsc::Sender<Vec<u8>>),
}

pub struct Conn {
    id: u64,
    sink: Sink,
    /// QUIC 时用来关连接。
    qt_conn: Option<quinn::Connection>,
    authed: AtomicBool,
    sess: Mutex<Option<Arc<Session>>>,
    /// 客户端握手时声明能解的字面量编码（`Hello.caps.lit`）。
    lit_caps: Mutex<Vec<Lit>>,
}

impl Conn {
    fn send(&self, tag: u8, parts: &[&[u8]]) -> std::io::Result<()> {
        let payload: usize = parts.iter().map(|p| p.len()).sum();
        match &self.sink {
            Sink::Ws(wr) => {
                let total = 1 + payload;
                let mut head = Vec::with_capacity(11);
                ws::write_frame_header(&mut head, 2, total);
                head.push(tag);
                let mut w = wr.lock().unwrap(); // 同一把锁下，消息不会交错
                if total <= 16384 {
                    // 小消息合成一次 write，免得 TCP_NODELAY 下发出几个小包
                    for p in parts {
                        head.extend_from_slice(p);
                    }
                    return w.write_all(&head);
                }
                w.write_all(&head)?;
                for p in parts {
                    w.write_all(p)?;
                }
                Ok(())
            }
            Sink::Quic(tx) => {
                let mut msg = Vec::with_capacity(5 + payload);
                msg.extend_from_slice(&((1 + payload) as u32).to_le_bytes());
                msg.push(tag);
                for p in parts {
                    msg.extend_from_slice(p);
                }
                tx.blocking_send(msg).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "QUIC 连接已关闭"))
            }
        }
    }

    fn send_ctl(&self, m: &ServerMsg) {
        if let Ok(b) = wire::encode(m) {
            let _ = self.send(wire::stream::CTL, &[&b]);
        }
    }
}

/// 调试面板的运行时调参（`GET/POST /tune`）：参数表由编码线程发布，改动经 `pending` 交给编码线程应用，`saved` 让新会话沿用。
#[derive(Default)]
pub struct Tune {
    /// 编码器的**默认**参数表（会话建立时的样子）。全局与分应用的覆盖都基于它算。
    base: Vec<hj_codec::Param>,
    /// 编码器当前生效的参数表（= base + 已应用的覆盖）。
    params: Vec<hj_codec::Param>,
    pending: Vec<(String, f64)>,
    /// 全局参数（所有 App 通用）。
    saved: Vec<(String, f64)>,
    /// **分应用的优化参数**：包名 → 参数覆盖。新会话开这个 App 时套用；页面按 App 调。
    by_app: HashMap<String, Vec<(String, f64)>>,
    want_shot: bool,
    /// 长截图结果：None = 还在等编码线程；Some(None) = 没有（还没滚动过）。
    shot: Option<Option<Vec<u8>>>,
    /// B 端长截图里"没记住"的行数（黑带），随图片一起告诉页面
    shot_gap: Option<usize>,
}

pub struct Server {
    pub cfg: Cfg,
    pub cmds: Cmds,
    pub cap: Capture,
    pub marks: Arc<Marks>,
    pub stats: Mutex<Stats>,
    tune: Mutex<Tune>,
    conn: Mutex<Option<Arc<Conn>>>,
    next_conn: AtomicU64,
    next_sid: AtomicU32,
    ready: (Mutex<Option<Result<i32, String>>>, Condvar),
    /// WebTransport 自签证书的 SHA-256（base64），页面用它固定证书。
    pub qt_cert: Mutex<Option<String>>,
    /// 语料录制器（S0）：POST /rec/start?dir=… 开，/rec/stop 关
    pub rec: Mutex<Option<crate::rec::Recorder>>,
    /// 会话还没开时收到的 /rec/start：（目录, 场景名），下一个会话的编码线程起来时接手
    pub rec_pending: Mutex<Option<(String, String)>>,
    /// 最近一次录制的结果 JSON（会话先结束时 /rec/stop 返回它）
    pub rec_last: Mutex<String>,
    t0: Instant,
}

impl Server {
    pub fn new(cfg: Cfg) -> Arc<Self> {
        let marks = Arc::new(Marks::new());
        Arc::new(Self {
            cfg,
            cmds: Cmds::default(),
            cap: Capture::new(marks.clone()),
            marks,
            stats: Mutex::new(Stats::default()),
            tune: Mutex::new(Tune::default()),
            conn: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            next_sid: AtomicU32::new(1),
            ready: (Mutex::new(None), Condvar::new()),
            qt_cert: Mutex::new(None),
            rec: Mutex::new(None),
            rec_pending: Mutex::new(None),
            rec_last: Mutex::new(String::new()),
            t0: Instant::now(),
        })
    }

    pub fn start_rec(&self, dir: String, scenario: &str, w: usize, h: usize, pkg: &str) -> Result<(), String> {
        let meta = format!("{{\"pkg\":{pkg:?},\"scenario\":{scenario:?}}}");
        let r = crate::rec::Recorder::start(dir.into(), w, h, &meta).map_err(|e| e.to_string())?;
        if let Some(old) = self.rec.lock().unwrap().replace(r) {
            old.stop();
        }
        self.rec_last.lock().unwrap().clear();
        Ok(())
    }

    /// 结束录制；返回结果 JSON（同时存进 rec_last）。
    pub fn stop_rec(&self) -> Option<String> {
        let r = self.rec.lock().unwrap().take()?;
        let (f, d) = r.stop();
        let j = format!("{{\"frames\":{f},\"dropped\":{d}}}");
        *self.rec_last.lock().unwrap() = j.clone();
        Some(j)
    }

    fn now_ms(&self) -> u32 {
        self.t0.elapsed().as_millis() as u32
    }

    /// Kotlin 回报会话（虚拟屏 + 应用）是否就绪。
    /// Kotlin 查到的 Activity 栈（深度 ≥ 1，栈顶 `包/类`）：记下、告诉编码线程（给登记进池的页面打标签），变了就通知 A。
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

    pub fn session_ready(&self, r: Result<i32, String>) {
        *self.ready.0.lock().unwrap() = Some(r);
        self.ready.1.notify_all();
    }

    pub fn listen(self: &Arc<Self>) -> std::io::Result<()> {
        // 回环：adb forward 从设备本机连进来（开发通道）
        let l = TcpListener::bind(("127.0.0.1", self.cfg.port))?;
        let srv = self.clone();
        std::thread::Builder::new().name("hj-pipe".into()).spawn({
            let s = self.clone();
            move || s.pipe_loop()
        })?;
        // Tailscale 网卡：产品路径（另一台手机/电脑直连）。**不得 0.0.0.0**（见 CLAUDE.md）
        let mut listeners = vec![l];
        if self.cfg.tailscale {
            match tailscale_ipv4() {
                Some(ip) => {
                    // WebSocket（TCP，同一端口）
                    match TcpListener::bind((ip, self.cfg.port)) {
                        Ok(l2) => {
                            eprintln!("[hj] Tailscale 直连：ws://{ip}:{}/?t={}", self.cfg.port, hex_token(&self.cfg.token));
                            listeners.push(l2);
                        }
                        Err(e) => eprintln!("[hj] Tailscale 网卡绑定失败（{e}）→ 只能走 adb 转发"),
                    }
                    // WebTransport（QUIC/UDP，同一端口号；浏览器端可用 serverCertificateHashes 固定证书）
                    let names = vec!["localhost".to_string(), ip.to_string(), "127.0.0.1".to_string()];
                    match crate::quic::self_signed(&names) {
                        Ok(cert) => {
                            let hash = cert.hash_b64.clone();
                            let key = cert.key_der.clone();
                            let addr = std::net::SocketAddr::new(ip.into(), self.cfg.port);
                            let srv2 = srv.clone();
                            let on = std::sync::Arc::new(move |c: quinn::Connection, st: crate::quic::Stream| quic_stream(&srv2, c, st));
                            match crate::quic::spawn(addr, cert, key, on) {
                                Ok(()) => eprintln!("[hj] WebTransport：https://{ip}:{}/?t={}&h={}", self.cfg.port, hex_token(&self.cfg.token), hash),
                                Err(e) => eprintln!("[hj] WebTransport 起不来（{e}）→ 用 WebSocket"),
                            }
                            *self.qt_cert.lock().unwrap() = Some(hash);
                        }
                        Err(e) => eprintln!("[hj] 自签证书生成失败（{e}）"),
                    }
                }
                None => eprintln!("[hj] 没找到 tailscale0 网卡 → 只能走 adb 转发"),
            }
        }
        for l in listeners {
            let srv = srv.clone();
            std::thread::Builder::new().name("hj-accept".into()).spawn(move || {
                for s in l.incoming().flatten() {
                    let srv = srv.clone();
                    std::thread::spawn(move || serve(&srv, s));
                }
            })?;
        }
        Ok(())
    }

    fn close_session(&self, conn: &Conn) {
        if let Some(s) = conn.sess.lock().unwrap().take() {
            s.stop.store(true, Release);
            s.ack.1.notify_all();
            self.cap.wake();
            self.cmds.push(cmd::CLOSE, &[]);
            eprintln!("[hj] 会话 {} 关闭", s.sid);
        }
    }

    fn kill(&self, conn: &Arc<Conn>) {
        self.close_session(conn);
        if let Some(c) = &conn.qt_conn {
            c.close(0u32.into(), b"replaced");
        }
        if let Sink::Ws(w) = &conn.sink {
            let _ = w.lock().unwrap().shutdown(Shutdown::Both);
        }
        let mut c = self.conn.lock().unwrap();
        if c.as_ref().is_some_and(|x| x.id == conn.id) {
            *c = None;
        }
    }
}

// ───────────── HTTP ─────────────

fn read_head(s: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(i + 4);
            return Some((String::from_utf8_lossy(&buf).into_owned(), rest));
        }
        if buf.len() > 16384 {
            return None;
        }
    }
}

/// Tailscale 网卡的 IPv4（产品路径用）。找不到返回 None。
fn tailscale_ipv4() -> Option<std::net::Ipv4Addr> {
    unsafe {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut addrs) != 0 {
            return None;
        }
        let mut found = None;
        let mut cur = addrs;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().to_string();
                if name.starts_with("tailscale") && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                    let sin = ifa.ifa_addr as *const libc::sockaddr_in;
                    found = Some(std::net::Ipv4Addr::from(u32::from_be((*sin).sin_addr.s_addr)));
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(addrs);
        found
    }
}

fn hex_token(t: &Token) -> String {
    t.iter().map(|b| format!("{b:02x}")).collect()
}

fn mime(p: &str) -> &'static str {
    match p.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn http_reply(s: &mut TcpStream, code: &str, ctype: &str, body: &[u8]) {
    let h = format!("HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
    let _ = s.write_all(h.as_bytes()).and_then(|_| s.write_all(body));
}

fn serve(srv: &Arc<Server>, mut s: TcpStream) {
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let Some((head, rest)) = read_head(&mut s) else { return };
    let mut lines = head.split("\r\n");
    let mut rl = lines.next().unwrap_or("").split(' ');
    let (method, path) = (rl.next().unwrap_or(""), rl.next().unwrap_or("/"));
    let hdr = |k: &str| lines.clone().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.trim().to_string()));
    if hdr("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket")) {
        let Some(key) = hdr("sec-websocket-key") else { return http_reply(&mut s, "400 Bad Request", "text/plain", b"no key") };
        if s.write_all(ws::handshake_response(&key).as_bytes()).is_err() {
            return;
        }
        let _ = s.set_read_timeout(None);
        return ws_session(srv, s);
    }
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let path = path.split('#').next().unwrap_or("/");
    match (method, path) {
        ("GET", "/tune") => {
            let app = qget(query, "app").filter(|a| !a.is_empty());
            http_reply(&mut s, "200 OK", "application/json", srv.tune_json(app.as_deref()).as_bytes())
        }
        ("POST", "/tune") => tune_post(srv, &mut s, query),
        ("POST", "/rec/start") => match qget(query, "dir").filter(|d| d.starts_with('/') && !d.contains("..")) {
            None => http_reply(&mut s, "400 Bad Request", "text/plain", b"dir=<abs path>"),
            Some(d) => {
                let scenario = qget(query, "scenario").unwrap_or_default();
                let (w, h) = srv.cap.size();
                let pkg = srv.stats.lock().unwrap().pkg.clone();
                if w == 0 || pkg.is_empty() {
                    // 还没有会话：记下来，下一个会话的编码线程起来时开录（从第一帧起）
                    *srv.rec_pending.lock().unwrap() = Some((d, scenario));
                    http_reply(&mut s, "202 Accepted", "text/plain", b"pending")
                } else {
                    match srv.start_rec(d, &scenario, w, h, &pkg) {
                        Ok(()) => http_reply(&mut s, "200 OK", "text/plain", b"ok"),
                        Err(e) => http_reply(&mut s, "500 Internal Server Error", "text/plain", e.as_bytes()),
                    }
                }
            }
        },
        ("POST", "/rec/stop") => {
            srv.rec_pending.lock().unwrap().take();
            match srv.stop_rec() {
                Some(j) => http_reply(&mut s, "200 OK", "application/json", j.as_bytes()),
                None => match srv.rec_last.lock().unwrap().clone() {
                    j if !j.is_empty() => http_reply(&mut s, "200 OK", "application/json", j.as_bytes()),
                    _ => http_reply(&mut s, "409 Conflict", "text/plain", b"not recording"),
                },
            }
        }
        ("GET", "/frames") => http_reply(&mut s, "200 OK", "application/json", srv.stats.lock().unwrap().frames_json().as_bytes()),
        ("GET", "/stats") => http_reply(&mut s, "200 OK", "application/json", srv.stats.lock().unwrap().json().as_bytes()),
        // WebTransport 证书指纹（页面固定证书用）
        ("GET", "/cert") => {
            let h = srv.qt_cert.lock().unwrap().clone().unwrap_or_default();
            http_reply(&mut s, "200 OK", "application/json", format!("{{\"sha256\":{h:?}}}").as_bytes())
        }
        // tile 地图：B 端滚动缓存的内部状态（内容坐标 → 条带）
        ("GET", "/tilemap") => {
            if srv.stats.lock().unwrap().pkg.is_empty() {
                return http_reply(&mut s, "404 Not Found", "text/plain", b"no session");
            }
            let st = srv.stats.lock().unwrap();
            let origin = st.pool.origin;
            let segs: Vec<String> = st.segments.iter().map(|(a, n, id)| format!("{{\"lo\":{a},\"n\":{n},\"id\":{id}}}")).collect();
            drop(st);
            let body = format!("{{\"origin\":{origin},\"segments\":[{}]}}", segs.join(","));
            http_reply(&mut s, "200 OK", "application/json", body.as_bytes())
        }
        ("GET", "/shot") => match srv.stats.lock().unwrap().shot.clone() {
            Some(b) => http_reply(&mut s, "200 OK", "image/png", &b),
            None => http_reply(&mut s, "404 Not Found", "text/plain", b"no shot"),
        },
        ("GET", "/shot-long") => match srv.stats.lock().unwrap().shot_long.clone() {
            Some(b) => http_reply(&mut s, "200 OK", "image/png", &b),
            None => http_reply(&mut s, "404 Not Found", "text/plain", b"no long shot"),
        },
        ("POST", "/report" | "/shot" | "/shot-long") => {
            let len: usize = hdr("content-length").and_then(|v| v.parse().ok()).unwrap_or(0).min(16 << 20);
            let mut body = rest;
            while body.len() < len {
                let mut c = [0u8; 4096];
                match s.read(&mut c) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&c[..n]),
                }
            }
            if path == "/shot" {
                srv.stats.lock().unwrap().shot = Some(body);
            } else if path == "/shot-long" {
                srv.stats.lock().unwrap().shot_long = Some(body);
            } else {
                srv.stats.lock().unwrap().report = Some(String::from_utf8_lossy(&body).into_owned());
            }
            http_reply(&mut s, "200 OK", "text/plain", b"ok");
        }
        ("GET", p) => {
            let p = if p == "/" { "/index.html" } else { p };
            if p.contains("..") || p.contains('\\') {
                return http_reply(&mut s, "400 Bad Request", "text/plain", b"bad path");
            }
            match std::fs::read(srv.cfg.webdir.join(p.trim_start_matches('/'))) {
                Ok(b) => http_reply(&mut s, "200 OK", mime(p), &b),
                Err(_) => http_reply(&mut s, "404 Not Found", "text/plain", b"not found"),
            }
        }
        _ => http_reply(&mut s, "405 Method Not Allowed", "text/plain", b""),
    }
}

// ───────────── WebSocket 会话 ─────────────

fn qget(q: &str, k: &str) -> Option<String> {
    q.split('&').find_map(|kv| kv.split_once('=').filter(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
}

/// `POST /tune?t=<令牌>&k=<键>&v=<数>`：改一项参数，返回最新参数表；`k=longshot` 返回长截图 PNG。
fn tune_post(srv: &Arc<Server>, s: &mut TcpStream, query: &str) {
    let tok: Option<Vec<u8>> = qget(query, "t").filter(|t| t.len() == 64).and_then(|t| (0..32).map(|i| u8::from_str_radix(&t[2 * i..2 * i + 2], 16).ok()).collect());
    if !tok.is_some_and(|t| ct_eq(&t, &srv.cfg.token)) {
        return http_reply(s, "403 Forbidden", "text/plain", b"bad token");
    }
    let Some(k) = qget(query, "k") else { return http_reply(s, "400 Bad Request", "text/plain", b"no key") };
    let sess = srv.conn.lock().unwrap().as_ref().and_then(|c| c.sess.lock().unwrap().clone());
    if k == "longshot" {
        let Some(sess) = sess else { return http_reply(s, "404 Not Found", "text/plain", b"no session") };
        {
            let mut t = srv.tune.lock().unwrap();
            t.shot = None;
            t.want_shot = true;
        }
        sess.poke(srv);
        for _ in 0..150 {
            std::thread::sleep(Duration::from_millis(20));
            let (r, gap) = {
                let mut t = srv.tune.lock().unwrap();
                (t.shot.take(), t.shot_gap.take())
            };
            if let Some(r) = r {
                return match r {
                    Some(png) => {
                        // 把"没记住的行数"放进响应头，页面能提示用户图里有黑带
                        let h = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nX-HJ-Gap: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                            gap.unwrap_or(0), png.len());
                        let _ = s.write_all(h.as_bytes()).and_then(|_| s.write_all(&png));
                    }
                    None => http_reply(s, "404 Not Found", "text/plain", "还没有滚动过：先在页面里滚一滚".as_bytes()),
                };
            }
        }
        return http_reply(s, "504 Gateway Timeout", "text/plain", b"timeout");
    }
    let Some(v) = qget(query, "v").and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()) else { return http_reply(s, "400 Bad Request", "text/plain", b"bad value") };
    let app = qget(query, "app").filter(|a| !a.is_empty());
    {
        let mut t = srv.tune.lock().unwrap();
        if !t.params.is_empty() && !t.params.iter().any(|p| p.key == k) {
            drop(t);
            return http_reply(s, "400 Bad Request", "text/plain", b"unknown key");
        }
        // 越界夹到范围内（和编码器 set_param 一样）
        let v = if let Some(p) = t.params.iter().find(|p| p.key == k) {
            v.clamp(p.min, p.max)
        } else {
            v
        };
        match &app {
            // 分应用的优化参数：只影响这个 App
            Some(a) => {
                let e = t.by_app.entry(a.clone()).or_default();
                e.retain(|(n, _)| *n != k);
                e.push((k.clone(), v));
            }
            // 全局参数
            None => {
                t.saved.retain(|(n, _)| *n != k);
                t.saved.push((k.clone(), v));
            }
        }
        t.pending.push((k, v));
    }
    if let Some(sess) = sess {
        sess.poke(srv);
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(20));
            if srv.tune.lock().unwrap().pending.is_empty() {
                break;
            }
        }
    }
    http_reply(s, "200 OK", "application/json", srv.tune_json(app.as_deref()).as_bytes());
}

impl Server {
    /// 参数表（`app` 非空时套上该 App 的覆盖值）。
    /// 参数表：base（默认）+ 全局覆盖 + 该 App 的覆盖。
    fn tune_json(&self, app: Option<&str>) -> String {
        let t = self.tune.lock().unwrap();
        let base = if t.base.is_empty() { &t.params } else { &t.base };
        let val_of = |k: &str| -> Option<f64> {
            // 分 App 覆盖 > 全局覆盖 > 预设
            let per_app = app
                .and_then(|a| t.by_app.get(a))
                .and_then(|o| o.iter().find(|(n, _)| n == k))
                .map(|(_, v)| *v);
            let global = t.saved.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
            let preset = app
                .and_then(|a| PRESETS.iter().find(|(pkg, _)| *pkg == a))
                .and_then(|(_, kv)| kv.iter().find(|(n, _)| *n == k))
                .map(|(_, v)| *v);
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

fn ws_session(srv: &Arc<Server>, mut rd: TcpStream) {
    let Ok(wr) = rd.try_clone() else { return };
    let conn = Arc::new(Conn { id: srv.next_conn.fetch_add(1, Relaxed), sink: Sink::Ws(Mutex::new(wr)), qt_conn: None, authed: AtomicBool::new(false), sess: Mutex::new(None), lit_caps: Mutex::new(Vec::new()) });
    loop {
        match ws::read_msg(&mut rd) {
            Ok(ws::Msg::Binary(b)) => {
                if !handle(srv, &conn, &b) {
                    break;
                }
            }
            Ok(ws::Msg::Ping(p)) => {
                if let Sink::Ws(wr) = &conn.sink {
                    let mut w = wr.lock().unwrap();
                    let _ = ws::write_frame(&mut *w, 10, &p);
                }
            }
            Ok(ws::Msg::Close) | Err(_) => break,
        }
    }
    srv.kill(&conn);
}

/// WebTransport 的一条数据通道：写端走队列（quinn 的写是异步的），读端把消息交给同步线程按序处理。
fn quic_stream(srv: &Arc<Server>, conn: quinn::Connection, st: crate::quic::Stream) {
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
    let writer = tokio::spawn(crate::quic::writer(st.send, rx));
    let c = Arc::new(Conn {
        id: srv.next_conn.fetch_add(1, Relaxed),
        sink: Sink::Quic(tx),
        qt_conn: Some(conn),
        authed: AtomicBool::new(false),
        sess: Mutex::new(None),
        lit_caps: Mutex::new(Vec::new()),
    });
    // 读 → 同步线程（handle 是同步的，别占着运行时线程）
    let (sync_tx, sync_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let srv2 = srv.clone();
    let c2 = c.clone();
    let _ = std::thread::Builder::new().name("hj-quic-rx".into()).spawn(move || {
        while let Ok(msg) = sync_rx.recv() {
            if !handle(&srv2, &c2, &msg) {
                break;
            }
        }
        srv2.kill(&c2);
    });
    tokio::spawn(async move {
        let mut recv = st.recv;
        while let Ok((tag, payload)) = crate::quic::read_msg(&mut recv).await {
            let mut msg = Vec::with_capacity(1 + payload.len());
            msg.push(tag);
            msg.extend_from_slice(&payload);
            if sync_tx.send(msg).is_err() {
                break;
            }
        }
        writer.abort();
    });
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 返回 false = 关连接。
fn handle(srv: &Arc<Server>, conn: &Arc<Conn>, b: &[u8]) -> bool {
    let Some((&tag, body)) = b.split_first() else { return true };
    match tag {
        wire::stream::CTL => {
            let Ok(m) = wire::decode::<ClientMsg>(body) else { return false };
            ctl(srv, conn, m)
        }
        wire::stream::UP => {
            if !conn.authed.load(Acquire) {
                return false;
            }
            let Ok(u) = wire::decode::<Up>(body) else { return false };
            up(srv, conn, u);
            true
        }
        _ => true,
    }
}

fn ctl(srv: &Arc<Server>, conn: &Arc<Conn>, m: ClientMsg) -> bool {
    match m {
        ClientMsg::Hello(h) => {
            if h.version != VERSION {
                conn.send_ctl(&ServerMsg::Reject(Reject { reason: RejectReason::Version, version: VERSION }));
                return false;
            }
            if !ct_eq(&h.token, &srv.cfg.token) {
                conn.send_ctl(&ServerMsg::Reject(Reject { reason: RejectReason::Token, version: VERSION }));
                return false;
            }
            // 新连接顶掉旧连接：adb 转发后的半开 TCP 可能很久不断，Busy 会把自己锁在外面。
            // 先告诉旧连接"会话结束了"再关它：A 端收到这个事件就不自动重连（否则两边互相踢）。
            let old = srv.conn.lock().unwrap().replace(conn.clone());
            if let Some(o) = old {
                eprintln!("[hj] 连接 {} 顶掉旧连接 {}", conn.id, o.id);
                let sid = o.sess.lock().unwrap().as_ref().map(|s| s.sid).unwrap_or(0);
                o.send_ctl(&ServerMsg::Ev(Event::Session { sid, state: SessionState::Ended(EndReason::Closed) }));
                srv.kill(&o);
                *srv.conn.lock().unwrap() = Some(conn.clone());
            }
            conn.authed.store(true, Release);
            *conn.lit_caps.lock().unwrap() = h.caps.lit.clone();
            eprintln!("[hj] 连接 {}：{}", conn.id, h.name);
            conn.send_ctl(&ServerMsg::Welcome(Welcome { version: VERSION, host: srv.cfg.device.clone(), sdk: srv.cfg.sdk, tier: Tier::Shell, host_ms: srv.now_ms(), files: None }));
            true
        }
        _ if !conn.authed.load(Acquire) => false,
        ClientMsg::Ping { t } => {
            conn.send_ctl(&ServerMsg::Pong { t, host: srv.now_ms() });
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
            s.debug.lock().unwrap().push_back(DebugReq { cmd, reply: Reply::Ctl(conn.clone(), rid) });
            s.poke(srv);
            true
        }
        ClientMsg::Req { rid, req } => {
            let res = request(srv, conn, req);
            conn.send_ctl(&ServerMsg::Res { rid, res });
            true
        }
    }
}

fn fail<T>(code: ErrCode, msg: impl Into<String>) -> Result<T, Failure> {
    Err(Failure { code, msg: msg.into() })
}

fn request(srv: &Arc<Server>, conn: &Arc<Conn>, req: Req) -> Result<Res, Failure> {
    match req {
        Req::ListApps => Ok(Res::Apps(srv.cfg.whitelist.iter().map(|p| AppInfo { pkg: p.clone(), label: p.clone(), user: 0, icon: [0; 8] }).collect())),
        Req::OpenSession(o) => open_session(srv, conn, o),
        Req::CloseSession { .. } => {
            srv.close_session(conn);
            Ok(Res::Ok)
        }
        Req::Resync { what: Resync::Frame, .. } => match &*conn.sess.lock().unwrap() {
            Some(s) => {
                s.resync.store(true, Release);
                s.poke(srv);
                Ok(Res::Ok)
            }
            None => fail(ErrCode::NoSession, "没有会话"),
        },
        other => fail(ErrCode::Unsupported, format!("{:?} 尚未实现", std::mem::discriminant(&other))),
    }
}

fn open_session(srv: &Arc<Server>, conn: &Arc<Conn>, o: OpenSession) -> Result<Res, Failure> {
    if !srv.cfg.whitelist.contains(&o.pkg) {
        return fail(ErrCode::Denied, format!("{} 不在白名单", o.pkg));
    }
    let Display { w, h, dpi } = o.display;
    if !(64..=4096).contains(&w) || !(64..=4096).contains(&h) || !(80..=640).contains(&dpi) {
        return fail(ErrCode::BadRequest, "display 超出范围");
    }
    srv.close_session(conn);
    let fps = if o.fps_cap == 0 { srv.cfg.fps } else { o.fps_cap as u32 }.clamp(1, 120);
    srv.cap.expect(w as usize, h as usize);
    *srv.ready.0.lock().unwrap() = None;
    let mut p = Vec::new();
    for v in [w as i32, h as i32, dpi as i32, fps as i32] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    p.extend_from_slice(o.pkg.as_bytes());
    srv.cmds.push(cmd::OPEN, &p);
    let t = Instant::now();
    let display_id = {
        let mut g = srv.ready.0.lock().unwrap();
        loop {
            if let Some(r) = g.take() {
                break r;
            }
            let left = Duration::from_secs(20).saturating_sub(t.elapsed());
            if left.is_zero() {
                return fail(ErrCode::Internal, "B 端 20 秒内没有建好会话");
            }
            g = srv.ready.1.wait_timeout(g, left).unwrap().0;
        }
    };
    let display_id = display_id.map_err(|m| Failure { code: ErrCode::NoApp, msg: m })?;
    let sid = srv.next_sid.fetch_add(1, Relaxed) as Sid;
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
    srv.stats.lock().unwrap().new_session(w, h, fps, &o.pkg);
    eprintln!("[hj] 会话 {sid}：{} {w}x{h}@{dpi} display={display_id} fps≤{fps}（{}ms）", o.pkg, t.elapsed().as_millis());
    let (srv2, conn2) = (srv.clone(), conn.clone());
    std::thread::Builder::new().name("hj-encode".into()).spawn(move || encode_loop(&srv2, &conn2, &sess)).map_err(|e| Failure { code: ErrCode::Internal, msg: e.to_string() })?;
    Ok(Res::Opened(Opened { sid, resumed: false, display: o.display, resume: [0; 16] }))
}

fn up(srv: &Arc<Server>, conn: &Arc<Conn>, u: Up) {
    let sess = conn.sess.lock().unwrap().clone();
    let Some(s) = sess else { return };
    match u {
        Up::Input(f) => {
            srv.marks.input();
            if let Some(r) = srv.rec.lock().unwrap().as_ref() {
                r.event(Instant::now(), "input", &format!("\"n\":{}", f.ev.len()));
            }
            s.depth_in.store(s.depth.load(Acquire), Release);
            let mut st = srv.stats.lock().unwrap();
            for ev in &f.ev {
                st.inputs += 1;
                match ev {
                    Input::Touch(t) => {
                        let mut p = vec![t.id, t.phase as u8, t.pressure, 0];
                        p.extend_from_slice(&t.x.to_le_bytes());
                        p.extend_from_slice(&t.y.to_le_bytes());
                        p.extend_from_slice(&t.t.to_le_bytes());
                        srv.cmds.push(cmd::TOUCH, &p);
                    }
                    Input::Key(k) => {
                        let mut p = k.code.to_le_bytes().to_vec();
                        p.extend_from_slice(&[k.down as u8, 0]);
                        p.extend_from_slice(&k.t.to_le_bytes());
                        srv.cmds.push(cmd::KEY, &p);
                    }
                    Input::Wheel(w) => {
                        let p: Vec<u8> = [w.at.x, w.at.y, w.dx, w.dy].iter().flat_map(|f| f.to_le_bytes()).collect();
                        srv.cmds.push(cmd::WHEEL, &p);
                    }
                    Input::Gesture(g) => {
                        let (k, a, ms) = match *g {
                            Gesture::Tap { at } => (0u8, [at.x, at.y, 0.0, 0.0], 0u16),
                            Gesture::Swipe { from, to, ms } => (1, [from.x, from.y, to.x, to.y], ms),
                            Gesture::Scroll { at, dx, dy, ms } => (2, [at.x, at.y, dx, dy], ms),
                            Gesture::Back => (3, [0.0; 4], 0),
                        };
                        let mut p = vec![k, 0];
                        p.extend_from_slice(&ms.to_le_bytes());
                        p.extend(a.iter().flat_map(|f| f.to_le_bytes()));
                        srv.cmds.push(cmd::GESTURE, &p);
                    }
                    Input::Text(_) => {} // 未实现
                }
            }
        }
        Up::Shown(sh) => {
            s.shown_fid.fetch_max(sh.fid, AcqRel);
            s.ack.1.notify_all();
            srv.stats.lock().unwrap().shown(sh.decode_us);
        }
        Up::Verify(v) => {
            let mut hs = s.hashes.lock().unwrap();
            while hs.front().is_some_and(|(f, _)| *f < v.fid) {
                hs.pop_front();
            }
            match hs.front() {
                Some(&(f, h)) if f == v.fid => {
                    let ok = h == v.hash;
                    srv.stats.lock().unwrap().verify(v.fid, ok);
                    if !ok {
                        eprintln!("[hj] !!!!!! 0px 校验失败：帧 {} B 镜像哈希 {h:016x} ≠ A 帧缓冲 {:016x}", v.fid, v.hash);
                    }
                }
                _ => srv.stats.lock().unwrap().verify_lost += 1,
            }
        }
        Up::Miss(_) => {}
    }
}

// ───────────── 编码线程 ─────────────

struct Pump<'a> {
    srv: &'a Arc<Server>,
    conn: &'a Arc<Conn>,
    s: &'a Arc<Session>,
    enc: Encoder,
    fid: u32,
    last_enc: Instant,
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
        if self.conn.send(wire::stream::FRAMES, &[&head, &ops]).is_err() {
            return false;
        }
        let send_us = t.elapsed().as_micros() as u32;
        let mk = &self.srv.marks;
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
        let mut stats = self.srv.stats.lock().unwrap();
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
            let mut t = self.srv.tune.lock().unwrap();
            (std::mem::take(&mut t.pending), std::mem::take(&mut t.want_shot))
        };
        for (k, v) in pending {
            if self.enc.set_param(&k, v) {
                eprintln!("[hj] 调参 {k} = {v}");
            }
        }
        let gap = want.then(|| self.enc.long_shot().map(|l| l.gap)).flatten();
        let shot = want.then(|| self.enc.long_shot().and_then(|l| long_shot_png(&l).ok()));
        let mut t = self.srv.tune.lock().unwrap();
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

    /// 处理调试命令队列。返回 false = 连接已断。
    fn debug(&mut self) -> bool {
        loop {
            let Some(req) = self.s.debug.lock().unwrap().pop_front() else { return true };
            let res: Result<Res, Failure> = match req.cmd {
                Dbg::List => Ok(Res::LayerList(self.layer_list())),
            };
            match (&req.reply, &res) {
                (Reply::Ctl(c, rid), _) => c.send_ctl(&ServerMsg::Res { rid: *rid, res }),
                (Reply::Pipe, Ok(Res::LayerList(l))) => {
                    let t: String = l.iter().map(|i| format!("{} {:14} px={:8} rects={}\n", i.idx, i.name, i.px, i.rects)).collect();
                    self.srv.pipe_out(&req.reply, &t);
                }
                (Reply::Pipe, Err(f)) => self.srv.pipe_out(&req.reply, &format!("错误: {}\n", f.msg)),
                _ => {}
            }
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

fn encode_loop(srv: &Arc<Server>, conn: &Arc<Conn>, s: &Arc<Session>) {
    let mut layer_tick = 0u32;
    // 图片类字面量的可逆变换要客户端支持（握手时声明 Lit::ZstdXform）
    let xform = conn.lit_caps.lock().unwrap().contains(&Lit::ZstdXform);
    let enc = Encoder::new(s.w, s.h, Config { hist: srv.cfg.hist, zstd_level: srv.cfg.zstd_level, xform, ..Default::default() });
    let interval = Duration::from_micros(1_000_000 / s.fps as u64);
    let mut p = Pump { srv, conn, s, enc, fid: 0, last_enc: Instant::now() - interval, fm: FrameMarks::default(), enc_start: 0 };
    // 参数：预设（按 App） → 全局覆盖 → 分 App 覆盖（用户显式设的优先）
    {
        let mut t = srv.tune.lock().unwrap();
        t.base = p.enc.params();   // 默认值（还没套任何覆盖）
        // 顺序 = 优先级：预设 → 全局覆盖 → 分 App 覆盖（用户显式设的赢）
        let preset: Vec<(String, f64)> = PRESETS
            .iter()
            .find(|(pkg, _)| *pkg == s.pkg)
            .map(|(_, kv)| kv.iter().map(|(k, v)| (k.to_string(), *v)).collect())
            .unwrap_or_default();
        for (k, v) in preset {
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
            while s.sent_fid.load(Acquire).saturating_sub(s.shown_fid.load(Acquire)) >= MAX_INFLIGHT && !s.stop.load(Acquire) {
                g = s.ack.1.wait_timeout(g, Duration::from_millis(50)).unwrap().0;
            }
        }
        // 2. 被叫醒：调试命令、A 请求重发整屏（镜像里的当前画面整屏重发，带 RESET 标志）
        if s.poke.swap(false, AcqRel) {
            p.apply_tune();
            if !p.debug() {
                break;
            }
            if s.resync.swap(false, AcqRel) {
                let t = Instant::now();
                let e = p.enc.resync();
                if !p.send(e, fmsg::RESET, t, t) {
                    break;
                }
            }
            continue;
        }
        let (seq, at, fm) = match srv.cap.take(last_seq, &mut spare, &s.stop, &s.poke, p.last_enc + interval) {
            Take::Frame(seq, at, fm) => (seq, at, fm),
            Take::Wake | Take::Stop => continue,
        };
        last_seq = seq;
        if let Some(r) = srv.rec.lock().unwrap().as_ref() {
            r.frame(at, &spare);
        }
        let t_enc = Instant::now();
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

impl Server {
    /// 管道命令的文本结果：写 `<管道>.out`（覆盖）并打日志。
    fn pipe_out(&self, r: &Reply, text: &str) {
        if let (Reply::Pipe, Some(p)) = (r, &self.cfg.pipe) {
            let mut o = p.clone().into_os_string();
            o.push(".out");
            let _ = std::fs::write(o, text);
            eprint!("[hj] 管道结果:\n{text}");
        }
    }

    /// 管道文件：一行一条命令。`[0-9]t` 切换，`[0-9]d` 导出（选中该层），`d` 导出，`l` 列表，`r` 区域，`[0-9]on|off`。
    /// 能建 FIFO 就用 FIFO；否则（这台设备上 SELinux 不让 shell 建 fifo_file）退化成被轮询的普通文件：`echo 3t >> 文件` 或 `>` 都行。
    fn pipe_loop(self: &Arc<Self>) {
        let Some(path) = self.cfg.pipe.clone() else { return };
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        if unsafe { libc::mkfifo(c.as_ptr(), 0o666) } == 0 {
            unsafe { libc::chmod(c.as_ptr(), 0o666) }; // umask 可能削掉权限
            eprintln!("[hj] 命令管道（FIFO）{}：echo 3t > 它", path.display());
            loop {
                let Ok(f) = std::fs::File::open(&path) else { return };
                for line in std::io::BufRead::lines(std::io::BufReader::new(f)).map_while(Result::ok) {
                    self.pipe_line(&line);
                }
            }
        }
        self.poll_file(&path);
    }

    /// 普通文件模式：每 100ms 看一次，处理新追加的整行；被 `>` 重写（含大小相同）则从头读。不返回。
    pub fn poll_file(self: &Arc<Self>, path: &std::path::Path) {
        if std::fs::write(path, b"").is_err() {
            eprintln!("[hj] 命令文件 {} 创建失败，管道命令不可用", path.display());
            return;
        }
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        unsafe { libc::chmod(c.as_ptr(), 0o666) };
        eprintln!("[hj] 命令文件 {}（轮询；echo 3t >> 它）", path.display());
        let (mut off, mut last, mut partial) = (0u64, None, String::new());
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let Ok(m) = std::fs::metadata(path) else { continue };
            let mt = m.modified().ok();
            if mt == last && m.len() == off {
                continue;
            }
            if mt != last && m.len() <= off {
                off = 0; // 被 `>` 重写（含大小相同的重写）
                partial.clear();
            }
            last = mt;
            let Ok(mut f) = std::fs::File::open(path) else { continue };
            let _ = std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(off));
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut f, &mut buf);
            off += buf.len() as u64;
            partial.push_str(&buf);
            while let Some(i) = partial.find('\n') {
                let line: String = partial.drain(..=i).collect();
                self.pipe_line(&line);
            }
        }
    }

    fn pipe_line(self: &Arc<Self>, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let cmd = parse_cmd(line);
        let sess = self.conn.lock().unwrap().as_ref().and_then(|c| c.sess.lock().unwrap().clone());
        match (cmd, sess) {
            (Some(c), Some(s)) => {
                s.debug.lock().unwrap().push_back(DebugReq { cmd: c, reply: Reply::Pipe });
                s.poke(self);
            }
            (None, _) => self.pipe_out(&Reply::Pipe, &format!("不认识的命令: {:?}（只有 l = 只读层列表）\n", line.trim())),
            (_, None) => self.pipe_out(&Reply::Pipe, "没有会话\n"),
        }
    }
}

/// 管道命令文法：只有 `l`（只读层列表）。
pub fn parse_cmd(line: &str) -> Option<Dbg> {
    let l = line.trim().to_ascii_lowercase();
    match l.as_str() {
        "l" => Some(Dbg::List),
        _ => None,
    }
}
