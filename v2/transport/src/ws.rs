//! WebSocket：一条连接 = 一个 `Transport`（写端 = 有界队列 + 写任务）+ 读循环（同步处理放阻塞线程）。

use std::io;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use hj_session::{Chan, Host, Transport};
use tokio::sync::mpsc;

/// 写端：同步线程往有界队列里塞（队列满 = 链路慢，编码线程在这里等 = 自然背压），写任务负责发。
struct WsTx {
    tx: mpsc::Sender<Vec<u8>>,
    close: tokio::sync::Notify,
}

impl Transport for WsTx {
    fn send(&self, chan: Chan, parts: &[&[u8]]) -> io::Result<()> {
        let n: usize = parts.iter().map(|p| p.len()).sum();
        let mut m = Vec::with_capacity(1 + n);
        m.push(chan.tag());
        for p in parts {
            m.extend_from_slice(p);
        }
        self.tx.blocking_send(m).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "WebSocket 已关闭"))
    }

    fn close(&self) {
        self.close.notify_one();
    }

    fn stats(&self) -> hj_session::LinkStats {
        hj_session::LinkStats { rtt_us: 0, queued_bytes: (self.tx.max_capacity() - self.tx.capacity()) as u64 }
    }
}

pub fn upgrade(host: Arc<Host>, u: WebSocketUpgrade) -> Response {
    u.max_message_size(64 << 20).on_upgrade(move |sock| run(host, sock))
}

async fn run(host: Arc<Host>, sock: WebSocket) {
    let (mut sink, mut stream) = sock.split();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let t = Arc::new(WsTx { tx, close: tokio::sync::Notify::new() });
    let conn = host.connect(t.clone());
    // 写任务
    let t2 = t.clone();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => if sink.send(Message::Binary(m.into())).await.is_err() { break },
                    None => break,
                },
                _ = t2.close.notified() => { let _ = sink.send(Message::Close(None)).await; break }
            }
        }
    });
    // 读循环：消息处理是同步的（会在锁里干活），放到阻塞线程，按序处理
    let (stx, mut srx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (h2, c2) = (host.clone(), conn.clone());
    let proc = tokio::task::spawn_blocking(move || {
        while let Some(m) = srx.blocking_recv() {
            if !h2.on_message(&c2, &m) {
                break;
            }
        }
    });
    while let Some(Ok(m)) = stream.next().await {
        match m {
            Message::Binary(b) => {
                if stx.send(b.to_vec()).is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    drop(stx);
    let _ = proc.await;
    host.disconnect(&conn);
    writer.abort();
}
