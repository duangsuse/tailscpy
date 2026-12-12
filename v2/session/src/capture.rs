//! 抓屏槽：平台层（Kotlin ImageReader 回调）交最新一帧，编码线程取走；只留最新帧，丢中间帧。

use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use std::sync::Arc;
use crate::marks::{FrameMarks, Marks};


pub struct CapInner {
    latest: Vec<u32>,
    seq: u64,
    at: Instant,
    fm: FrameMarks,
    w: usize,
    h: usize,
}

pub enum Take {
    Frame(u64, Instant, FrameMarks),
    Wake,
    /// 等到 `idle` 时刻还没有新帧（S2 停稳补发）。
    Idle,
    Stop,
}

pub struct Capture {
    m: Mutex<CapInner>,
    cv: Condvar,
    marks: Arc<Marks>,
}

impl Capture {
    pub fn new(marks: Arc<Marks>) -> Self {
        Self { m: Mutex::new(CapInner { latest: Vec::new(), seq: 0, at: Instant::now(), fm: FrameMarks::default(), w: 0, h: 0 }), cv: Condvar::new(), marks }
    }

    pub fn expect(&self, w: usize, h: usize) {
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
    pub fn take(&self, last: u64, spare: &mut Vec<u32>, stop: &AtomicBool, wake: &AtomicBool, not_before: Instant, idle: Option<Instant>) -> Take {
        let mut m = self.m.lock().unwrap();
        while m.seq == last {
            if stop.load(Acquire) {
                return Take::Stop;
            }
            if wake.load(Acquire) {
                return Take::Wake;
            }
            let mut wait = Duration::from_millis(100);
            if let Some(t) = idle {
                match t.checked_duration_since(Instant::now()) {
                    Some(d) if !d.is_zero() => wait = wait.min(d),
                    _ => return Take::Idle,
                }
            }
            m = self.cv.wait_timeout(m, wait).unwrap().0;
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

    pub fn wake(&self) {
        let _g = self.m.lock().unwrap();
        self.cv.notify_all();
    }
}

