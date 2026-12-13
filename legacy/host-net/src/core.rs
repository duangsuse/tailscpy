//! B 端核心状态与编码线程。和网络层（net.rs）、JNI（lib.rs）解耦：编码线程只往“当前连接”的 tx 通道放字节。
//! 编码线程：来帧才干活（没有新帧就是零流量，不用定时器驱动）；在途未确认字节超过上限时暂停，恢复后取最新一帧编一次（10 §6）。

use rd::enc::Encoder;
use rd::params::Params;
use rd::wire::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 当前连接（同一时刻只服务一个 A，50 §3）
pub struct Conn {
    pub id: u64,
    pub ctl: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    pub tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    pub conn: Option<wtransport::Connection>,   // 虚拟 A（va.rs）没有真连接
}

#[derive(Default)]
pub struct StatsAcc {
    pub layers: [u64; 3],          // bg lit fg
    pub by_kind: Vec<(String, u64)>,
    pub tx_msgs: u64,
    pub frames: u64,               // 编出非空 Tx 的次数
    pub rows_sent: u64,
    pub enc_ms_total: f64,
    pub enc_ms_last: f64,
    pub tx_bytes: u64,
}

#[derive(Default)]
struct Work { dirty: bool, kick: bool, last: Option<Instant>, first: Option<Instant>, kick_at: Option<Instant> }

pub struct Frame { pub buf: Vec<u8>, pub w: usize, pub h: usize }

pub struct Core {
    pub up_tx: Sender<String>,
    pub up_rx: Mutex<Receiver<String>>,
    pub params: Mutex<Params>,
    pub apps: Mutex<Vec<AppInfo>>,
    pub token: String,
    pub conn: Mutex<Option<Conn>>,
    pub conn_seq: AtomicU64,
    pub enc: Mutex<Option<Encoder>>,
    pub frame: Mutex<Frame>,
    work: Mutex<Work>,
    cv: Condvar,
    pub tx_seq: AtomicU64,
    pub sent: AtomicU64,
    pub acked: AtomicU64,
    pending: Mutex<VecDeque<(u64, u64)>>,   // (tx seq, 累计发出字节)
    pub stats: Mutex<StatsAcc>,
    pub rev: AtomicU64,
    pub t0: Instant,
    pub last_push: Mutex<Instant>,
    pub deferring: std::sync::atomic::AtomicBool,
    pub va: Mutex<Option<crate::va::VaState>>,
    /// 采集头移动请求（JSON：px / v / x / y），Kotlin 的注入线程用 `Native.nextMove` 阻塞取
    pub moves: Mutex<VecDeque<String>>,
    pub mv_cv: Condvar,
    /// 待执行点击要求的采集头目标（调度 ①）
    pub tap_want: Mutex<Option<i64>>,
}

pub const PAGE: PageId = 1;

impl Core {
    pub fn new(token: String) -> Arc<Core> {
        let (up_tx, up_rx) = std::sync::mpsc::channel();
        Arc::new(Core {
            up_tx, up_rx: Mutex::new(up_rx), params: Mutex::new(Params::new()), apps: Mutex::new(vec![]), token,
            conn: Mutex::new(None), conn_seq: AtomicU64::new(0), enc: Mutex::new(None), frame: Mutex::new(Frame { buf: vec![], w: 0, h: 0 }),
            work: Mutex::new(Work::default()), cv: Condvar::new(), tx_seq: AtomicU64::new(0), sent: AtomicU64::new(0), acked: AtomicU64::new(0),
            pending: Mutex::new(VecDeque::new()), stats: Mutex::new(StatsAcc::default()), rev: AtomicU64::new(0), t0: Instant::now(), last_push: Mutex::new(Instant::now()), deferring: std::sync::atomic::AtomicBool::new(false), va: Mutex::new(None),
            moves: Mutex::new(VecDeque::new()), mv_cv: Condvar::new(), tap_want: Mutex::new(None),
        })
    }

    /// 新连接就位：旧连接留下的在途计数作废
    pub fn reset_flow(&self) { self.pending.lock().unwrap().clear(); let s = self.sent.load(Ordering::Relaxed); self.acked.store(s, Ordering::Relaxed); }

    pub fn up_event(&self, json: String) { let _ = self.up_tx.send(json); }

    pub fn notify_frame(&self) {
        let mut w = self.work.lock().unwrap(); let now = Instant::now(); *self.last_push.lock().unwrap() = now;
        w.dirty = true; w.last = Some(now); if w.first.is_none() { w.first = Some(now) }
        drop(w); self.cv.notify_all()
    }
    pub fn kick(&self) { self.work.lock().unwrap().kick = true; self.cv.notify_all() }
    /// 过一会儿再编一次（压后的照片条带等 A11y 提案）。不睡编码线程：到点由等活循环自己醒
    fn kick_later(&self, ms: u64) { let mut w = self.work.lock().unwrap(); let t = Instant::now() + Duration::from_millis(ms); if w.kick_at.map_or(true, |k| t < k) { w.kick_at = Some(t) } }
    /// 未确认的 Tx 条数（帧数背压，mm1 的 MAX_UNSHOWN 思路）
    fn inflight_tx(&self) -> usize { self.pending.lock().unwrap().len() }
    pub fn wake(&self) { self.cv.notify_all() }

    pub fn inflight(&self) -> u64 { self.sent.load(Ordering::Relaxed).saturating_sub(self.acked.load(Ordering::Relaxed)) }

    pub fn on_ack(&self, seq: u64) {
        let mut p = self.pending.lock().unwrap();
        let mut cum = None;
        while let Some(&(s, c)) = p.front() { if s <= seq { cum = Some(c); p.pop_front(); } else { break } }
        if let Some(c) = cum { self.acked.fetch_max(c, Ordering::Relaxed); }
        drop(p); self.cv.notify_all();
    }

    pub fn send_ctl(&self, d: &Down) -> bool {
        match self.conn.lock().unwrap().as_ref() { Some(c) => c.ctl.send(frame(d)).is_ok(), None => false }
    }

    /// 在 tx 流上发一条（带 seq）；返回是否进了队列。`seq_of` 由调用方在构造消息时用 `next_seq` 取。
    pub fn next_seq(&self) -> u64 { self.tx_seq.fetch_add(1, Ordering::Relaxed) + 1 }

    pub fn send_tx(&self, seq: u64, d: &Down) -> bool { self.send_tx_bytes(seq, frame(d)) }
    pub fn send_tx_bytes(&self, seq: u64, bytes: Vec<u8>) -> bool {
        let n = bytes.len() as u64;
        let Some(tx) = self.conn.lock().unwrap().as_ref().map(|c| c.tx.clone()) else { return false };
        let cum = self.sent.fetch_add(n, Ordering::Relaxed) + n;
        self.pending.lock().unwrap().push_back((seq, cum));
        tx.blocking_send(bytes).is_ok()
    }

    /// 新会话 / 重连 / `Resync`：A 的缓存作废，整屏重发。
    pub fn begin(&self, w: usize, h: usize) {
        // 新会话 / 重连 / Resync：A 的一切作废。在途账也清掉——A 不会再确认 Resync 之前的 Tx，留着会把帧数背压永远卡住
        self.reset_flow();
        let regions = {
            let mut e = self.enc.lock().unwrap();
            let p = self.params.lock().unwrap().clone();
            match e.as_mut() { Some(en) if en.w == w && en.h == h => en.reset_all(&p), _ => *e = Some(Encoder::new(w, h)) }
            e.as_ref().unwrap().regions()
        };
        *self.stats.lock().unwrap() = StatsAcc::default();
        self.rev.store(0, Ordering::Relaxed);
        let seq = self.next_seq();
        self.send_tx(seq, &Down::Page { seq, id: PAGE, op: PageOp::Replace, temp: true, modal: None, at_root: true, regions });
        self.kick();
    }

    /// 链路空闲：没有待编的帧 / 催促 / 压后条带，发出的都已被 A 应用，且最近一次推帧已过去一段时间
    pub fn is_idle(&self) -> bool {
        let w = self.work.lock().unwrap();
        let applied = self.va.lock().unwrap().as_ref().map_or(self.tx_seq.load(Ordering::Relaxed), |v| v.applied_seq);
        !w.dirty && !w.kick && !self.deferring.load(Ordering::Relaxed) && applied == self.tx_seq.load(Ordering::Relaxed)
            && self.last_push.lock().unwrap().elapsed() >= Duration::from_millis(250)
    }

    pub fn end(&self) { *self.enc.lock().unwrap() = None; self.moves.lock().unwrap().clear(); *self.tap_want.lock().unwrap() = None }

    pub fn now_ms(&self) -> u64 { self.t0.elapsed().as_millis() as u64 }

    /// 调度采集头（30 §4）：只在帧编完 / A 视口变了 / 有点击待执行时调用，不用定时器
    pub fn schedule(&self) {
        let p = self.params.lock().unwrap().clone();
        let tgt = *self.tap_want.lock().unwrap();
        let mv = self.enc.lock().unwrap().as_mut().and_then(|e| e.want_move(&p, self.now_ms(), tgt));
        if let Some((px, v, x, y)) = mv {
            let mut q = self.moves.lock().unwrap(); q.clear();
            q.push_back(format!(r#"{{"px":{px},"v":{v},"x":{x},"y":{y}}}"#)); drop(q); self.mv_cv.notify_all();
        }
    }
    pub fn next_move(&self, timeout: Duration) -> Option<String> {
        let mut q = self.moves.lock().unwrap();
        if q.is_empty() { q = self.mv_cv.wait_timeout(q, timeout).unwrap().0 }
        q.pop_front()
    }
    pub fn view(&self, y: i64) { if let Some(e) = self.enc.lock().unwrap().as_mut() { e.set_view(y) } self.schedule() }
    /// A11y 的 Scroll 提案：`[x,y,w,h,能往回,能往前]` 或 `[]`
    pub fn scroll_proposal(&self, json: &str) {
        let v: Vec<f64> = serde_json::from_str(json).unwrap_or_default();
        let r = (v.len() >= 6).then(|| (Rect { x: v[0] as u32, y: v[1] as u32, w: v[2] as u32, h: v[3] as u32 }, v[4] != 0.0, v[5] != 0.0));
        if let Some(e) = self.enc.lock().unwrap().as_mut() { e.propose_scroll(r) }
        self.kick();
    }
    /// 点击换算 + 点前校验（30 §6）：内容 y → 屏幕 y；不在采集范围就先移采集头（调度 ①），最多等 wait
    pub fn resolve_tap(&self, cy: i64, wait: Duration) -> String {
        let t = Instant::now();
        loop {
            let r = self.enc.lock().unwrap().as_ref().map(|e| e.tap_target(cy));
            match r {
                None => return format!(r#"{{"ok":true,"sy":{cy}}}"#),
                Some(Ok(sy)) => { *self.tap_want.lock().unwrap() = None; return format!(r#"{{"ok":true,"sy":{sy}}}"#) }
                Some(Err(None)) => { *self.tap_want.lock().unwrap() = None; self.kick(); return r#"{"ok":false,"why":"Stale"}"#.into() }
                Some(Err(Some(target))) => { *self.tap_want.lock().unwrap() = Some(target); self.schedule() }
            }
            if t.elapsed() >= wait { *self.tap_want.lock().unwrap() = None; return r#"{"ok":false,"why":"timeout"}"#.into() }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn stats_down(&self) -> Down {
        let s = self.stats.lock().unwrap();
        let conn_rtt = self.conn.lock().unwrap().as_ref().map(|c| c.conn.as_ref().map_or(0.0, |x| x.rtt().as_secs_f64() * 1000.0)).unwrap_or(0.0);
        Down::Stats(Stats {
            layers: vec![("bg".into(), s.layers[0]), ("lit".into(), s.layers[1]), ("fg".into(), s.layers[2])],
            saved: vec![],
            extra: vec![
                ("t_ms".into(), self.t0.elapsed().as_secs_f64() * 1000.0), ("tx_bytes".into(), s.tx_bytes as f64), ("frames".into(), s.frames as f64),
                ("rows".into(), s.rows_sent as f64), ("enc_ms".into(), s.enc_ms_last), ("enc_ms_total".into(), s.enc_ms_total),
                ("inflight".into(), self.inflight() as f64), ("rtt_ms".into(), conn_rtt),
            ],
        })
    }
}

/// 编码线程。永不返回。
///
/// 节奏（照 mm1 的 `Capture::take`）：来新帧就编，只是两次编码之间至少隔 `min_frame_ms`（帧率上限），
/// 期间到的中间帧自然被最新帧覆盖（规则 2：编码基准是 A 已有的内容，不是上一帧）。
/// 背压按帧数：未确认的 Tx 超过 `inflight_tx` 条就不编；`inflight_kb` 只作字节兜底。
/// 原先的“安静 40 ms 再编、最多拖 200 ms”在连续滚动 / 动画时每 200 ms 才编一次（≈5 fps），已删除。
pub fn encoder_loop(core: Arc<Core>) {
    let mut last_enc: Option<Instant> = None;
    loop {
        // 1. 等活：有新帧 / 有人催 / 定时催到点，并且有连接、有会话、背压允许、离上次编码够久
        {
            let mut w = core.work.lock().unwrap();
            loop {
                let (min_ms, cap_tx, cap_b) = { let p = core.params.lock().unwrap(); (p.get("min_frame_ms"), p.get("inflight_tx") as usize, (p.get("inflight_kb") * 1024.0) as u64) };
                if w.kick_at.is_some_and(|k| Instant::now() >= k) { w.kick = true; w.kick_at = None }
                let has = (w.dirty || w.kick) && core.conn.lock().unwrap().is_some() && core.enc.lock().unwrap().is_some();
                let flow_ok = core.inflight_tx() < cap_tx.max(1) && core.inflight() <= cap_b;
                let gap = last_enc.map_or(Duration::ZERO, |t| Duration::from_secs_f64(min_ms / 1000.0).saturating_sub(t.elapsed()));
                if has && flow_ok && gap.is_zero() { break }
                // 只在需要时醒：帧率上限的剩余时间、定时催、或被通知（新帧 / Ack / 参数）
                let mut to = Duration::from_millis(200);
                if has && flow_ok { to = to.min(gap) }
                if let Some(k) = w.kick_at { to = to.min(k.saturating_duration_since(Instant::now())) }
                w = core.cv.wait_timeout(w, to.max(Duration::from_millis(1))).unwrap().0;
            }
            w.dirty = false; w.kick = false; w.first = None;
        }
        last_enc = Some(Instant::now());
        // 2. 编
        let p = core.params.lock().unwrap().clone();
        let t = Instant::now();
        let (ops, rows, defer, regions, kick_ms, notes) = {
            let mut g = core.enc.lock().unwrap();
            let Some(enc) = g.as_mut() else { continue };
            { let f = core.frame.lock().unwrap(); if f.w == enc.w && f.h == enc.h { enc.push_frame(&f.buf, f.w * 4); } }
            let o = enc.encode(&p, core.now_ms()); (o.ops, o.rows, o.defer, o.regions, o.kick_ms, std::mem::take(&mut enc.notes))
        };
        for n in notes { println!("[hj-enc] {n}") }
        core.deferring.store(defer, Ordering::Relaxed);
        if defer { core.kick_later(50) }   // 有压后的条带：50 ms 后再编（等 A11y 提案），不睡线程
        if let Some(ms) = kick_ms { core.kick_later(ms) }   // 滚动停稳后要写右缘窄带 / 整行复核：到点再编一次
        // 区域变了：先在同一条有序流上发 Page{Replace}（A 据此重建画布），再发 Tx
        if let Some(regions) = regions {
            let seq = core.next_seq();
            core.send_tx(seq, &Down::Page { seq, id: PAGE, op: PageOp::Replace, temp: true, modal: None, at_root: true, regions });
        }
        core.schedule();
        if ops.is_empty() { continue }
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        // 3. 统计：按 Op 的线上字节（postcard 每个 Op 编一次；整条 Tx 只在发送时编一次）
        let mut layers = [0u64; 3]; let mut kinds: Vec<(&'static str, u64)> = vec![];
        for op in &ops {
            let n = op_wire_len(op);
            let li = match op.layer() { "bg" => 0, "lit" => 1, _ => 2 };
            layers[li] += n;
            match kinds.iter_mut().find(|k| k.0 == op.kind()) { Some(k) => k.1 += n, None => kinds.push((op.kind(), n)) }
        }
        let seq = core.next_seq(); let rev = core.rev.fetch_add(1, Ordering::Relaxed) as u32 + 1;
        let bytes = frame(&Down::Tx { seq, page: PAGE, rev, ops });
        let n = bytes.len() as u64;
        if core.send_tx_bytes(seq, bytes) {
            let mut s = core.stats.lock().unwrap();
            for i in 0..3 { s.layers[i] += layers[i] }
            for (k, b) in kinds { match s.by_kind.iter_mut().find(|x| x.0 == k) { Some(x) => x.1 += b, None => s.by_kind.push((k.to_string(), b)) } }
            s.frames += 1; s.rows_sent += rows as u64; s.enc_ms_last = ms; s.enc_ms_total += ms; s.tx_bytes += n; s.tx_msgs += 1;
        }
    }
}

/// 一个 Op 的线上字节数（不分配整份 postcard：大块数据只算长度）
fn op_wire_len(op: &Op) -> u64 {
    match op {
        Op::Lit { data, .. } | Op::Image { data, .. } | Op::SpriteDef { data, .. } => data.len() as u64 + 24,
        _ => to_postcard(op).len() as u64,
    }
}
