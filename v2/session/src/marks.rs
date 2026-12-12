//! 输入 → 画面 链路打点（跨 Kotlin / Rust 同一时钟）。

use std::sync::atomic::{AtomicU64, Ordering::*};
use std::time::Instant;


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
    pub fn new() -> Self {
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

