use hj_proto::wire::{self, MAX_CTL, Reader, WireError};
use hj_proto::*;
use serde::Serialize;
use serde::de::DeserializeOwned;

const H: Hash = [1, 2, 3, 4, 5, 6, 7, 8];
const DISPLAY: Display = Display { w: 1080, h: 2400, dpi: 420 };

fn touch(phase: Phase, t: Ms) -> Input {
    Input::Touch(Touch { id: 0, phase, x: 540.5, y: 1200.25, pressure: 128, t })
}

fn up_move() -> Up {
    Up::Input(InputFrame { sid: 1, seen: 100, ev: vec![touch(Phase::Move, 123_456)] })
}

/// 每个枚举变体至少出现一次；新增变体时这里要补，否则往返测试覆盖不到。
fn ups() -> Vec<Up> {
    let pt = Pt { x: 10.0, y: 20.5 };
    vec![
        up_move(),
        Up::Input(InputFrame {
            sid: 2,
            seen: 7,
            ev: vec![
                touch(Phase::Down, 1),
                touch(Phase::Up, 2),
                touch(Phase::Cancel, 3),
                Input::Key(Key { code: 4, down: true, meta: 0, t: 5 }),
                Input::Wheel(Wheel { at: pt, dx: 0.0, dy: -3.0, t: 6 }),
                Input::Gesture(Gesture::Tap { at: pt }),
                Input::Gesture(Gesture::Swipe { from: pt, to: Pt { x: 10.0, y: 900.0 }, ms: 200 }),
                Input::Gesture(Gesture::Scroll { at: pt, dx: 0.0, dy: -400.0, ms: 300 }),
                Input::Gesture(Gesture::Back),
                Input::Text("你好".into()),
                Input::Clip("复制\n的内容 abc".into()),
                Input::Key(Key { code: 50, down: false, meta: 0x1000, t: 8 }),
            ],
        }),
        Up::Shown(Shown { sid: 1, fid: 100, t: 123_456, decode_us: 5000 }),
        Up::Miss(Miss { sid: 1, hashes: vec![H, [9; 8]] }),
        Up::Verify(Verify { sid: 1, fid: 77, hash: 0xDEAD_BEEF_0123_4567 }),
    ]
}

fn clients() -> Vec<ClientMsg> {
    let req = |req| ClientMsg::Req { rid: 7, req };
    vec![
        ClientMsg::Hello(Hello {
            version: VERSION,
            token: [0xab; 32],
            name: "razr".into(),
            caps: Caps { video: vec![Codec::H264, Codec::Hevc], lit: vec![Lit::Webp, Lit::Zstd], datagram: true },
        }),
        req(Req::OpenSession(OpenSession {
            pkg: "com.android.settings".into(),
            user: 0,
            display: DISPLAY,
            fps_cap: 30,
            resume: Some([3; 16]),
        })),
        req(Req::CloseSession { sid: 1, keep_secs: 600 }),
        req(Req::ResizeDisplay { sid: 1, display: DISPLAY }),
        req(Req::ListApps),
        req(Req::ListSessions),
        req(Req::Resync { sid: 1, what: Resync::Frame }),
        req(Req::Resync { sid: 1, what: Resync::Video }),
        req(Req::Resync { sid: 1, what: Resync::Cache }),
        req(Req::Inventory { sid: 1, have: vec![H] }),
        req(Req::Debug(DebugCmd::List)),
        req(Req::ClipGet),
        ClientMsg::Ping { t: 99 },
    ]
}

fn servers() -> Vec<ServerMsg> {
    let res = |res| ServerMsg::Res { rid: 7, res };
    let failure = |code| Failure { code, msg: "x".into() };
    let mut v = vec![
        ServerMsg::Welcome(Welcome {
            version: VERSION,
            host: "Xiaomi 24129RT7CC".into(),
            sdk: 36,
            tier: Tier::Shell,
            host_ms: 1_000_000,
            files: Some("http://100.64.0.1:8080".into()),
        }),
        ServerMsg::Welcome(Welcome { version: VERSION, host: String::new(), sdk: 36, tier: Tier::Shizuku, host_ms: 0, files: None }),
        ServerMsg::Reject(Reject { reason: RejectReason::Version, version: VERSION }),
        ServerMsg::Reject(Reject { reason: RejectReason::Token, version: VERSION }),
        ServerMsg::Reject(Reject { reason: RejectReason::Busy, version: VERSION }),
        res(Ok(Res::Ok)),
        res(Ok(Res::Opened(Opened { sid: 1, resumed: true, display: DISPLAY, resume: [5; 16] }))),
        res(Ok(Res::Apps(vec![AppInfo { pkg: "p".into(), label: "设置".into(), user: 0, icon: H }]))),
        res(Ok(Res::Sessions(vec![SessionInfo { sid: 1, pkg: "p".into(), user: 0, state: SessionState::Detached }]))),
        res(Ok(Res::LayerList(vec![LayerInfo { idx: 3, name: "literal-ui".into(), kind: Layer::Layout, px: 2_000_000, rects: 41 }, LayerInfo { idx: 4, name: "literal-image".into(), kind: Layer::Sprite, px: 0, rects: 0 }]))),
        res(Ok(Res::Clip("B 的剪贴板".into()))),
        res(Ok(Res::Clip(String::new()))),
        ServerMsg::Pong { t: 99, host: 1_000_000 },
        ServerMsg::Ev(Event::Foreground { sid: 1, pkg: "p".into(), at_root: true }),
        ServerMsg::Ev(Event::Stack { sid: 1, depth: 3, top: "com.android.settings/.SubSettings".into() }),
        ServerMsg::Ev(Event::DisplayChanged { sid: 1, display: DISPLAY }),
    ];
    for code in [
        ErrCode::BadRequest,
        ErrCode::Denied,
        ErrCode::NoSession,
        ErrCode::NoApp,
        ErrCode::Unsupported,
        ErrCode::Busy,
        ErrCode::Stale,
        ErrCode::Internal,
    ] {
        v.push(res(Err(failure(code))));
        v.push(ServerMsg::Ev(Event::Fault { sid: 1, code, msg: "x".into() }));
    }
    for state in [
        SessionState::Starting,
        SessionState::Running,
        SessionState::Detached,
        SessionState::Ended(EndReason::Closed),
        SessionState::Ended(EndReason::AppExited),
        SessionState::Ended(EndReason::Expired),
        SessionState::Ended(EndReason::DisplayLost),
        SessionState::Ended(EndReason::Error),
    ] {
        v.push(ServerMsg::Ev(Event::Session { sid: 1, state }));
    }
    for (i, layer) in [Layer::Layout, Layer::Sprite, Layer::Video, Layer::Fallback].into_iter().enumerate() {
        v.push(res(Ok(Res::LayerList(vec![LayerInfo { idx: i as u8, name: "layer".into(), kind: layer, px: 1, rects: 1 }]))));
    }
    v
}

fn assert_roundtrip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(items: &[T]) {
    for v in items {
        let bytes = wire::encode(v).unwrap();
        assert_eq!(&wire::decode::<T>(&bytes).unwrap(), v, "postcard");
        let text = serde_json::to_string(v).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&text).unwrap(), v, "json: {text}");
    }
}

#[test]
fn every_variant_roundtrips_in_postcard_and_json() {
    assert_roundtrip(&ups());
    assert_roundtrip(&clients());
    assert_roundtrip(&servers());
}

fn stream_chunks<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(items: &[T]) {
    let all: Vec<u8> = items.iter().flat_map(|v| wire::frame(v).unwrap()).collect();
    for step in [1, 2, 3, 7, 64, all.len()] {
        let mut r = Reader::<T>::new(MAX_CTL);
        let mut got = Vec::new();
        for chunk in all.chunks(step) {
            r.push(chunk);
            while let Some(v) = r.pop().unwrap() {
                got.push(v);
            }
        }
        assert_eq!(got, items, "chunk size {step}");
    }
}

#[test]
fn reader_handles_any_chunking() {
    stream_chunks(&ups());
    stream_chunks(&clients());
    stream_chunks(&servers());
}

#[test]
fn reader_rejects_oversize_and_garbage() {
    let mut r = Reader::<Up>::new(16);
    r.push(&wire::frame(&Up::Miss(Miss { sid: 1, hashes: vec![H; 8] })).unwrap());
    assert!(matches!(r.pop(), Err(WireError::TooLarge(_))));

    let mut r = Reader::<Up>::new(MAX_CTL);
    r.push(&[0x80, 0x80, 0x80, 0x80, 0x80]);
    assert!(matches!(r.pop(), Err(WireError::BadLen)));

    let mut r = Reader::<Up>::new(MAX_CTL);
    r.push(&[0xff, 0xff, 0xff, 0xff, 0x7f]);
    assert!(matches!(r.pop(), Err(WireError::BadLen)));

    let mut bytes = wire::encode(&up_move()).unwrap();
    bytes.push(0);
    assert!(matches!(wire::decode::<Up>(&bytes), Err(WireError::Trailing(1))));
}

/// 热路径字节数。数字写进 PROTOCOL.md；变大说明改动了热路径的布局。
#[test]
fn hot_path_sizes() {
    let size = |v: &Up| wire::frame(v).unwrap().len();
    let one = size(&up_move());
    let four = size(&Up::Input(InputFrame { sid: 1, seen: 100, ev: vec![touch(Phase::Move, 123_456); 4] }));
    let tap = size(&Up::Input(InputFrame {
        sid: 1,
        seen: 100,
        ev: vec![Input::Gesture(Gesture::Tap { at: Pt { x: 540.0, y: 1200.0 } })],
    }));
    let shown = size(&Up::Shown(Shown { sid: 1, fid: 100, t: 123_456, decode_us: 5000 }));
    println!("move×1={one} move×4={four} tap={tap} shown={shown}");
    assert!(one <= 20 && four <= 66 && tap <= 17 && shown <= 9);
}

/// 钉住最热的两条消息的线上字节，防止有人在中间插入变体或字段。
#[test]
fn golden_bytes() {
    let up = wire::encode(&up_move()).unwrap();
    assert_eq!(
        up,
        [
            0, 1, 100, 1, // Up::Input, sid, seen, len
            0, // Input::Touch
            0, 1, // id, Phase::Move
            0, 0x20, 0x07, 0x44, // x = 540.5 = 0x44072000
            0, 0x08, 0x96, 0x44, // y = 1200.25 = 0x44960800
            128, // pressure
            0xc0, 0xc4, 0x07, // t = 123456
        ]
    );
    let ping = wire::encode(&ClientMsg::Ping { t: 300 }).unwrap();
    assert_eq!(ping, [2, 0xac, 0x02]);
}
