//! 单独跑 B 端服务（不带 Kotlin 平台层）：用来验证传输与页面。
//!
//! 用法: cargo run --release -p hj-host --example serve -- [端口=$MM2_PORT 或 8200] [令牌=64位十六进制]
//! 会监听：127.0.0.1:端口（adb 转发用）+ Tailscale 网卡同端口（产品路径，直连）。
//! 没有 Kotlin 那边送帧，所以画面是黑的，但握手/输入/统计都能看。

use hj_host::server::{Cfg, Server};
use hj_proto::Token;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let port: u16 = a.first().and_then(|s| s.parse().ok()).unwrap_or_else(|| std::env::var("MM2_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(8200));
    let tok: Token = match a.get(1) {
        Some(t) if t.len() == 64 => {
            let mut out = [0u8; 32];
            for i in 0..32 {
                out[i] = u8::from_str_radix(&t[2 * i..2 * i + 2], 16).unwrap_or(0);
            }
            out
        }
        _ => [7u8; 32],
    };
    let webdir = a.get(2).cloned().unwrap_or_else(|| "viewer/web".to_string());
    let cfg = Cfg {
        port,
        webdir: webdir.into(),
        token: tok,
        whitelist: vec!["com.android.settings".into()],
        fps: 30,
        zstd_level: 3,
        hist: 4,
        sdk: 35,
        device: "pc".into(),
        pipe: None,
        tailscale: true,
    };
    let srv = Server::new(cfg);
    if let Err(e) = srv.listen() {
        eprintln!("监听失败: {e}");
        return;
    }
    println!("页面: http://127.0.0.1:{port}/?t={}", tok.iter().map(|b| format!("{b:02x}")).collect::<String>());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
