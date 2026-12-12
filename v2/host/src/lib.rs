//! B 端 Rust 热路径：HTTP/WebSocket 服务、会话、编码线程。经 JNI 被 Kotlin 守护进程（app_process）加载。
//! Kotlin 负责平台（虚拟屏、ImageReader、注入、起应用），Rust 负责字节：Kotlin 把像素交给 `submit`，
//! 把命令（开会话、触摸……）通过一块共享的直接缓冲从 `waitEvents` 取走。没有 Rust→Java 的回调，也就不用缓存 JavaVM。

pub mod quic;
pub mod rec;
pub mod server;
pub mod stats;
pub mod ws;

mod jni_api;
