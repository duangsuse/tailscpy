//! 假的 B 端：给查看器做浏览器级验证（不需要真机）。
//!
//! 用法: cargo run --release -p hj-transport --example mock_b -- [端口] [web目录]
//! 然后用浏览器打开 http://127.0.0.1:<端口>/?t=<64位十六进制>&app=demo（令牌 `ab`×32）
//!
//! 跑的是**真的** hj-session + hj-transport（真握手、真编码、真 axum WS / HTTP / 管理端点）——
//! 只有平台层是假的：开会话后一个线程按 30 fps 往抓屏槽里交合成画面（一条滚动色带 + 方块 + 计数器），不注入输入。

use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, OnceLock};

use hj_proto::Input;
use hj_session::{Config, Host, OpenReq, Platform};
use hj_transport::{Opts, spawn};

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


#[derive(Default)]
struct MockPlatform {
    host: OnceLock<Arc<Host>>,
}

impl Platform for MockPlatform {
    fn open(&self, r: &OpenReq) -> Result<i32, String> {
        self.close(); // 停掉上一个会话的推帧线程
        let run = Arc::new(AtomicBool::new(true));
        let host = self.host.get().ok_or("host 未就绪")?.clone();
        let (w, h) = (r.w as usize, r.h as usize);
        let flag = run.clone();
        // 开会话后 ~1 秒、以及每次输入之后 PUSH_MS 内才推帧（之后画面静止：像真 App 一样，让两端能对账）。
        // 早先是 1.5 s：auto.js 每一步要等“画面安静 250 ms”，16 次点按光等这个就 28 s；250 ms 足够出七八帧。
        LAST_INPUT.store(now_ms() + 500, Release);
        // REPLAY=<trace 目录>：不推合成画面，改为回放语料里的变化帧（`hj-bench --emit` 吐原始帧），按 REPLAY_FPS（默认 30）循环推送。
        // 用来在真的查看器页面里测各个 rndr（hjvc 与外部编码器）的浏览器端解码 / 上传。画面尺寸要与 trace 一致（页面 &w=540&h=1200）。
        if let Ok(trace) = std::env::var("REPLAY") {
            let fps: f64 = std::env::var("REPLAY_FPS").ok().and_then(|v| v.parse().ok()).unwrap_or(30.0);
            let bench = std::env::var("HJ_BENCH").unwrap_or_else(|_| format!("{}/release/hj-bench", std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "target".into())));
            std::thread::spawn(move || {
                use std::io::Read;
                let period = std::time::Duration::from_secs_f64(1.0 / fps);
                let mut buf = vec![0u8; w * h * 4];
                while flag.load(Acquire) {
                    let mut ch = std::process::Command::new(&bench).args(["--emit", &trace]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().expect("起不来 hj-bench --emit");
                    let mut out = ch.stdout.take().unwrap();
                    while flag.load(Acquire) {
                        let t0 = std::time::Instant::now();
                        if out.read_exact(&mut buf).is_err() { break; }
                        let px: Vec<u32> = buf.chunks_exact(4).map(|c| 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32).collect();
                        host.cap.submit(hjvc::as_bytes(&px), w, h, w * 4);
                        if let Some(d) = period.checked_sub(t0.elapsed()) { std::thread::sleep(d); }
                    }
                    let _ = ch.kill();
                    let _ = ch.wait();
                }
            });
            STOP.lock().unwrap().replace(run);
            return Ok(1);
        }
        std::thread::spawn(move || {
            let mut t = 0u32;
            while flag.load(Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(33));
                if now_ms().saturating_sub(LAST_INPUT.load(Acquire)) > PUSH_MS {
                    continue;
                }
                let px = synth(w, h, t);
                host.cap.submit(hjvc::as_bytes(&px), w, h, w * 4);
                t += 1;
            }
        });
        STOP.lock().unwrap().replace(run);
        Ok(1)
    }

    fn close(&self) {
        if let Some(f) = STOP.lock().unwrap().take() {
            f.store(false, Release);
        }
    }

    fn inject(&self, ev: &Input) {
        LAST_INPUT.store(now_ms(), Release);
        // 键盘 / 文字 / 剪贴板打到日志（viewer/test.sh 的 keys 场景据此核对 A→B 整条链路）；剪贴板在这里存一份，clip_get 读它
        match ev {
            Input::Key(k) => {
                println!("[inject] key code={} down={} meta={:#x}", k.code, k.down, k.meta);
                // 模拟「B 里的应用响应 Ctrl+C」：把选中的文字放进剪贴板
                if k.down && k.code == 31 && k.meta & 0x1000 != 0 {
                    *CLIP.lock().unwrap() = "mock-selected-text 选中的文字".into();
                }
            }
            Input::Text(t) => println!("[inject] text {t:?}"),
            Input::Clip(t) => {
                println!("[inject] clip {t:?}");
                *CLIP.lock().unwrap() = t.clone();
            }
            _ => {}
        }
    }

    fn clip_get(&self) -> Result<String, String> {
        Ok(CLIP.lock().unwrap().clone())
    }
}

static CLIP: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// 输入之后继续推帧的时长（ms）。
const PUSH_MS: u64 = 250;
static LAST_INPUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> u64 {
    static T0: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
    T0.elapsed().as_millis() as u64 + 1
}

static STOP: std::sync::Mutex<Option<Arc<AtomicBool>>> = std::sync::Mutex::new(None);

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let port: u16 = a.first().and_then(|s| s.parse().ok()).unwrap_or(18099);
    let web = a.get(1).cloned().unwrap_or_else(|| format!("{}/../viewer/web", env!("CARGO_MANIFEST_DIR")));
    let platform = Arc::new(MockPlatform::default());
    let host = Host::new(Config { token: Some([0xab; 32]), whitelist: vec!["demo".into(), "com.android.settings".into()], fps: 60, zstd_level: 3, rndr: std::env::var("RNDR").unwrap_or_else(|_| "hjvc".into()), hist: 4, sdk: 36, device: "mock".into() }, platform.clone());
    let _ = platform.host.set(host.clone());
    spawn(host, Opts { port, webdir: web.into(), tailscale: false, wt_ip: None, extra_ip: None }).expect("监听失败");
    println!("假 B 端: http://127.0.0.1:{port}/?t={}&app=demo", "ab".repeat(32));
    std::thread::park();
}
