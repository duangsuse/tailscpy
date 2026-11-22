//! 假的 B 端：给 mm1 查看器做浏览器级验证（不需要真机）。
//!
//! 用法: cargo run --release -p hj-mm1-viewer --example mock_b -- [端口] [web目录]
//! 然后用浏览器打开 http://127.0.0.1:<端口>/?t=<64位十六进制>&app=demo
//!
//! 做的是真的事：真的握手、真的编码帧（hj-codec）、真的走 WebSocket —— 只是画面是合成图案，
//! 没有虚拟屏、没有输入注入。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;

use hj_codec::{Config, Encoder, msg as fmsg};
use hj_host::ws;
use hj_proto::wire::{self, stream};
use hj_proto::*;

const W: usize = 540;
const H: usize = 1200;

/// 合成画面：一条会滚动的色带 + 几个方块 + 每帧变化的角落（看得出在动）。
fn synth(w: usize, h: usize, t: u32) -> Vec<u32> {
    let mut v = vec![0u8; w * h * 4];
    for y in 0..h {
        let yy = (y as i32 + t as i32) % h as i32;   // 每帧整行滚 1 行（行是搬移的单位）
        let c = if yy < 60 { [40, 90, 200] } else if yy < 120 { [230, 200, 60] } else { [16, 16, 20] };
        for x in 0..w {
            // 每行加一点花纹（≥8 次颜色变化），这样滚动检测才有票可投
            let t = ((x / 3 + yy as usize * 5) % 7) as u32;
            let p = ((y * w + x) * 4) as usize;
            v[p] = (c[0] + t * 7) as u8;
            v[p + 1] = (c[1] + t * 5) as u8;
            v[p + 2] = (c[2] + t * 3) as u8;
            v[p + 3] = 255;
        }
    }
    for (bx, by, col) in [(30, 200, [255, 80, 80]), (300, 500, [80, 255, 120]), (120, 800, [200, 120, 255])] {
        for y in by..(by + 90).min(h) {
            for x in bx..(bx + 90).min(w) {
                let p = ((y * w + x) * 4) as usize;
                v[p] = col[0];
                v[p + 1] = col[1];
                v[p + 2] = col[2];
            }
        }
    }
    // 角落里的计数器：每帧都变，用来确认画面在更新
    let n = t % 100;
    for d in 0..8 {
        let x = 4 + (d % 4) * 10;
        let y = h - 20 + (d / 4) * 10;
        for yy in y..y + 8 {
            for xx in x..x + 8 {
                let p = ((yy * w + xx) * 4) as usize;
                v[p] = 255;
                v[p + 1] = (n * 2) as u8;
                v[p + 2] = 60;
            }
        }
    }
    v.chunks_exact(4).map(|c| 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32).collect()
}

fn http_reply(s: &mut TcpStream, code: &str, ctype: &str, body: &[u8]) {
    let h = format!("HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
    let _ = s.write_all(h.as_bytes()).and_then(|_| s.write_all(body));
}

/// `/tune` 的参数表（页面用它画 lil-gui）。
/// 参数表（键 → 当前值）。POST /tune 会改这里，GET /tune 会报出来。
static TUNE_V: std::sync::Mutex<Vec<(&'static str, &'static str, &'static str, f64, f64, f64)>> =
    std::sync::Mutex::new(Vec::new());

fn tune_json() -> String {
    let v = TUNE_V.lock().unwrap();
    let ps: Vec<String> = v.iter().map(|(k, l, g, val, min, max)| {
        format!("{{\"key\":\"{k}\",\"label\":\"{l}\",\"group\":\"{g}\",\"val\":{val},\"min\":{min},\"max\":{max},\"step\":1}}")
    }).collect();
    format!("{{\"params\":[{}]}}", ps.join(","))
}

fn tune_init() {
    let mut v = TUNE_V.lock().unwrap();
    if v.is_empty() {
        v.push(("pool_mb", "缓存 MB", "缓存", 64.0, 0.0, 160.0));
        v.push(("canvas", "滚动画布", "缓存", 1.0, 0.0, 1.0));
        v.push(("zstd_level", "zstd 级别", "编码", 3.0, 1.0, 19.0));
    }
}

/// 会话自己的编码器（做成全局，`/tilemap` 才拿得到真实的内容坐标与条带段）。
static SESS_ENC: std::sync::LazyLock<Arc<std::sync::Mutex<Encoder>>> = std::sync::LazyLock::new(|| {
    Arc::new(std::sync::Mutex::new(Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Default::default() })))
});

/// /stats 与 /tilemap 用的参考编码器（真实数据来自连接自己的编码器，这里只是给个形状）。
static REF_ENC: std::sync::LazyLock<std::sync::Mutex<Encoder>> = std::sync::LazyLock::new(|| {
    let cfg = Config { hist: 4, zstd_level: 3, ..Config::default() };
    std::sync::Mutex::new(Encoder::new(W, H, cfg))
});

/// 页面 POST 上来的报告（e2e/run.py 等它）。
static REPORT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// 页面上传的 PNG：canvas 截图与长截图（e2e 之后 GET 回来存盘）
static SHOT: std::sync::Mutex<Option<Vec<u8>>> = std::sync::Mutex::new(None);
static SHOT_LONG: std::sync::Mutex<Option<Vec<u8>>> = std::sync::Mutex::new(None);

/// 全局编码器：HTTP 的 /tilemap 与 WS 会话共用。
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let port: u16 = a.first().and_then(|s| s.parse().ok()).unwrap_or(18099);
    let web = Arc::new(std::path::PathBuf::from(a.get(1).cloned().unwrap_or_else(|| format!("{}/web", env!("CARGO_MANIFEST_DIR")))));
    // WebTransport（QUIC）：同一端口号（UDP），浏览器用 serverCertificateHashes 固定证书
    let qt_hash = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        let names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        if let Ok(cert) = hj_host::quic::self_signed(&names) {
            let hash = cert.hash_b64.clone();
            *qt_hash.lock().unwrap() = hash.clone();
            let key = cert.key_der.clone();
            let size = Arc::new(std::sync::Mutex::new((W, H)));
            let size2 = Arc::clone(&size);
            let enc = SESS_ENC.clone();
            let enc2 = Arc::clone(&enc);
            let on = std::sync::Arc::new(move |c: quinn::Connection, st: hj_host::quic::Stream| qt_session(c, st, Arc::clone(&size2), Arc::clone(&enc2)));
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            let _ = hj_host::quic::spawn(addr, cert, key, on);
            println!("WebTransport: https://127.0.0.1:{port}/  证书 sha256={hash}");
        }
    }
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
    eprintln!("[mock] http://127.0.0.1:{port}/  （令牌随便 64 位十六进制）");
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        let web = Arc::clone(&web);
        let qt_hash = std::sync::Arc::clone(&qt_hash);
        std::thread::spawn(move || {
            let _ = s.set_nodelay(true);
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            loop {
                match s.read(&mut b) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                head.push(b[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&head).to_string();
            if text.to_lowercase().contains("upgrade: websocket") {
                let key = text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case("sec-websocket-key")).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                let _ = s.write_all(ws::handshake_response(&key).as_bytes());
                let _ = s.set_read_timeout(None);
                ws_session(s);
                return;
            }
            let method = text.split_whitespace().next().unwrap_or("GET").to_string();
            let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
            let path = path.split('?').next().unwrap_or("/").to_string();
            match path.as_str() {
                "/tune" => {
                    tune_init();
                    let method = text.split_whitespace().next().unwrap_or("GET").to_string();
                    if method == "POST" {
                        // 只认 query 里的 k= & v=（假 B 端够用）
                        let q = text.split_whitespace().nth(1).unwrap_or("/").split_once('?').map(|(_, q)| q).unwrap_or("");
                        let get = |key: &str| q.split('&').find_map(|kv| kv.split_once('=').filter(|(n, _)| *n == key).map(|(_, v)| v.to_string()));
                        if let (Some(k), Some(v)) = (get("k"), get("v")) {
                            if let Ok(x) = v.parse::<f64>() {
                                let mut t = TUNE_V.lock().unwrap();
                                for e in t.iter_mut() { if e.0 == k { e.3 = x; } }
                            }
                        }
                    }
                    http_reply(&mut s, "200 OK", "application/json", tune_json().as_bytes())
                }
                "/cert" => http_reply(&mut s, "200 OK", "application/json", format!("{{\"sha256\":{:?}}}", qt_hash.lock().unwrap().as_str()).as_bytes()),
                "/stats" => {
                    let g = REF_ENC.lock().unwrap();
                    let info = g.pool_stats();
                    // 报告是页面 POST 过来的 JSON，原样嵌进去（空 = null）
                    let rep = match REPORT.lock().unwrap().clone() {
                        Some(r) if !r.trim().is_empty() => r,
                        _ => "null".to_string(),
                    };
                    let body = format!(
                        "{{\"frames\":42,\"bytes\":12345,\"pool_bytes\":{},\"pool_limit\":{},\"pool_strips\":{},\"canvas_spans\":{},\"canvas_extent\":{},\"canvas_origin\":{},\"stack_depth\":1,\"verify_ok\":42,\"verify_bad\":0,\"verify_lost\":0,\"ref\":0,\"copy\":0,\"inputs\":0,\"report\":{}}}",
                        info.bytes, info.limit, info.strips, info.spans, info.extent, info.origin, rep
                    );
                    http_reply(&mut s, "200 OK", "application/json", body.as_bytes())
                }
                // B 端的 tile 地图（内容坐标 → 条带）：用来和 A 端自己维护的地图对账
                "/tilemap" => {
                    let g = SESS_ENC.lock().unwrap();
                    let info = g.pool_stats();
                    let segs: Vec<String> = g.canvas_segments().iter().map(|(lo, n, id)| format!("{{\"lo\":{lo},\"n\":{n},\"id\":{id}}}")).collect();
                    let body = format!("{{\"origin\":{},\"segments\":[{}]}}", info.origin, segs.join(","));
                    http_reply(&mut s, "200 OK", "application/json", body.as_bytes())
                }
                "/report" => {
                    // 收下页面的报告（e2e/run.py 等的就是它）
                    let len: usize = text
                        .lines()
                        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse().unwrap()))
                        .unwrap_or(0);
                    let mut body = Vec::new();
                    while body.len() < len {
                        let mut c = [0u8; 4096];
                        match s.read(&mut c) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => body.extend_from_slice(&c[..n]),
                        }
                    }
                    *REPORT.lock().unwrap() = Some(String::from_utf8_lossy(&body).into_owned());
                    http_reply(&mut s, "200 OK", "text/plain", b"ok")
                }
                "/shot" | "/shot-long" => {
                    let slot = if path == "/shot-long" { &SHOT_LONG } else { &SHOT };
                    if method == "POST" {
                        let len: usize = text
                            .lines()
                            .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        let mut body = Vec::new();
                        while body.len() < len {
                            let mut c = [0u8; 4096];
                            match s.read(&mut c) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => body.extend_from_slice(&c[..n]),
                            }
                        }
                        *slot.lock().unwrap() = Some(body);
                        http_reply(&mut s, "200 OK", "text/plain", b"ok")
                    } else {
                        match slot.lock().unwrap().clone() {
                            Some(b) => http_reply(&mut s, "200 OK", "image/png", &b),
                            None => http_reply(&mut s, "404 Not Found", "text/plain", b"no shot"),
                        }
                    }
                }
                p => {
                    let rel = if p == "/" { "/index.html".to_string() } else { p.to_string() };
                    let path = web.join(rel.trim_start_matches('/'));
                    match std::fs::read(&path) {
                        Ok(b) => {
                            let ct = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
                                "html" => "text/html; charset=utf-8",
                                "js" => "text/javascript; charset=utf-8",
                                "wasm" => "application/wasm",
                                _ => "application/octet-stream",
                            };
                            http_reply(&mut s, "200 OK", ct, &b);
                        }
                        Err(_) => http_reply(&mut s, "404 Not Found", "text/plain", b"not found"),
                    }
                }
            }
        });
    }
}

/// 发送端：WebSocket（TCP）或 WebTransport（QUIC）。
enum Out {
    Ws(Arc<std::sync::Mutex<TcpStream>>),
    Quic(tokio::sync::mpsc::Sender<Vec<u8>>),
}

impl Out {
    /// 发一条消息（通道标签 + 载荷）。返回 false = 连接没了。
    fn send(&self, tag: u8, payload: &[u8]) -> bool {
        match self {
            Out::Ws(s) => {
                let mut p = vec![tag];
                p.extend_from_slice(payload);
                ws::write_frame(&mut *s.lock().unwrap(), 2, &p).is_ok()
            }
            Out::Quic(tx) => {
                let mut msg = Vec::with_capacity(5 + payload.len());
                msg.extend_from_slice(&((1 + payload.len()) as u32).to_le_bytes());
                msg.push(tag);
                msg.extend_from_slice(payload);
                tx.blocking_send(msg).is_ok()
            }
        }
    }
}

/// WebSocket 会话：握手 → Welcome → OpenSession 应答 → 另一个线程一直推帧。
fn ws_session(mut s: TcpStream) {
    let writer = s.try_clone().unwrap();
    let size = Arc::new(std::sync::Mutex::new((W, H)));
    let enc = Arc::new(std::sync::Mutex::new(Encoder::new(W, H, Config { hist: 4, zstd_level: 3, ..Default::default() })));

    // 推帧线程：会话开了就按 30fps 推
    let size2 = Arc::clone(&size);
    let out = Out::Ws(Arc::new(std::sync::Mutex::new(writer.try_clone().unwrap())));
    spawn_pusher(&out, size2, Arc::clone(&enc));

    let out = Out::Ws(Arc::new(std::sync::Mutex::new(s.try_clone().unwrap())));
    loop {
        let msg = match ws::read_msg(&mut s) {
            Ok(m) => m,
            Err(_) => return,
        };
        let ws::Msg::Binary(body) = msg else { continue };
        let Some((&tag, payload)) = body.split_first() else { continue };
        handle_msg(&out, tag, payload, &size, &enc);
    }
}

/// 推帧线程：会话开了就按 30fps 推（两种传输共用）。
fn spawn_pusher(out: &Out, size: Arc<std::sync::Mutex<(usize, usize)>>, enc: Arc<std::sync::Mutex<Encoder>>) {
    let out2 = match out {
        Out::Ws(s) => Out::Ws(Arc::clone(s)),
        Out::Quic(tx) => Out::Quic(tx.clone()),
    };
    std::thread::spawn(move || {
        let mut fid = 0u32;
        let mut t = 0u32;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(33));
            // 尺寸与编码器要一致：拿着尺寸锁再编码（换会话时编码器会被换掉）
            let sz = size.lock().unwrap();
            let (w, h) = *sz;
            if w == 0 {
                continue;
            }
            let cur = synth(w, h, t);
            let e = {
                let mut g = enc.lock().unwrap();
                g.encode(cur).0
            };
            drop(sz);
            if let Some(e) = e {
                let f = fmsg::frame(fid, 0, e.epoch, e.origin, &e.ops);
                if !out2.send(stream::FRAMES, &f) {
                    return;
                }
                fid += 1;
                t += 1;
            }
        }
    });
}

/// WebTransport 会话：CONNECT → 同样一套控制消息 + 推帧。
fn qt_session(conn: quinn::Connection, st: hj_host::quic::Stream, size: Arc<std::sync::Mutex<(usize, usize)>>, enc: Arc<std::sync::Mutex<Encoder>>) {
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
    let writer = tokio::spawn(hj_host::quic::writer(st.send, rx));
    let out = Out::Quic(tx.clone());
    spawn_pusher(&out, Arc::clone(&size), Arc::clone(&enc));
    let mut recv = st.recv;
    let conn2 = conn.clone();
    // 读 → 同步线程处理（blocking_send 不能在运行时线程里调）
    let (sync_tx, sync_rx) = std::sync::mpsc::channel::<(u8, Vec<u8>)>();
    std::thread::spawn(move || {
        while let Ok((tag, payload)) = sync_rx.recv() {
            let out = Out::Quic(tx.clone());
            handle_msg(&out, tag, &payload, &size, &enc);
        }
    });
    tokio::spawn(async move {
        while let Ok((tag, payload)) = hj_host::quic::read_msg(&mut recv).await {
            if sync_tx.send((tag, payload)).is_err() {
                break;
            }
        }
        conn2.close(0u32.into(), b"bye");
        writer.abort();
    });
}

/// 处理一条控制消息（两种传输共用）。
fn handle_msg(out: &Out, tag: u8, payload: &[u8], size: &Arc<std::sync::Mutex<(usize, usize)>>, enc: &Arc<std::sync::Mutex<Encoder>>) {
    {
        if tag != stream::CTL {
            return;
        }
        let Ok(cm) = wire::decode::<ClientMsg>(payload) else { return };
        let send_ctl = |out: &Out, m: &ServerMsg| {
            let _ = out.send(stream::CTL, &wire::encode(m).unwrap());
        };
        match cm {
            ClientMsg::Hello(_) => {
                send_ctl(out, &ServerMsg::Welcome(Welcome { version: VERSION, host: "mock".into(), sdk: 36, tier: Tier::Shell, host_ms: 0, files: None }));
                send_ctl(out, &ServerMsg::Res { rid: 1, res: Ok(Res::Apps(vec![AppInfo { pkg: "demo".into(), label: "demo".into(), user: 0, icon: [0; 8] }])) });
            }
            ClientMsg::Req { rid, req } => {
                if let Req::Debug(DebugCmd::List) = req {
                    // 只读层列表（真名是英文，页面负责映射成中文）
                    let names = ["history", "scroll-copy", "fill", "literal-ui", "literal-image", "retained"];
                    let kinds = [Layer::Layout, Layer::Layout, Layer::Layout, Layer::Layout, Layer::Sprite, Layer::Sprite];
                    let list: Vec<LayerInfo> = names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| LayerInfo { idx: i as u8, name: n.to_string(), kind: kinds[i], px: 1000 * (i as u64 + 1), rects: 3 })
                        .collect();
                    send_ctl(out, &ServerMsg::Res { rid, res: Ok(Res::LayerList(list)) });
                } else if let Req::OpenSession(o) = req {
                    let sid = 1u16;
                    // 客户端按自己的物理像素建虚拟屏：编码器要跟着换尺寸。
                    // 顺序很重要：先换编码器再改尺寸（推帧线程拿锁的顺序是 尺寸→编码器）
                    let (w, h) = (o.display.w as usize, o.display.h as usize);
                    let mut sz = size.lock().unwrap();
                    *enc.lock().unwrap() = Encoder::new(w, h, Config { hist: 4, zstd_level: 3, ..Default::default() });
                    *sz = (w, h);
                    drop(sz);
                    send_ctl(out, &ServerMsg::Res { rid, res: Ok(Res::Opened(Opened { sid, resumed: false, display: Display { w: w as u16, h: h as u16, dpi: 240 }, resume: [0; 16] })) });
                } else {
                    send_ctl(out, &ServerMsg::Res { rid, res: Ok(Res::Ok) });
                }
            }
            _ => {}
        }
    }
}
