//! `Platform` 的 Kotlin 实现：session 的调用 → 命令队列（`waitEvents` 取走）；开会话阻塞到 Kotlin 回报就绪。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::*};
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
}

#[derive(Default)]
pub struct KotlinPlatform {
    q: Mutex<VecDeque<Vec<u8>>>,
    cv: Condvar,
    closed: AtomicBool,
    ready: (Mutex<Option<Result<i32, String>>>, Condvar),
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
                let mut p = k.code.to_le_bytes().to_vec();
                p.extend_from_slice(&[k.down as u8, 0]);
                p.extend_from_slice(&k.t.to_le_bytes());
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
            Input::Text(_) => {} // 未实现
        }
    }
}
