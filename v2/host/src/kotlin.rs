//! `Platform` 的 Kotlin 实现：session 的调用 → 命令队列（`waitEvents` 取走）；开会话阻塞到 Kotlin 回报就绪。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use hj_proto::{Gesture, Input};
use hj_session::{OpenReq, Platform};

pub mod cmd {
    pub const OPEN: u8 = 1;
    pub const CLOSE: u8 = 2;
    pub const TOUCH: u8 = 3;
    pub const KEY: u8 = 4;
    pub const WHEEL: u8 = 5;
    pub const GESTURE: u8 = 6;
    /// 载荷 = UTF-8 文字：把 B 的剪贴板设成它。
    pub const CLIP_SET: u8 = 7;
    /// 载荷 = rid u32：读剪贴板，Kotlin 用 `Native.clipReply(rid, 文字)` 回报。
    pub const CLIP_GET: u8 = 8;
    /// 载荷 = UTF-8 文字：在焦点处输入。
    pub const TEXT: u8 = 9;
}

/// 读剪贴板最长等多久（Kotlin 一次 binder 调用，正常几十毫秒）。
const CLIP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct KotlinPlatform {
    q: Mutex<VecDeque<Vec<u8>>>,
    cv: Condvar,
    closed: AtomicBool,
    ready: (Mutex<Option<Result<i32, String>>>, Condvar),
    /// 读剪贴板的在途请求：rid → 结果（None = 还没回）。
    clips: (Mutex<HashMap<u32, Option<String>>>, Condvar),
    next_clip: AtomicU32,
}

impl KotlinPlatform {
    /// 记录 = kind u8 | 0 | 载荷长度 u16 小端 | 载荷
    fn push(&self, kind: u8, payload: &[u8]) {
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

    pub fn close_queue(&self) {
        self.closed.store(true, Release);
        self.cv.notify_all();
    }

    /// Kotlin 回报剪贴板内容（`Native.clipReply`）。请求已超时放弃的回报直接丢掉。
    pub fn clip_reply(&self, rid: u32, text: String) {
        let mut g = self.clips.0.lock().unwrap();
        if let Some(slot) = g.get_mut(&rid) {
            *slot = Some(text);
            self.clips.1.notify_all();
        }
    }

    /// Kotlin 回报会话（虚拟屏 + 应用）是否就绪。
    pub fn session_ready(&self, r: Result<i32, String>) {
        *self.ready.0.lock().unwrap() = Some(r);
        self.ready.1.notify_all();
    }
}

impl Platform for KotlinPlatform {
    fn open(&self, r: &OpenReq) -> Result<i32, String> {
        *self.ready.0.lock().unwrap() = None;
        let mut p = Vec::new();
        for v in [r.w as i32, r.h as i32, r.dpi as i32, r.fps as i32] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(r.pkg.as_bytes());
        self.push(cmd::OPEN, &p);
        let t = Instant::now();
        let mut g = self.ready.0.lock().unwrap();
        loop {
            if let Some(r) = g.take() {
                return r;
            }
            let left = Duration::from_secs(20).saturating_sub(t.elapsed());
            if left.is_zero() {
                return Err("B 端 20 秒内没有建好会话".into());
            }
            g = self.ready.1.wait_timeout(g, left).unwrap().0;
        }
    }

    fn close(&self) {
        self.push(cmd::CLOSE, &[]);
    }

    fn inject(&self, ev: &Input) {
        match ev {
            Input::Touch(t) => {
                let mut p = vec![t.id, t.phase as u8, t.pressure, 0];
                p.extend_from_slice(&t.x.to_le_bytes());
                p.extend_from_slice(&t.y.to_le_bytes());
                p.extend_from_slice(&t.t.to_le_bytes());
                self.push(cmd::TOUCH, &p);
            }
            Input::Key(k) => {
                // code u16 | down u8 | 0 | t u32 | meta u16
                let mut p = k.code.to_le_bytes().to_vec();
                p.extend_from_slice(&[k.down as u8, 0]);
                p.extend_from_slice(&k.t.to_le_bytes());
                p.extend_from_slice(&k.meta.to_le_bytes());
                self.push(cmd::KEY, &p);
            }
            Input::Wheel(w) => {
                let p: Vec<u8> = [w.at.x, w.at.y, w.dx, w.dy].iter().flat_map(|f| f.to_le_bytes()).collect();
                self.push(cmd::WHEEL, &p);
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
                self.push(cmd::GESTURE, &p);
            }
            Input::Text(t) => self.push(cmd::TEXT, t.as_bytes()),
            Input::Clip(t) => self.push(cmd::CLIP_SET, t.as_bytes()),
        }
    }

    fn clip_get(&self) -> Result<String, String> {
        let rid = self.next_clip.fetch_add(1, Relaxed);
        self.clips.0.lock().unwrap().insert(rid, None);
        self.push(cmd::CLIP_GET, &rid.to_le_bytes());
        let t = Instant::now();
        let mut g = self.clips.0.lock().unwrap();
        loop {
            if let Some(Some(_)) = g.get(&rid) {
                return Ok(g.remove(&rid).flatten().unwrap_or_default());
            }
            let left = CLIP_TIMEOUT.saturating_sub(t.elapsed());
            if left.is_zero() {
                g.remove(&rid);
                return Err("B 端读剪贴板超时".into());
            }
            g = self.clips.1.wait_timeout(g, left).unwrap().0;
        }
    }
}
