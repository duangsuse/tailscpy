//! WebTransport（wtransport）：浏览器 `navigator.webTransport.connect(url, {serverCertificateHashes})`，
//! 连上后开一条双向流当数据通道，一条消息 = `u32 小端长度 | 通道标签 | 载荷`（与 WASM 侧 out 缓冲同格式）。

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use base64::Engine;
use hj_session::{Chan, Host, Transport};
use tokio::sync::mpsc;
use wtransport::{Endpoint, Identity, ServerConfig};

struct WtTx {
    tx: mpsc::Sender<Vec<u8>>,
    close: tokio::sync::Notify,
}

impl Transport for WtTx {
    fn send(&self, chan: Chan, parts: &[&[u8]]) -> io::Result<()> {
        let n: usize = parts.iter().map(|p| p.len()).sum();
        let mut m = Vec::with_capacity(5 + n);
        m.extend_from_slice(&((1 + n) as u32).to_le_bytes());
        m.push(chan.tag());
        for p in parts {
            m.extend_from_slice(p);
        }
        self.tx.blocking_send(m).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "WebTransport 已关闭"))
    }

    fn close(&self) {
        self.close.notify_one();
    }
}

/// 起 WebTransport 端点（失败只打日志，页面会退回 WebSocket）。证书 SHA-256（base64）写进 `host.qt_cert`（`GET /cert`）。
pub fn spawn(host: Arc<Host>, addr: SocketAddr) {
    let names = ["localhost".to_string(), addr.ip().to_string(), "127.0.0.1".to_string()];
    let identity = match Identity::self_signed(names) {
        Ok(i) => i,
        Err(e) => return eprintln!("[hj] 自签证书生成失败（{e}）"),
    };
    let hash = base64::engine::general_purpose::STANDARD.encode(identity.certificate_chain().as_slice()[0].hash().as_ref());
    let cfg = ServerConfig::builder()
        .with_bind_address(addr)
        .with_identity(identity)
        .keep_alive_interval(Some(std::time::Duration::from_secs(3)))
        .max_idle_timeout(Some(std::time::Duration::from_secs(30)))
        .expect("idle timeout")
        .build();
    let ep = match Endpoint::server(cfg) {
        Ok(e) => e,
        Err(e) => return eprintln!("[hj] WebTransport 起不来（{e}）→ 用 WebSocket"),
    };
    eprintln!("[hj] WebTransport：https://{}:{}/ （证书 hash {hash}）", addr.ip(), addr.port());
    *host.qt_cert.lock().unwrap() = Some(hash);
    tokio::spawn(async move {
        loop {
            let incoming = ep.accept().await;
            let host = host.clone();
            tokio::spawn(async move {
                let Ok(req) = incoming.await else { return };
                let Ok(conn) = req.accept().await else { return };
                run(host, conn).await;
            });
        }
    });
}

async fn run(host: Arc<Host>, conn: wtransport::Connection) {
    let Ok((mut send, mut recv)) = conn.accept_bi().await else { return };
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let t = Arc::new(WtTx { tx, close: tokio::sync::Notify::new() });
    let c = host.connect(t.clone());
    let t2 = t.clone();
    let conn2 = conn.clone();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => if send.write_all(&m).await.is_err() { break },
                    None => break,
                },
                _ = t2.close.notified() => { conn2.close(0u32.into(), b"replaced"); break }
            }
        }
    });
    let (stx, mut srx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (h2, c2) = (host.clone(), c.clone());
    let proc = tokio::task::spawn_blocking(move || {
        while let Some(m) = srx.blocking_recv() {
            if !h2.on_message(&c2, &m) {
                break;
            }
        }
    });
    // 读：u32 小端长度 | 标签 | 载荷
    'outer: loop {
        let mut len = [0u8; 4];
        if recv.read_exact(&mut len).await.is_err() {
            break;
        }
        let n = u32::from_le_bytes(len) as usize;
        if n == 0 || n > (64 << 20) {
            break;
        }
        let mut msg = vec![0u8; n];
        if recv.read_exact(&mut msg).await.is_err() {
            break 'outer;
        }
        if stx.send(msg).is_err() {
            break;
        }
    }
    drop(stx);
    let _ = proc.await;
    host.disconnect(&c);
    writer.abort();
}
