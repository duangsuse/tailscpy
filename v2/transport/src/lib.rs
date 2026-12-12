//! 传输层：一个端口号，两种协议。
//! - TCP：axum（HTTP 静态页面、管理端点、`/ws` WebSocket）。回环必开；Tailscale 网卡有就加（**不得 0.0.0.0**）。
//! - UDP：wtransport（WebTransport，浏览器用 `serverCertificateHashes` 固定自签证书）。只在 Tailscale 网卡上。
//!
//! 线格式与 mm2 一致：WS 消息 = 1 字节通道标签 + 载荷；WT 数据流上一条消息 = `u32 小端长度 | 通道标签 | 载荷`。

mod http;
mod wt;
mod ws;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use hj_session::Host;

pub struct Opts {
    pub port: u16,
    pub webdir: PathBuf,
    /// 同时监听 Tailscale 网卡（TCP + UDP）。没有 tailscale0 就只留回环。
    pub tailscale: bool,
    /// 额外在这个地址上开 WebTransport（UDP，同端口号）；测试用（回环上验证 WT 路径）。
    pub wt_ip: Option<Ipv4Addr>,
    /// 额外监听的地址（S5 同网段 A/B 用；默认 None。只由 `$MM2DIR/bind_ip` 文件显式打开）。HTTP / WS 与 WT 都绑。
    pub extra_ip: Option<Ipv4Addr>,
}

/// 起传输层（自带 tokio 运行时线程）。回环端口绑不上返回 Err；其余失败只打日志。
pub fn spawn(host: Arc<Host>, o: Opts) -> std::io::Result<()> {
    let lo = std::net::TcpListener::bind(("127.0.0.1", o.port))?;
    lo.set_nonblocking(true)?;
    let ts = if o.tailscale { tailscale_ipv4() } else { None };
    if o.tailscale && ts.is_none() {
        eprintln!("[hj] 没找到 tailscale0 网卡 → 只能走 adb 转发");
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("hj-net").enable_all().build()?;
    std::thread::Builder::new().name("hj-net-main".into()).spawn(move || {
        rt.block_on(async move {
            let app = http::router(host.clone(), o.webdir.clone());
            serve_tcp(lo, app.clone());
            if let Some(ip) = ts {
                match std::net::TcpListener::bind((ip, o.port)).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
                    Ok(l) => {
                        eprintln!("[hj] Tailscale 直连：ws://{ip}:{}/ws（令牌见 token 文件）", o.port);
                        serve_tcp(l, app.clone());
                    }
                    Err(e) => eprintln!("[hj] Tailscale 网卡绑定失败（{e}）→ 只能走 adb 转发"),
                }
            }
            if let Some(ip) = o.extra_ip {
                match std::net::TcpListener::bind((ip, o.port)).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
                    Ok(l) => {
                        eprintln!("[hj] 额外监听（bind_ip）：http://{ip}:{}/", o.port);
                        serve_tcp(l, app.clone());
                    }
                    Err(e) => eprintln!("[hj] bind_ip {ip} 绑定失败（{e}）"),
                }
            }
            if let Some(ip) = o.extra_ip.or(o.wt_ip).or(ts) {
                wt::spawn(host, SocketAddr::new(ip.into(), o.port));
            }
            std::future::pending::<()>().await
        })
    })?;
    Ok(())
}

fn serve_tcp(l: std::net::TcpListener, app: axum::Router) {
    let l = tokio::net::TcpListener::from_std(l).expect("tokio listener");
    tokio::spawn(async move {
        if let Err(e) = axum::serve(l, app).await {
            eprintln!("[hj] HTTP 服务退出: {e}");
        }
    });
}

/// Tailscale 网卡的 IPv4。找不到返回 None。
pub fn tailscale_ipv4() -> Option<Ipv4Addr> {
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
                    found = Some(Ipv4Addr::from(u32::from_be((*sin).sin_addr.s_addr)));
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(addrs);
        found
    }
}
