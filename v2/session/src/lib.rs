//! 活镜会话层（goal-v2 §3 的 `session`）：编码调度、背压、输入队列、统计、语料录制。
//! 只依赖两个 trait：[`Transport`]（一条连接的写端）与 [`Platform`]（B 端 Android）。
//! 网络（axum WS / wtransport）在 `hj-transport`，JNI 在 `hj-host`。
//!
//! 线程：传输的读线程调 `Host::on_message`（同步处理，别阻塞）；每个会话一个编码线程；平台层的抓屏回调调 `Capture::submit`。

pub mod admin;
pub mod capture;
mod host;
pub mod iface;
pub mod keys;
pub mod marks;
pub mod presets;
pub mod rec;
pub mod stats;

pub use capture::Capture;
pub use host::{Config, Conn, Host};
pub use iface::{Chan, LinkStats, OpenReq, Platform, Transport};
pub use marks::{FrameMarks, Marks};
