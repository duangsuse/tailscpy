//! WebTransport（QUIC）传输：浏览器 `navigator.webTransport.connect(url, {serverCertificateHashes})`。
//!
//! quinn 不带 HTTP/3 层，这里手写最小实现：客户端先发一条**双向流**，上面是 HTTP/3 的
//! CONNECT 请求（`:protocol = webtransport`），我们回 `200` 之后，这条流就当数据通道用：
//! 每条消息 = `u32 小端长度 | 通道标签 | 载荷`（和 WASM 侧 out 缓冲同格式）。
//!
//! 为什么要有它：WS over TCP 有队头阻塞（手机上丢一个包，后面全等），
//! 而浏览器端的**证书固定**（`serverCertificateHashes`）只有 WebTransport 才提供。

use std::net::SocketAddr;
use std::sync::Arc;

use base64::Engine;
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{Endpoint, ServerConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};

/// 自签证书 + 它的指纹（浏览器固定证书用）。
pub struct QuicCert {
    pub der: Vec<u8>,
    /// 私钥（PKCS#8 DER）。
    pub key_der: Vec<u8>,
    /// 证书 DER 的 SHA-256（base64）——浏览器的 `serverCertificateHashes` 要的就是它。
    pub hash_b64: String,
}

/// 生成自签证书（SAN 里带上地址与 localhost，方便本地调试）。
pub fn self_signed(names: &[String]) -> Result<QuicCert, String> {
    let ck = rcgen::generate_simple_self_signed(names.to_vec()).map_err(|e| e.to_string())?;
    let der = ck.cert.der().to_vec();
    let key_der = ck.key_pair.serialize_der();
    let hash = Sha256::digest(&der);
    Ok(QuicCert { der, key_der, hash_b64: base64::engine::general_purpose::STANDARD.encode(hash) })
}

/// 起一个 QUIC 端点（UDP）。返回 (端点, 证书)。
pub fn endpoint(cert: &QuicCert, key_der: Vec<u8>, addr: SocketAddr) -> Result<Endpoint, String> {
    let mut tls = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert.der.clone())], PrivateKeyDer::try_from(key_der).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    tls.alpn_protocols = vec![b"h3".to_vec()];
    tls.max_early_data_size = 0;
    let quic = QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?;
    let mut server = ServerConfig::with_crypto(Arc::new(quic));
    // 视频流：低延迟优先，别让 Nagle 之类的延迟
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(quinn::IdleTimeout::try_from(std::time::Duration::from_secs(30)).map_err(|e| e.to_string())?));
    server.transport_config(Arc::new(transport));
    Endpoint::server(server, addr).map_err(|e| e.to_string())
}

/// 读一条 HTTP/3 CONNECT 请求头（到空行为止）。返回 (头文本, 剩余字节)。
pub async fn read_head(stream: &mut quinn::RecvStream) -> Result<(String, Vec<u8>), String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
        let Some(n) = n else {
            return Err("CONNECT 请求头不完整".into());
        };
        if n == 0 {
            return Err("CONNECT 请求头不完整".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..p]).to_string();
            let rest = buf[p + 4..].to_vec();
            return Ok((head, rest));
        }
        if buf.len() > 64 * 1024 {
            return Err("CONNECT 请求头太大".into());
        }
    }
}

/// 回一个 HTTP/3 响应头（200 = 接受这条流）。
pub async fn write_head(stream: &mut quinn::SendStream, status: &str) -> Result<(), String> {
    stream.write_all(format!(":status = {status}\r\n\r\n").as_bytes()).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// CONNECT 请求里是不是 `webtransport`。
pub fn is_webtransport(head: &str) -> bool {
    head.lines().any(|l| {
        let l = l.trim().to_ascii_lowercase();
        l.starts_with(":protocol") && l.contains("webtransport")
    })
}

/// 一条数据通道（CONNECT 成功后）：写端 + 读端。
pub struct Stream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
}

/// 起 WebTransport 服务（独立线程 + tokio 运行时）。
///
/// `on_stream` 在 CONNECT 成功后被调用（连接 + 数据流），由调用方接管读循环。
pub fn spawn(
    addr: SocketAddr,
    cert: QuicCert,
    key_der: Vec<u8>,
    on_stream: std::sync::Arc<dyn Fn(quinn::Connection, Stream) + Send + Sync>,
) -> Result<(), String> {
    std::thread::Builder::new().name("hj-quic".into()).spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("[hj] QUIC 运行时起不来: {e}");
                return;
            }
        };
        rt.block_on(async move {
            let ep = match endpoint(&cert, key_der, addr) {
                Ok(ep) => ep,
                Err(e) => {
                    eprintln!("[hj] QUIC 端点起不来: {e}");
                    return;
                }
            };
            while let Some(incoming) = ep.accept().await {
                let Ok(conn) = incoming.await else { continue };
                let on = on_stream.clone();
                tokio::spawn(async move {
                    // 浏览器先开一条双向流，上面是 HTTP/3 的 CONNECT
                    let Ok((mut send, mut recv)) = conn.accept_bi().await else { return };
                    let Ok((head, _rest)) = read_head(&mut recv).await else { return };
                    if !is_webtransport(&head) {
                        let _ = write_head(&mut send, "400").await;
                        return;
                    }
                    if write_head(&mut send, "200").await.is_err() {
                        return;
                    }
                    on(conn, Stream { send, recv });
                });
            }
        });
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// 从数据流读一条消息（`u32 小端长度 | 通道标签 | 载荷`）。
pub async fn read_msg(recv: &mut quinn::RecvStream) -> Result<(u8, Vec<u8>), String> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.map_err(|e| e.to_string())?;
    let n = u32::from_le_bytes(len) as usize;
    if n == 0 || n > 64 << 20 {
        return Err(format!("消息长度不对: {n}"));
    }
    let mut buf = vec![0u8; n];
    recv.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
    let tag = buf[0];
    Ok((tag, buf[1..].to_vec()))
}

/// 写线程：从队列里取消息写进流（quinn 的写是异步的）。
pub async fn writer(mut send: quinn::SendStream, mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>) {
    while let Some(msg) = rx.recv().await {
        if send.write_all(&msg).await.is_err() {
            break;
        }
    }
    let _ = send.finish();
}
