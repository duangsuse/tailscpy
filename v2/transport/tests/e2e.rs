//! 不经 JNI 的端到端：假平台（Mock Platform，开会话就绪、交帧）+ 真 axum 传输 + 手写 WebSocket 客户端 + hj-codec 解码器。


use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hj_codec::{Decoder, msg as fmsg, pix};
use hj_proto::*;
use hj_session::{Config, Host, OpenReq, Platform};

const W: usize = 240;
const H: usize = 480;
const TOKEN: Token = [7; 32];

/// 假平台（“Kotlin”）：开会话立刻就绪，记下收到的一切。
#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<Seen>>,
    /// 假的 B 剪贴板：`Input::Clip` 写它，`clip_get` 读它。
    clip: Mutex<String>,
}

#[derive(Debug, Clone)]
enum Seen {
    Open(String),
    Close,
    Input(String),
}

impl Platform for Mock {
    fn open(&self, r: &OpenReq) -> Result<i32, String> {
        self.seen.lock().unwrap().push(Seen::Open(r.pkg.clone()));
        Ok(5)
    }
    fn close(&self) {
        self.seen.lock().unwrap().push(Seen::Close);
    }
    fn inject(&self, ev: &Input) {
        if let Input::Clip(t) = ev {
            *self.clip.lock().unwrap() = t.clone();
        }
        self.seen.lock().unwrap().push(Seen::Input(format!("{ev:?}")));
    }
    fn clip_get(&self) -> Result<String, String> {
        Ok(self.clip.lock().unwrap().clone())
    }
}

fn start(port: u16) -> (Arc<Host>, Arc<Mock>) {
    let mock = Arc::new(Mock::default());
    let host = Host::new(Config { token: Some(TOKEN), whitelist: vec!["com.android.settings".into()], fps: 60, zstd_level: 3, hist: 4, sdk: 36, device: "test".into() }, mock.clone());
    hj_transport::spawn(host.clone(), hj_transport::Opts { port, webdir: "/nonexistent".into(), tailscale: false, wt_ip: None, extra_ip: None }).unwrap();
    // 等 axum 开始 accept
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    (host, mock)
}

struct Client {
    s: TcpStream,
}

/// 简单 HTTP POST（表单在 query 里）：读头部到 \r\n\r\n，再按 Content-Length 读正文。
fn http_post(port: u16, path: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(format!("POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        buf.push(b[0]);
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let len: usize = head
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse().unwrap()))
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// 简单 HTTP GET：读头部到 \r\n\r\n，再按 Content-Length 读正文。
fn http_get(port: u16, path: &str) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        buf.push(b[0]);
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let len: usize = head
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse().unwrap()))
        .expect("响应里要有 Content-Length");
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).unwrap();
    body
}

impl Client {
    fn connect(port: u16) -> Self {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(format!("GET /ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").as_bytes()).unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        assert!(String::from_utf8_lossy(&head).contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        Self { s }
    }

    fn send(&mut self, tag: u8, body: &[u8]) {
        let mut p = vec![tag];
        p.extend_from_slice(body);
        let key = [1u8, 2, 3, 4];
        let mut f = vec![0x82];
        match p.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
        }
        f.extend_from_slice(&key);
        f.extend(p.iter().enumerate().map(|(i, b)| b ^ key[i & 3]));
        self.s.write_all(&f).unwrap();
    }

    fn ctl(&mut self, m: &ClientMsg) {
        self.send(wire::stream::CTL, &wire::encode(m).unwrap());
    }

    fn up(&mut self, u: &Up) {
        self.send(wire::stream::UP, &wire::encode(u).unwrap());
    }

    /// 读一条服务端消息（未掩码）→ (通道, 载荷)
    fn recv(&mut self) -> (u8, Vec<u8>) {
        let mut h = [0u8; 2];
        self.s.read_exact(&mut h).unwrap();
        let mut len = (h[1] & 0x7f) as usize;
        if len == 126 {
            let mut b = [0u8; 2];
            self.s.read_exact(&mut b).unwrap();
            len = u16::from_be_bytes(b) as usize;
        } else if len == 127 {
            let mut b = [0u8; 8];
            self.s.read_exact(&mut b).unwrap();
            len = u64::from_be_bytes(b) as usize;
        }
        let mut p = vec![0u8; len];
        self.s.read_exact(&mut p).unwrap();
        (p[0], p[1..].to_vec())
    }

    fn recv_ctl(&mut self) -> ServerMsg {
        loop {
            let (t, b) = self.recv();
            if t == wire::stream::CTL {
                return wire::decode(&b).unwrap();
            }
        }
    }
}

fn hello() -> ClientMsg {
    ClientMsg::Hello(Hello { version: VERSION, token: TOKEN, name: "test".into(), caps: Caps { video: vec![], lit: vec![Lit::Zstd], datagram: false } })
}

fn screen(seed: u32) -> Vec<u32> {
    (0..W * H).map(|i| if (i % W) / 20 == (seed as usize % 10) { pix(200, 30, 30) } else if i / W % 40 < 3 { pix(30, 30, 30 + (i % 200) as u8) } else { pix(240, 240, 240) }).collect()
}

fn submit(srv: &Host, f: &[u32], stride_pad: usize) {
    let stride = W * 4 + stride_pad;
    let mut raw = vec![0u8; stride * H];
    for y in 0..H {
        for x in 0..W {
            // 故意把 alpha 写成 0：服务端必须强制成 255
            raw[y * stride + x * 4..][..4].copy_from_slice(&(f[y * W + x] & 0x00FF_FFFF).to_le_bytes());
        }
    }
    assert!(srv.cap.submit(&raw, W, H, stride));
}

#[test]
fn full_path_zero_px() {
    let port = 18731;
    let (srv, mock) = start(port);
    let mut c = Client::connect(port);
    c.ctl(&hello());
    assert!(matches!(c.recv_ctl(), ServerMsg::Welcome(_)));
    c.ctl(&ClientMsg::Req { rid: 1, req: Req::OpenSession(OpenSession { pkg: "com.android.settings".into(), user: 0, display: Display { w: W as u16, h: H as u16, dpi: 320 }, fps_cap: 0, resume: None }) });
    let ServerMsg::Res { rid: 1, res: Ok(Res::Opened(o)) } = c.recv_ctl() else { panic!("没有 Opened") };
    let mut dec = Decoder::new(W, H, 4);
    let mut shown = 0;
    for i in 0..12u32 {
        let f = if i == 5 { screen(0) } else { screen(i % 7) };
        submit(&srv, &f, (i as usize % 3) * 16);
        // 读帧直到出现这一帧（中间可能被合并：只要最终画面一致）
        loop {
            let (t, b) = c.recv();
            if t != wire::stream::FRAMES {
                continue;
            }
            let (fid, flags, _epoch, _origin, ops) = fmsg::parse(&b).unwrap();
            if flags & fmsg::RESET != 0 {
                dec.reset();
            }
            dec.apply(ops).unwrap();
            shown += 1;
            c.up(&Up::Shown(Shown { sid: o.sid, fid, t: 0, decode_us: 123 }));
            c.up(&Up::Verify(Verify { sid: o.sid, fid, hash: dec.hash() }));
            if dec.fb() == &f[..] {
                break;
            }
        }
    }
    assert!(shown >= 8);
    // 触摸 → Kotlin 命令
    c.up(&Up::Input(InputFrame { sid: o.sid, seen: 0, ev: vec![Input::Touch(Touch { id: 0, phase: Phase::Down, x: 10.5, y: 20.5, pressure: 255, t: 99 }), Input::Gesture(Gesture::Back)] }));
    // Resync：整屏重发并带 RESET
    c.ctl(&ClientMsg::Req { rid: 2, req: Req::Resync { sid: o.sid, what: Resync::Frame } });
    let mut got_reset = false;
    for _ in 0..20 {
        let (t, b) = c.recv();
        if t == wire::stream::FRAMES {
            let (_, flags, _epoch, _origin, ops) = fmsg::parse(&b).unwrap();
            if flags & fmsg::RESET != 0 {
                dec.reset();
                dec.apply(ops).unwrap();
                got_reset = true;
                break;
            }
        }
    }
    assert!(got_reset);
    assert!(dec.fb() == &screen(11 % 7)[..], "Resync 后画面不对");
    std::thread::sleep(Duration::from_millis(200));
    let json = srv.stats.lock().unwrap().json();
    assert!(json.contains("\"verify_bad\":0"), "{json}");
    assert!(!json.contains("\"verify_ok\":0"), "{json}");
    drop(c);
    std::thread::sleep(Duration::from_millis(300));
    let seen = mock.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|e| matches!(e, Seen::Open(p) if p == "com.android.settings")));
    assert!(seen.iter().any(|e| matches!(e, Seen::Input(d) if d.starts_with("Touch"))));
    assert!(seen.iter().any(|e| matches!(e, Seen::Input(d) if d.contains("Back"))));
    assert!(seen.iter().any(|e| matches!(e, Seen::Close)), "连接断开必须通知平台层关会话");
}

#[test]
fn rejects_bad_token_and_non_whitelisted() {
    let port = 18732;
    let (srv, _m) = start(port);
    let mut c = Client::connect(port);
    let mut bad = hello();
    if let ClientMsg::Hello(h) = &mut bad {
        h.token = [0; 32];
    }
    c.ctl(&bad);
    assert!(matches!(c.recv_ctl(), ServerMsg::Reject(Reject { reason: RejectReason::Token, .. })));

    let mut c = Client::connect(port);
    c.ctl(&hello());
    c.recv_ctl();
    c.ctl(&ClientMsg::Req { rid: 1, req: Req::OpenSession(OpenSession { pkg: "com.android.chrome".into(), user: 0, display: Display { w: 240, h: 480, dpi: 320 }, fps_cap: 0, resume: None }) });
    let ServerMsg::Res { res: Err(f), .. } = c.recv_ctl() else { panic!() };
    assert_eq!(f.code, ErrCode::Denied);
    let _ = srv;
}

#[test]
fn http_stats_and_path_traversal() {
    let port = 18733;
    let _srv = start(port);
    let get = |p: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(format!("GET {p} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        let mut o = String::new();
        s.read_to_string(&mut o).unwrap();
        o
    };
    assert!(get("/stats").starts_with("HTTP/1.1 200"));
    assert!(get("/../etc/passwd").starts_with("HTTP/1.1 400"));
    assert!(get("/nope.js").starts_with("HTTP/1.1 404"));
}

// ───────────── 合成层调试 ─────────────

fn open(c: &mut Client, _srv: &Arc<Host>) -> (Sid, ()) {
    let kt = ();
    c.ctl(&hello());
    assert!(matches!(c.recv_ctl(), ServerMsg::Welcome(_)));
    c.ctl(&ClientMsg::Req { rid: 1, req: Req::OpenSession(OpenSession { pkg: "com.android.settings".into(), user: 0, display: Display { w: W as u16, h: H as u16, dpi: 320 }, fps_cap: 0, resume: None }) });
    let ServerMsg::Res { res: Ok(Res::Opened(o)), .. } = c.recv_ctl() else { panic!("没有 Opened") };
    (o.sid, kt)
}

/// 喂一帧并把收到的帧都应用到解码器，直到收到至少一帧。
fn feed(c: &mut Client, srv: &Host, dec: &mut Decoder, sid: Sid, f: &[u32]) {
    submit(srv, f, 0);
    let (t, b) = loop {
        let (t, b) = c.recv();
        if t == wire::stream::FRAMES {
            break (t, b);
        }
    };
    let _ = t;
    let (fid, flags, _epoch, _origin, ops) = fmsg::parse(&b).unwrap();
    if flags & fmsg::RESET != 0 {
        dec.reset();
    }
    dec.apply(ops).unwrap();
    c.up(&Up::Shown(Shown { sid, fid, t: 0, decode_us: 1 }));
    c.up(&Up::Verify(Verify { sid, fid, hash: dec.hash() }));
}

/// 会话首帧必须带 RESET：上一个会话在途的帧可能晚于 hj_open 才被 A 应用，把旧画面留在新解码器里；
/// B 的编码器从全黑起步、只发变化的行，黑色行不会被重发——没有 RESET 旧像素就一直留着（真机 0px 校验整会话失败）。
#[test]
fn first_frame_of_session_resets_polluted_decoder() {
    let port = 18747;
    let (srv, _m) = start(port);
    let mut c = Client::connect(port);
    let (sid, kt) = open(&mut c, &srv);
    // A 的解码器被“上一个会话的残留帧”污染：先应用另一个编码器编出的整屏画面
    let mut dec = Decoder::new(W, H, 4);
    let mut other = hj_codec::Encoder::new(W, H, hj_codec::Config::default());
    dec.apply(&other.encode(screen(3)).0.unwrap().ops).unwrap();
    // 新会话的画面：只有最上面 20 行不是黑的，其余全黑（B 的首帧只会发这 20 行）
    let mut f = vec![0xFF00_0000u32; W * H];
    f[..W * 20].fill(0xFFFF_FFFF);
    submit(&srv, &f, 0);
    let (_, b) = loop {
        let m = c.recv();
        if m.0 == wire::stream::FRAMES {
            break m;
        }
    };
    let (fid, flags, _epoch, _origin, ops) = fmsg::parse(&b).unwrap();
    assert!(flags & fmsg::RESET != 0, "会话首帧没有 RESET");
    dec.reset();
    dec.apply(ops).unwrap();
    assert!(dec.fb() == &f[..], "RESET 之后画面应当等于 B 的画面");
    c.up(&Up::Shown(Shown { sid, fid, t: 0, decode_us: 1 }));
    // 第二帧不再带 RESET
    let mut f2 = f.clone();
    f2[W * 40..W * 60].fill(0xFF12_3456);
    submit(&srv, &f2, 0);
    let (_, b) = loop {
        let m = c.recv();
        if m.0 == wire::stream::FRAMES {
            break m;
        }
    };
    let (_, flags, _, _, ops) = fmsg::parse(&b).unwrap();
    assert!(flags & fmsg::RESET == 0, "第二帧不该带 RESET");
    dec.apply(ops).unwrap();
    assert!(dec.fb() == &f2[..]);
    drop(c);
    let _ = kt;
}

fn debug(c: &mut Client, rid: u32, d: DebugCmd) {
    c.ctl(&ClientMsg::Req { rid, req: Req::Debug(d) });
}

fn recv_res(c: &mut Client, rid: u32) -> Result<Res, Failure> {
    loop {
        if let ServerMsg::Res { rid: r, res } = c.recv_ctl() {
            if r == rid {
                return res;
            }
        }
    }
}

#[test]
fn layer_list_is_read_only() {
    // mm1：合成层只有**只读列表**（没有开关、没有导出、没有归属）
    let port = 18741;
    let (srv, _m) = start(port);
    let mut c = Client::connect(port);
    let (sid, kt) = open(&mut c, &srv);
    let mut dec = Decoder::new(W, H, 4);
    feed(&mut c, &srv, &mut dec, sid, &screen(0));

    debug(&mut c, 10, DebugCmd::List);
    let Ok(Res::LayerList(l)) = recv_res(&mut c, 10) else { panic!() };
    assert_eq!(l.len(), 7, "七个合成层（S2 加了 lossy-image）");
    assert_eq!(l.iter().map(|x| x.px).sum::<u64>() as usize, W * H, "每个像素都有归属");
    // 层名稳定（页面把它们映射成中文）
    assert_eq!(l[0].name, "history");
    assert_eq!(l[1].name, "scroll-copy");

    // 画面变了之后仍然 0px（层开关没了，"不再 0px" 的模式也不存在了）
    submit(&srv, &screen(3), 0);
    std::thread::sleep(Duration::from_millis(300));
    let mut got = false;
    for _ in 0..40 {
        let (t, b) = c.recv();
        if t == wire::stream::FRAMES {
            let (_, _, _epoch, _origin, ops) = fmsg::parse(&b).unwrap();
            dec.apply(ops).unwrap();
            got = dec.fb() == &screen(3)[..];
            if got {
                break;
            }
        }
    }
    assert!(got, "帧变了之后要跟上");
    drop(c);
    let _ = kt;
}

/// 分应用的优化参数：只影响指定 App；`/tilemap` 给出 B 端 tile 地图的状态。
#[test]
fn per_app_tuning_and_tilemap() {
    let port = 18744;
    let (srv, _m) = start(port);
    let mut c = Client::connect(port);
    let (sid, kt) = open(&mut c, &srv);
    let mut dec = Decoder::new(W, H, 4);
    feed(&mut c, &srv, &mut dec, sid, &screen(0));

    let tok: String = TOKEN.iter().map(|b| format!("{b:02x}")).collect();
    // 全局参数
    let body = http_post(port, &format!("/tune?t={tok}&k=zstd_level&v=5"));
    assert!(body.contains("\"key\":\"zstd_level\""), "{body}");

    // 分应用覆盖：只影响这个 App
    let body = http_post(port, &format!("/tune?t={tok}&app=com.android.settings&k=zstd_level&v=9"));
    assert!(body.contains("\"val\":9"), "分应用覆盖没生效：{body}");
    let body = String::from_utf8_lossy(&http_get(port, "/tune?app=com.android.settings")).into_owned();
    assert!(body.contains("\"val\":9"), "取分应用参数表不对：{body}");
    let body = String::from_utf8_lossy(&http_get(port, "/tune?app=com.other.app")).into_owned();
    assert!(body.contains("\"val\":5"), "别的 App 不该被影响：{body}");

    // tile 地图：B 端内容坐标与条带段
    let body = String::from_utf8_lossy(&http_get(port, "/tilemap")).into_owned();
    assert!(body.contains("\"origin\""), "tilemap 缺 origin：{body}");
    drop(c);
    let _ = kt;
}

// ───────────── 运行时调参 ─────────────

fn http(port: u16, method: &str, p: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(format!("{method} {p} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut o = String::new();
    s.read_to_string(&mut o).unwrap();
    o
}

#[test]
fn tune_over_http_needs_token_and_applies() {
    let port = 18751;
    let (srv, _m) = start(port);
    let mut c = Client::connect(port);
    let (sid, kt) = open(&mut c, &srv);
    let mut dec = Decoder::new(W, H, 4);
    feed(&mut c, &srv, &mut dec, sid, &screen(1));
    let tok = "07".repeat(32);
    assert!(http(port, "POST", "/tune?t=00&k=pool_mb&v=8").starts_with("HTTP/1.1 403"), "没有令牌不能改");
    assert!(http(port, "POST", &format!("/tune?t={}&k=pool_mb&v=8", "00".repeat(32))).starts_with("HTTP/1.1 403"), "错令牌");
    assert!(http(port, "POST", &format!("/tune?t={tok}&k=没有这个&v=8")).starts_with("HTTP/1.1 400"));
    assert!(http(port, "POST", &format!("/tune?t={tok}&k=pool_mb&v=abc")).starts_with("HTTP/1.1 400"));
    let r = http(port, "POST", &format!("/tune?t={tok}&k=pool_mb&v=8"));
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert!(r.contains("\"key\":\"pool_mb\"") && r.contains("\"val\":8,"), "改动应立即反映在参数表里：{r}");
    let g = http(port, "GET", "/tune");
    assert!(g.contains("\"key\":\"canvas\"") && g.contains("\"key\":\"shift_rounds\""), "{g}");
    // 越界夹到范围内
    let r = http(port, "POST", &format!("/tune?t={tok}&k=zstd_level&v=99"));
    assert!(r.contains("\"key\":\"zstd_level\",\"label\":\"字面量 zstd 级别\",\"group\":\"编码\",\"val\":19,"), "{r}");
    assert!(http(port, "POST", &format!("/tune?t={tok}&k=longshot")).starts_with("HTTP/1.1 404"), "没滚动过没有长截图");
    // 调参后画面仍然 0px
    feed(&mut c, &srv, &mut dec, sid, &screen(2));
    drop(c);
    let _ = kt;
}

#[test]
fn protocol_md_lists_every_frames_column() {
    let doc = include_str!("../../doc/PROTOCOL.md");
    let j = hj_session::stats::Stats::default().frames_json();
    let cols = &j[j.find('[').unwrap() + 1..j.find(']').unwrap()];
    for c in cols.split(',').map(|c| c.trim_matches('"')) {
        assert!(doc.contains(&format!("`{c}`")), "PROTOCOL.md 的 /frames 列表里没有 {c}");
    }
    let stats = hj_session::stats::Stats::default().json();
    for k in ["pool_bytes", "pool_limit", "pool_strips", "canvas_spans", "canvas_extent", "canvas_origin", "stack_depth"] {
        assert!(stats.contains(&format!("\"{k}\":")), "/stats 里没有 {k}");
        assert!(doc.contains(&format!("`{k}`")), "PROTOCOL.md 没有记 /stats 的 {k}");
    }
}

// ───────────── WebTransport（wtransport 客户端，回环）─────────────

/// 与浏览器同一条路径：`GET /cert` 取证书 hash → serverCertificateHashes 固定证书 → 开一条双向流 → `u32 小端长度 | 标签 | 载荷`。
#[test]
fn webtransport_full_path_zero_px() {
    use base64::Engine;
    use wtransport::{ClientConfig, Endpoint, tls::Sha256Digest};
    let port = 18761;
    let mock = Arc::new(Mock::default());
    let host = Host::new(Config { token: Some(TOKEN), whitelist: vec!["com.android.settings".into()], fps: 60, zstd_level: 3, hist: 4, sdk: 36, device: "test".into() }, mock.clone());
    hj_transport::spawn(host.clone(), hj_transport::Opts { port, webdir: "/nonexistent".into(), tailscale: false, wt_ip: Some("127.0.0.1".parse().unwrap()), extra_ip: None }).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let cert = String::from_utf8(http_get(port, "/cert")).unwrap();
    let b64 = cert.split('"').nth(3).expect("cert json").to_string();
    assert!(!b64.is_empty(), "{cert}");
    let hash: [u8; 32] = base64::engine::general_purpose::STANDARD.decode(b64).unwrap().try_into().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let srv2 = host.clone();
    rt.block_on(async move {
        let cfg = ClientConfig::builder().with_bind_default().with_server_certificate_hashes([Sha256Digest::new(hash)]).build();
        let conn = Endpoint::client(cfg).unwrap().connect(format!("https://127.0.0.1:{port}/")).await.unwrap();
        let (mut tx, mut rx) = conn.open_bi().await.unwrap().await.unwrap();
        let send = |tag: u8, body: Vec<u8>| {
            let mut m = ((1 + body.len()) as u32).to_le_bytes().to_vec();
            m.push(tag);
            m.extend_from_slice(&body);
            m
        };
        async fn recv(rx: &mut wtransport::RecvStream) -> (u8, Vec<u8>) {
            let mut l = [0u8; 4];
            rx.read_exact(&mut l).await.unwrap();
            let mut m = vec![0u8; u32::from_le_bytes(l) as usize];
            rx.read_exact(&mut m).await.unwrap();
            (m[0], m[1..].to_vec())
        }
        tx.write_all(&send(wire::stream::CTL, wire::encode(&hello()).unwrap())).await.unwrap();
        let (t, b) = recv(&mut rx).await;
        assert_eq!(t, wire::stream::CTL);
        assert!(matches!(wire::decode::<ServerMsg>(&b).unwrap(), ServerMsg::Welcome(_)));
        let open = ClientMsg::Req { rid: 1, req: Req::OpenSession(OpenSession { pkg: "com.android.settings".into(), user: 0, display: Display { w: W as u16, h: H as u16, dpi: 320 }, fps_cap: 0, resume: None }) };
        tx.write_all(&send(wire::stream::CTL, wire::encode(&open).unwrap())).await.unwrap();
        let sid = loop {
            let (t, b) = recv(&mut rx).await;
            if t == wire::stream::CTL {
                if let ServerMsg::Res { res: Ok(Res::Opened(o)), .. } = wire::decode(&b).unwrap() {
                    break o.sid;
                }
            }
        };
        let mut dec = Decoder::new(W, H, 4);
        for i in 0..6u32 {
            let f = screen(i % 4);
            submit(&srv2, &f, 0);
            loop {
                let (t, b) = recv(&mut rx).await;
                if t != wire::stream::FRAMES {
                    continue;
                }
                let (fid, flags, _e, _o, ops) = fmsg::parse(&b).unwrap();
                if flags & fmsg::RESET != 0 {
                    dec.reset();
                }
                dec.apply(ops).unwrap();
                tx.write_all(&send(wire::stream::UP, wire::encode(&Up::Shown(Shown { sid, fid, t: 0, decode_us: 1 })).unwrap())).await.unwrap();
                tx.write_all(&send(wire::stream::UP, wire::encode(&Up::Verify(Verify { sid, fid, hash: dec.hash() })).unwrap())).await.unwrap();
                if dec.fb() == &f[..] {
                    break;
                }
            }
        }
    });
    std::thread::sleep(Duration::from_millis(200));
    let json = host.stats.lock().unwrap().json();
    assert!(json.contains("\"verify_bad\":0") && !json.contains("\"verify_ok\":0"), "{json}");
}

/// 开发模式（token = None）：握手不验令牌、`/tune` 不要 `t`，`/info` 告诉页面不用令牌。
#[test]
fn dev_mode_needs_no_token() {
    let port = 18771;
    let mock = Arc::new(Mock::default());
    let host = Host::new(Config { token: None, whitelist: vec!["com.android.settings".into()], fps: 60, zstd_level: 3, hist: 4, sdk: 36, device: "test".into() }, mock);
    hj_transport::spawn(host, hj_transport::Opts { port, webdir: "/nonexistent".into(), tailscale: false, wt_ip: None, extra_ip: None }).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(String::from_utf8(http_get(port, "/info")).unwrap().contains("\"dev\":true"));
    let mut c = Client::connect(port);
    let mut h = hello();
    if let ClientMsg::Hello(h) = &mut h {
        h.token = [0; 32];
    }
    c.ctl(&h);
    assert!(matches!(c.recv_ctl(), ServerMsg::Welcome(_)), "开发模式不该验令牌");
    assert!(http_post(port, "/tune?k=pool_mb&v=8").contains("\"params\""), "开发模式 /tune 不要令牌");
}

/// 键盘 / 文字 / 剪贴板（A→B）：按序到达平台层；不在放行列表的键码和超长文字被拦下并回 `Event::Fault`；`ClipGet` 经平台层读回。
#[test]
fn keys_text_and_clipboard_over_ws() {
    let port = 18781;
    let (_srv, mock) = start(port);
    let mut c = Client::connect(port);
    c.ctl(&hello());
    assert!(matches!(c.recv_ctl(), ServerMsg::Welcome(_)));

    // 没有会话：读剪贴板被拒
    c.ctl(&ClientMsg::Req { rid: 3, req: Req::ClipGet });
    assert_eq!(recv_res(&mut c, 3).unwrap_err().code, ErrCode::NoSession);

    c.ctl(&ClientMsg::Req { rid: 1, req: Req::OpenSession(OpenSession { pkg: "com.android.settings".into(), user: 0, display: Display { w: W as u16, h: H as u16, dpi: 320 }, fps_cap: 0, resume: None }) });
    let ServerMsg::Res { res: Ok(Res::Opened(o)), .. } = c.recv_ctl() else { panic!("没有 Opened") };
    let key = |code, down, meta| Input::Key(Key { code, down, meta, t: 1 });
    let fault = |c: &mut Client| loop {
        if let ServerMsg::Ev(Event::Fault { code, msg, .. }) = c.recv_ctl() {
            return (code, msg);
        }
    };
    let input_log = |m: &Mock| -> Vec<String> { m.seen.lock().unwrap().iter().filter_map(|s| if let Seen::Input(i) = s { Some(i.clone()) } else { None }).collect() };

    // 同一批：写剪贴板 → Ctrl+V → 文字 → HOME（要被拦）。HOME 之前的必须按序到达，meta 里的未知位被屏蔽
    c.up(&Up::Input(InputFrame {
        sid: o.sid,
        seen: 0,
        ev: vec![Input::Clip("复制的\n文字".into()), key(50, true, 0x3000 | 0x8000), key(50, false, 0x3000), Input::Text("你好 abc".into()), key(3, true, 0)],
    }));
    let (code, msg) = fault(&mut c);
    assert_eq!(code, ErrCode::Denied, "{msg}");
    let log = input_log(&mock);
    assert_eq!(log.len(), 4, "HOME 不该到达平台层：{log:?}");
    assert!(log[0].contains("Clip(\"复制的\\n文字\")"), "{log:?}");
    assert!(log[1].contains("code: 50, down: true, meta: 12288"), "未知 meta 位应被屏蔽：{log:?}");
    assert!(log[2].contains("down: false"), "{log:?}");
    assert!(log[3].contains("Text(\"你好 abc\")"), "{log:?}");

    // 过长的文字 / 剪贴板被拒，平台层没有新输入
    c.up(&Up::Input(InputFrame { sid: o.sid, seen: 0, ev: vec![Input::Text("a".repeat(hj_session::keys::MAX_TEXT + 1))] }));
    assert_eq!(fault(&mut c).0, ErrCode::BadRequest);
    c.up(&Up::Input(InputFrame { sid: o.sid, seen: 0, ev: vec![Input::Clip("a".repeat(hj_session::keys::MAX_CLIP + 1))] }));
    assert_eq!(fault(&mut c).0, ErrCode::BadRequest);
    assert_eq!(input_log(&mock).len(), 4);

    // 读剪贴板：B 的剪贴板就是刚才 Clip 设的
    c.ctl(&ClientMsg::Req { rid: 5, req: Req::ClipGet });
    assert_eq!(recv_res(&mut c, 5).unwrap(), Res::Clip("复制的\n文字".into()));
}
