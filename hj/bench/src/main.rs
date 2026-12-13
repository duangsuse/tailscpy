//! 语料重放评测（goal-v2 S0）。
//!   hj-bench [--clock trace|<ms>] [--twice] [--jobs N] [--no-verify] [--out <目录>] <trace 目录或其父目录>…
//! trace 目录 = 含 manifest.json 的录制目录（host 的 `POST /rec/start` 写出，格式见 session/src/rec.rs）。
//! 时钟：`trace`（默认）用录制的时间戳喂 `Hint::TimeMs`；`<ms>` 是固定步长的模拟时钟（对照旧基线用）。
//! 输出：`report.md` / `report.json`（**无墙钟**，同输入两次逐字节相同）+ `timing.json`（编码墙钟耗时，不参与确定性）。
//! 退出码：有任何 0px 失败 → 1；`--twice` 且两次流哈希不同 → 2。

mod cands;
mod ledger;
mod rectcodec;
mod trace;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Instant;

use hjvc::{Decoder, Encoder};
use hj_proto::frame as msg;
use trace::Trace;

#[derive(Default, Clone)]
struct Res {
    name: String,
    w: usize,
    h: usize,
    frames: usize,
    changed: usize,
    bytes: u64,
    sizes: Vec<u32>,
    frame_ref: usize,
    copy_frames: usize,
    copy_rows: u64,
    pool_rows: u64,
    canvas_rows: u64,
    resid_rows: u64,
    reset_frames: usize,
    fails: usize,
    hash: u64,
    enc_ms: Vec<f64>,
    /// 原生解码器 `dec.dec` 累计微秒（只在 verify 打开时有；主帧，不含修复帧）
    dec_us: u128,
    enc_us: u128,
    us: [u64; 5],
    us_m: [u64; 2],
    est: [u64; 3],
    /// S2：JPEG 字节、有损像素（发出时）、守卫补发像素、停稳补发帧数 / 字节；与真值不同的像素（只允许在照片区）与平方误差和。
    lossy_bytes: u64,
    lossy_px: u64,
    guard_px: u64,
    refine_frames: usize,
    refine_bytes: u64,
    exact_bytes: u64,
    diff_px: u64,
    sq_err: f64,
    /// S4（HJ_PREDICT=k）：用 k 帧前的 A 画面 + 滚动带按真实原点差平移，与这一帧真值比：带内预测行 / 其中逐位相同 / 占位行。
    pred: [u64; 3],
    pred_px_bad: u64,
    /// S4：滚动帧的字节按「去程（露出没见过的内容）/ 回程（原点回到见过的范围）」分。
    fwd_bytes: u64,
    back_bytes: u64,
    back_layers: [u64; 7],
    back_rows: [u64; 4],
}

fn fnv(h: &mut u64, b: &[u8]) {
    for &x in b {
        *h = (*h ^ x as u64).wrapping_mul(0x100000001b3);
    }
}

fn pct(v: &[u32], p: f64) -> u32 {
    if v.is_empty() { return 0; }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[((s.len() - 1) as f64 * p) as usize]
}

fn png(path: &str, w: usize, h: usize, rgb: &[u8]) {
    use std::io::Write;
    let mut raw = Vec::with_capacity((w * 3 + 1) * h);
    for y in 0..h { raw.push(0); raw.extend_from_slice(&rgb[y * w * 3..(y + 1) * w * 3]); }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&raw).unwrap();
    let z = z.finish().unwrap();
    let mut o = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
    let mut chunk = |t: &[u8; 4], d: &[u8]| {
        o.extend_from_slice(&(d.len() as u32).to_be_bytes());
        let mut c = flate2::Crc::new();
        o.extend_from_slice(t); c.update(t);
        o.extend_from_slice(d); c.update(d);
        o.extend_from_slice(&c.sum().to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes()); ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr); chunk(b"IDAT", &z); chunk(b"IEND", &[]);
    std::fs::write(path, o).unwrap();
}

fn repair(enc: &mut Encoder, dec: &mut Decoder, verify: bool, r: &mut Res, fid: &mut u32, exact: bool, led: &mut Option<ledger::Ledger>, t: u32) {
    let input = if exact { hjvc::Input::Exact } else { hjvc::Input::Refine };
    if let Some(e) = enc.enc(input).0 {
        *fid += 1;
        let m = msg::frame(*fid, 0, e.epoch, e.origin, &e.ops);
        r.bytes += m.len() as u64;
        if exact {
            r.exact_bytes += m.len() as u64;
        } else {
            r.refine_frames += 1;
            r.refine_bytes += m.len() as u64;
        }
        r.lossy_bytes += e.stat.bytes[hjvc::layer::LOSSY as usize] as u64;
        fnv(&mut r.hash, &m);
        if let Some(l) = led { l.repair(*fid as usize, t, &e, m.len(), exact); }
        if verify && (dec.dec(&e).is_err() || dec.hash() != e.hash) { r.fails += 1; }
    }
    if verify && exact && dec.fb() != enc.snapshot().px { r.fails += 1; }
}

/// `verify = false`：只编码、只算流哈希，不跑解码器与 0px 比对（`--twice` 的第二遍、纯耗时轮次用；失败数不可信）。
fn run(tr: &Trace, clock: Option<u64>, led: &mut Option<ledger::Ledger>, verify: bool) -> Res {
    let mut r = Res { name: tr.name.clone(), w: tr.w, h: tr.h, hash: 0xcbf29ce484222325, ..Default::default() };
    // 模拟支持全部字面量的查看端；不读取包名、不依赖会话层。
    let mut cfg = hjvc::Config { jpeg_ok: true, delta_lit: true, refine_q: 0, ..Default::default() };
    if let Some(l) = std::env::var("HJ_ZSTD").ok().and_then(|v| v.parse().ok()) { cfg.zstd_level = l; } // 实验：zstd 级别（默认 3）
    let mut enc = Encoder::new(tr.w, tr.h, cfg);
    // HJ_PARAMS="key=val,key=val"：消融实验。
    if let Ok(ps) = std::env::var("HJ_PARAMS") {
        for kv in ps.split(',').filter(|s| !s.is_empty()) {
            let (k, v) = kv.split_once('=').expect("HJ_PARAMS key=val");
            assert!(enc.set_hint(hjvc::Hint::Param(k, v.parse().unwrap())), "未知参数 {k}");
        }
    }
    let mut dec = Decoder::new(tr.w, tr.h, 4);
    let (mut fid, mut first) = (0u32, true);
    let mut rep = trace::Replay::new(tr);
    let mut spare: Vec<u32> = Vec::new();
    let mut px: Vec<u32> = Vec::new();
    let mut i = 0u64;
    let refine_ms = enc.params().iter().find(|p| p.key == "refine_ms").map_or(300, |p| p.val as u64);
    let mut last_t: Option<u64> = None;
    let pred_k: usize = std::env::var("HJ_PREDICT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut snaps: std::collections::VecDeque<(Vec<u32>, Option<(usize, usize)>, i64, u32)> = Default::default();
    let mut view = Vec::new();
    let mut seen: Option<(u32, i64, i64)> = None; // (epoch, 见过的原点下界, 上界)
    while let Some((_seq, t)) = rep.advance().expect("trace 读取失败") {
        r.frames += 1;
        rep.cur_px_into(&mut px);
        let now = clock.map_or(t as u64, |c| i * c);
        if let Some(last) = last_t {
            let elapsed = now.saturating_sub(last);
            if elapsed >= refine_ms && refine_ms < 1000 && enc.refine_due().is_some() {
                repair(&mut enc, &mut dec, verify, &mut r, &mut fid, false, led, t);
            }
            if elapsed >= 1000 {
                repair(&mut enc, &mut dec, verify, &mut r, &mut fid, true, led, t);
                last_t = None;
            }
        }
        enc.set_hint(hjvc::Hint::TimeMs(now));
        i += 1;
        // 输入帧复制放在计时外（宿主是把槽里的帧所有权交给编码器）；复用编码器还回来的缓冲
        let mut input = std::mem::take(&mut spare);
        input.clear();
        input.extend_from_slice(&px);
        let t0 = Instant::now();
        let (e, rec) = enc.enc(input);
        let dt = t0.elapsed();
        spare = rec.unwrap_or(spare);
        // 与 host 一致：第一条有内容的帧带 RESET；None 不消耗“首帧”
        let flags = if first && e.is_some() { msg::RESET } else { 0 };
        first &= e.is_none();
        if let Some(e) = e {
            last_t = Some(now);
            r.changed += 1;
            fid += 1;
            let m = msg::frame(fid, flags, e.epoch, e.origin, &e.ops);
            r.bytes += m.len() as u64;
            r.sizes.push(m.len() as u32);
            if e.stat.copies > 0 {
                // 屏幕覆盖内容 [o, o+h)；回程 = 这一屏完全落在见过的范围里
                let (o, h) = (e.origin, tr.h as i64);
                match seen {
                    Some((ep, lo, hi)) if ep == e.epoch => {
                        if o >= lo && o + h <= hi {
                            r.back_bytes += m.len() as u64;
                            if std::env::var_os("HJ_BACKLIST").is_some() && m.len() > 3000 { eprintln!("BACK #{} {}B o={} resid={} bytes={:?}", i - 1, m.len(), o, e.stat.rows_resid, e.stat.bytes); }
                            for (k, b) in e.stat.bytes.iter().enumerate() { r.back_layers[k] += *b as u64; }
                            r.back_rows[0] += e.stat.pool_rows as u64; r.back_rows[1] += e.stat.canvas_rows as u64; r.back_rows[2] += e.stat.rows_resid as u64; r.back_rows[3] += 1;
                        } else { r.fwd_bytes += m.len() as u64; }
                        seen = Some((ep, lo.min(o), hi.max(o + h)));
                    }
                    _ => { r.fwd_bytes += m.len() as u64; seen = Some((e.epoch, o, o + h)); }
                }
            }
            r.frame_ref += e.stat.frame_ref as usize;
            r.copy_frames += (e.stat.copies > 0) as usize;
            r.copy_rows += e.stat.rows_dirty as u64 - e.stat.rows_resid as u64;
            r.pool_rows += e.stat.pool_rows as u64;
            r.canvas_rows += e.stat.canvas_rows as u64;
            r.resid_rows += e.stat.rows_resid as u64;
            r.reset_frames += (flags & msg::RESET != 0) as usize;
            fnv(&mut r.hash, &m);
            if let Some(l) = led { l.frame(i as usize - 1, t, &e, m.len(), &px, dt.as_micros() as u32); }
            if std::env::var_os("HJ_DETAIL").is_some() {
                let st = &e.stat;
                eprintln!("#{:4} t={:6} {:6}B copy={} sh={} dirty={} resid={} pool={} lits={} fills={} bytes[hist,copy,fill,ui,img,pool]={:?}", i - 1, t, m.len(), st.copies, st.shift, st.rows_dirty, st.rows_resid, st.pool_rows, st.lits, st.fills, st.bytes);
            }
            if let Ok(d) = std::env::var("HJ_DUMP") {
                // HJ_DUMP=<帧序号,…>：写 $HJ_DUMP_DIR/<序号>.png（画面）与 <序号>-own.png（归属着色：COPY 绿、FILL 蓝、UI 红、图 黄、池 青）
                if d.split(',').any(|x| x.parse::<u64>().ok() == Some(i - 1)) {
                    let dir = std::env::var("HJ_DUMP_DIR").unwrap_or("/var/tmp/hjb/dump".into());
                    std::fs::create_dir_all(&dir).unwrap();
                    let sn = enc.snapshot();
                    let rgb: Vec<u8> = sn.px.iter().flat_map(|&p| [p as u8, (p >> 8) as u8, (p >> 16) as u8]).collect();
                    png(&format!("{dir}/{}-{}.png", r.name.replace('/', "_"), i - 1), tr.w, tr.h, &rgb);
                    let col = |o: u8| -> [u8; 3] { match o { 1 => [0, 160, 0], 2 => [0, 0, 255], 3 => [255, 0, 0], 4 => [255, 255, 0], 5 => [0, 255, 255], 0 => [90, 90, 90], _ => [0, 0, 0] } };
                    let own: Vec<u8> = sn.own.iter().zip(&sn.px).flat_map(|(&o, &p)| { let c = col(o); [(c[0] as u32 / 2 + (p as u8 as u32) / 2) as u8, (c[1] as u32 / 2 + ((p >> 8) as u8 as u32) / 2) as u8, (c[2] as u32 / 2 + ((p >> 16) as u8 as u32) / 2) as u8] }).collect();
                    png(&format!("{dir}/{}-{}-own.png", r.name.replace('/', "_"), i - 1), tr.w, tr.h, &own);
                }
            }
            r.enc_ms.push(dt.as_secs_f64() * 1e3);
            r.enc_us += dt.as_micros();
            r.us[0] += e.stat.us_diff as u64; r.us[1] += e.stat.us_motion as u64; r.us[2] += e.stat.us_find as u64; r.us[3] += e.stat.us_resid as u64; r.us[4] += dt.as_micros() as u64; for i in 0..3 { r.est[i] += e.stat.est[i]; } r.lossy_bytes += e.stat.bytes[hjvc::layer::LOSSY as usize] as u64; r.lossy_px += e.stat.lossy_px; r.us_m[0] += e.stat.us_mirror as u64; r.us_m[1] += e.stat.us_guard as u64; r.guard_px += e.stat.guard_px;
            let packet = hjvc::Packet { reset: flags & msg::RESET != 0, ..(&e).into() };
            if verify {
                let t_dec = std::time::Instant::now();
                let dres = dec.dec(packet).map(|_| ());
                r.dec_us += t_dec.elapsed().as_micros();
                if let Err(er) = dres { r.fails += 1; if std::env::var_os("HJ_DETAIL").is_some() { eprintln!("DECODE ERR #{} {er}", i - 1); } }
                else if dec.hash() != e.hash { r.fails += 1; if std::env::var_os("HJ_DETAIL").is_some() { eprintln!("HASH MISMATCH #{}", i - 1); } }
            }
        }
        if let Ok(d) = std::env::var("HJ_DUMP_A") {
            // HJ_DUMP_A=<帧序号,…>：A 端画面（解码结果）写 $HJ_DUMP_DIR/<名>-<序号>-a.png，真值 -t.png
            if d.split(',').any(|x| x.parse::<u64>().ok() == Some(i - 1)) {
                let dir = std::env::var("HJ_DUMP_DIR").unwrap_or("/var/tmp/hjb/dump".into());
                std::fs::create_dir_all(&dir).unwrap();
                for (tag, buf) in [("a", dec.fb()), ("t", &px[..])] {
                    let rgb: Vec<u8> = buf.iter().flat_map(|&p| [p as u8, (p >> 8) as u8, (p >> 16) as u8]).collect();
                    png(&format!("{dir}/{}-{}-{tag}.png", r.name.replace('/', "_"), i - 1), tr.w, tr.h, &rgb);
                }
            }
        }
        if pred_k > 0 {
            if snaps.len() == pred_k {
                let (fb, band, o, ep) = &snaps[0];
                let d = dec.origin() - o;
                if *ep == dec.epoch() && d != 0 && band.is_some() {
                    let (lo, hi) = band.unwrap();
                    hjvc::render_shift(fb, tr.w, tr.h, *band, d, &mut view, 0);
                    for y in lo..hi {
                        let src = y as i64 + d;
                        if src < lo as i64 || src >= hi as i64 { r.pred[2] += 1; continue; }
                        r.pred[0] += 1;
                        let (a, b) = (&view[y * tr.w..(y + 1) * tr.w], &px[y * tr.w..(y + 1) * tr.w]);
                        if a == b { r.pred[1] += 1; } else { r.pred_px_bad += a.iter().zip(b).filter(|(p, q)| p != q).count() as u64; }
                    }
                }
                snaps.pop_front();
            }
            snaps.push_back((dec.fb().to_vec(), dec.band(), dec.origin(), dec.epoch()));
        }
        // 正确性（规则 6：A 的画面对真值）：不同的像素只允许落在照片区（有损）；照片区以外一个都不许错
        let mut bad_outside = false;
        if verify && dec.fb() != &px[..] {
            let mut bl = hjvc::lossy::Blocks::new(&px, tr.w, tr.h);
            for (k, (&a, &b)) in dec.fb().iter().zip(px.iter()).enumerate() {
                if a == b { continue; }
                if !bl.near(k % tr.w, k / tr.w) { bad_outside = true; if std::env::var_os("HJ_DETAIL").is_some() { eprintln!("OUTSIDE #{} at ({},{}) A={:08x} truth={:08x}", i - 1, k % tr.w, k / tr.w, a, b); } break; }
                r.diff_px += 1;
                for s in [0, 8, 16] { let d = ((a >> s) & 0xFF) as f64 - ((b >> s) & 0xFF) as f64; r.sq_err += d * d; }
            }
        }
        if bad_outside {
            r.fails += 1;
            if std::env::var_os("HJ_DETAIL").is_some() {
                let bad: Vec<usize> = (0..tr.h).filter(|&y| dec.fb()[y * tr.w..(y + 1) * tr.w] != px[y * tr.w..(y + 1) * tr.w]).collect();
                let x: Vec<usize> = (0..tr.w).filter(|&x| dec.fb()[bad[0] * tr.w + x] != px[bad[0] * tr.w + x]).collect();
                eprintln!("FAIL #{} 坏行 {} 首行 {} 列 {:?}..{:?}", i - 1, bad.len(), bad[0], x.first(), x.last());
            }
        }
    }
    // 录制结束后模拟一次完整停稳，不能省略最终无损传输成本。
    if let Some(t) = last_t {
        let t = t as u32;
        if refine_ms < 1000 { repair(&mut enc, &mut dec, verify, &mut r, &mut fid, false, led, t); }
        repair(&mut enc, &mut dec, verify, &mut r, &mut fid, true, led, t);
    }
    let _ = spare;
    r
}

fn collect(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    if p.join("manifest.json").is_file() && p.join("frames.idx").is_file() { out.push(p.to_path_buf()); return; }
    let mut kids: Vec<_> = std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    kids.sort();
    for k in kids { collect(&k, out); }
}

fn main() {
    let mut a: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |k: &str| a.iter().position(|s| s == k).map(|i| { a.remove(i); }).is_some();
    let twice = flag("--twice");
    let emit = flag("--emit"); // 把单条 trace 的每个变化帧按原始像素写到 stdout（外部编码器的输入；格式见 --raw-fmt）
    let verify_raw = flag("--verify-raw"); // 从 stdin 读外部解码器吐出的原始帧，逐帧与 trace 比对，stdout 打印 JSON
    let flag_nv = flag("--no-verify"); // 只编码 + 流哈希：不跑解码器与 0px 比对（纯耗时 / 哈希轮次，约快 1/3；失败数不可信）
    let mut opt = |k: &str| a.iter().position(|s| s == k).map(|i| { let v = a.remove(i + 1); a.remove(i); v });
    let clock = match opt("--clock").as_deref() { None | Some("trace") => None, Some(v) => Some(v.parse::<u64>().expect("--clock trace|<ms>")) };
    let out = opt("--out");
    let ledger_dir = opt("--ledger");
    let jobs_arg = opt("--jobs");
    let rect = opt("--rect");
    let stride: usize = opt("--stride").map_or(1, |v| v.parse().expect("--stride N")).max(1);
    let raw_fmt = opt("--raw-fmt").unwrap_or_else(|| "rgba".into()); // rgba | rgb24（gbrp 由 ffmpeg 自己转）
    let ledger_fast = std::env::var_os("HJ_LEDGER_FAST").is_some(); // 只记字节与耗时，跳过重复内容 / 位移核验（它们的哈希集合会冲掉缓存、抬高编码耗时）
    let mut dirs = Vec::new();
    for p in &a { collect(std::path::Path::new(p), &mut dirs); }
    if let Some(c) = rect {
        let comp = rectcodec::Comp::parse(&c).unwrap_or_else(|| panic!("--rect none|zstd<N>|lz4|deflate<N>，不是 {c}"));
        let tr = Trace::load(dirs.first().expect("--rect 要一条 trace 目录")).expect("trace 加载失败");
        println!("{}", rectcodec::run(&tr, comp));
        return;
    }
    if emit || verify_raw {
        let d = dirs.first().expect("--emit/--verify-raw 要一条 trace 目录");
        raw_io(d, emit, &raw_fmt, stride);
        return;
    }
    if dirs.is_empty() { eprintln!("用法: hj-bench [--clock trace|<ms>] [--twice] [--out 目录] <trace 目录…>"); std::process::exit(64); }
    let mut results = Vec::new();
    let mut nondet = 0;
    let mut timing = String::from("{\n");
    let mut ledgers: Vec<ledger::Ledger> = Vec::new();
    // 各 trace 互相独立：默认按 CPU 核数并行（--jobs N 指定；=1 串行）。并行会让编码墙钟互相干扰，
    // 所以 HJ_LEDGER_FAST（耗时轮次）与任何 HJ_* 调试输出默认串行；字节 / 哈希 / 报表与线程数无关（按输入顺序汇总）。
    let debug_env = std::env::vars().any(|(k, _)| k.starts_with("HJ_") && !matches!(k.as_str(), "HJ_PARAMS" | "HJ_USEC" | "HJ_LEDGER_FAST"));
    // 每个线程峰值约 350 MB（完整账本模式）：按 MemAvailable 限一下，免得把机器挤爆
    let mem_cap = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| m.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<usize>().ok())).map_or(4, |kb| (kb / 524_288).max(1));
    let verify = !flag_nv || debug_env;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let jobs = jobs_arg.map(|v| v.parse::<usize>().expect("--jobs N")).unwrap_or(if ledger_fast || debug_env { 1 } else { cores.min(8).min(mem_cap) }).clamp(1, dirs.len());
    struct Job { r: Res, led: Option<ledger::Ledger>, nondet: bool }
    let work = |d: &std::path::PathBuf| -> Job {
        let tr = Trace::load(d).unwrap_or_else(|e| panic!("{e}"));
        let mut led = ledger_dir.as_ref().map(|_| ledger::Ledger::new(&tr.name, tr.w, tr.h, ledger_fast));
        let r = run(&tr, clock, &mut led, verify);
        let nondet = twice && run(&tr, clock, &mut None, false).hash != r.hash;
        Job { r, led, nondet }
    };
    let jobs_out: Vec<Job> = if jobs <= 1 { dirs.iter().map(&work).collect() } else {
        // 大的先发（frames.bin 字节数降序），减少尾部空转；结果按输入下标放回，输出顺序不变
        let mut order: Vec<usize> = (0..dirs.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(std::fs::metadata(dirs[i].join("frames.bin")).map_or(0, |m| m.len())));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<Job>>> = (0..dirs.len()).map(|_| std::sync::Mutex::new(None)).collect();
        std::thread::scope(|sc| {
            for _ in 0..jobs {
                std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(sc, || loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&i) = order.get(k) else { break };
                    *slots[i].lock().unwrap() = Some(work(&dirs[i]));
                }).unwrap();
            }
        });
        slots.into_iter().map(|m| m.into_inner().unwrap().unwrap()).collect()
    };
    if jobs > 1 { eprintln!("（{jobs} 线程并行；编码墙钟会互相干扰，要耗时请 --jobs 1）"); }
    for Job { r, led, nondet: nd } in jobs_out {
        if let Some(l) = led { ledgers.push(l); }
        if nd { nondet += 1; eprintln!("!! 非确定: {}", r.name); }
        let mut t = r.enc_ms.clone();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |f: f64| t.get(((t.len().max(1) - 1) as f64 * f) as usize).copied().unwrap_or(0.0);
        let _ = writeln!(timing, "  {:?}: {{\"enc_ms_p50\":{:.2},\"enc_ms_p90\":{:.2},\"enc_ms_max\":{:.2},\"enc_us\":{},\"dec_us\":{},\"frames\":{}}},", r.name, q(0.5), q(0.9), q(1.0), r.enc_us, r.dec_us, r.frames);
        if r.est[0] > 0 { eprintln!("  JPEG 估算: 总 {} KB，其中大图片类字面量 {} KB → q60 {} KB / q85 {} KB", r.bytes / 1024, r.est[0] / 1024, r.est[1] / 1024, r.est[2] / 1024); }
        if std::env::var_os("HJ_USEC").is_some() { let n = r.changed.max(1) as u64; eprintln!("  µs/帧 平均: 比较+哈希 {} 位移段(含find) {} 其中find {} 残差 {} 总 {}（镜像 {} 守卫 {}）", r.us[0] / n, r.us[1] / n, r.us[2] / n, r.us[3] / n, r.us[4] / n, r.us_m[0] / n, r.us_m[1] / n); }
        eprintln!("{:48} {:4} 帧 {:8.1} KB  失败 {}", r.name, r.frames, r.bytes as f64 / 1e3, r.fails);
        if r.back_bytes > 0 {
            eprintln!("    滚动帧：去程 {:.1} KB，回程 {:.1} KB（回程/去程 {:.1}%）；回程按层 KB [hist,copy,fill,ui,img,pool,lossy] {:?}；回程 {} 帧 池行 {} 画布行 {} 残差行 {}", r.fwd_bytes as f64 / 1e3, r.back_bytes as f64 / 1e3, r.back_bytes as f64 * 100.0 / r.fwd_bytes.max(1) as f64, r.back_layers.map(|b| b / 1000), r.back_rows[3], r.back_rows[0], r.back_rows[1], r.back_rows[2]);
        }
        if r.pred[0] > 0 {
            eprintln!("    重投影（{} 帧前的画面平移）：带内预测 {} 行，逐位相同 {:.1}%，错 {} px；前沿占位 {} 行", std::env::var("HJ_PREDICT").unwrap_or_default(), r.pred[0], r.pred[1] as f64 * 100.0 / r.pred[0] as f64, r.pred_px_bad, r.pred[2]);
        }
        if r.lossy_px > 0 || r.diff_px > 0 {
            eprintln!("    运动 {:.1} KB，最终无损 {:.1} KB", (r.bytes - r.refine_bytes - r.exact_bytes) as f64 / 1e3, r.exact_bytes as f64 / 1e3);
            let psnr = if r.sq_err > 0.0 { 10.0 * (255.0f64 * 255.0 * 3.0 * r.diff_px as f64 / r.sq_err).log10() } else { f64::INFINITY };
            eprintln!("    有损: JPEG {:.1} KB（{} Mpx）守卫补发 {} px，停稳补发 {} 帧 {:.1} KB；与真值不同 {} px·帧，这些像素 PSNR {:.1} dB", r.lossy_bytes as f64 / 1e3, r.lossy_px / 1_000_000, r.guard_px, r.refine_frames, r.refine_bytes as f64 / 1e3, r.diff_px, psnr);
        }
        results.push((r, (q(0.5), q(0.9), q(1.0))));
    }
    timing.push_str("  \"_\": 0\n}\n");
    // ---- 报表（无墙钟）
    let mut md = String::new();
    let ck = clock.map_or("trace（录制时间戳）".to_string(), |c| format!("固定 {c} ms/帧"));
    let _ = writeln!(md, "# hj-bench 报表\n\n时钟：{ck}　统一配置（无包名预设）\n");
    let _ = writeln!(md, "| trace | 尺寸 | 帧 | 变化帧 | 总 KB | 帧字节 p50 | p90 | p99 | max | FRAME_REF | COPY 帧 % | COPY 行 | 池行 | 画布行 | 残差行 | 0px 失败 | 流哈希 |");
    let _ = writeln!(md, "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    let mut tot = Res::default();
    let mut json = Vec::new();
    for (r, _) in &results {
        let cp = 100.0 * r.copy_frames as f64 / r.changed.max(1) as f64;
        let _ = writeln!(md, "| {} | {}x{} | {} | {} | {:.1} | {} | {} | {} | {} | {} | {:.1} | {} | {} | {} | {} | {} | {:016x} |", r.name, r.w, r.h, r.frames, r.changed, r.bytes as f64 / 1e3,
            pct(&r.sizes, 0.5), pct(&r.sizes, 0.9), pct(&r.sizes, 0.99), pct(&r.sizes, 1.0), r.frame_ref, cp, r.copy_rows, r.pool_rows, r.canvas_rows, r.resid_rows, r.fails, r.hash);
        tot.frames += r.frames; tot.changed += r.changed; tot.bytes += r.bytes; tot.fails += r.fails; tot.copy_frames += r.copy_frames;
        json.push(format!("{{\"name\":{:?},\"w\":{},\"h\":{},\"frames\":{},\"changed\":{},\"bytes\":{},\"p50\":{},\"p90\":{},\"p99\":{},\"max\":{},\"frame_ref\":{},\"copy_frames\":{},\"copy_rows\":{},\"pool_rows\":{},\"canvas_rows\":{},\"resid_rows\":{},\"fails\":{},\"hash\":\"{:016x}\"}}",
            r.name, r.w, r.h, r.frames, r.changed, r.bytes, pct(&r.sizes, 0.5), pct(&r.sizes, 0.9), pct(&r.sizes, 0.99), pct(&r.sizes, 1.0), r.frame_ref, r.copy_frames, r.copy_rows, r.pool_rows, r.canvas_rows, r.resid_rows, r.fails, r.hash));
    }
    let _ = writeln!(md, "\n合计：{} 帧（变化 {}），{:.1} KB，COPY 帧 {:.1}%，**0px 失败 {}**", tot.frames, tot.changed, tot.bytes as f64 / 1e3, 100.0 * tot.copy_frames as f64 / tot.changed.max(1) as f64, tot.fails);
    let _ = writeln!(md, "\n编码耗时（本机墙钟，不参与确定性，也写在 timing.json）：");
    for (r, (a, b, c)) in &results { let _ = writeln!(md, "- {}: p50 {:.2} / p90 {:.2} / max {:.2} ms", r.name, a, b, c); }
    let _: BTreeMap<(), ()> = BTreeMap::new();
    if let Some(o) = out {
        std::fs::create_dir_all(&o).unwrap();
        // 报表正文不含墙钟：把耗时段单独放 timing.md，report.md 只留确定性部分
        let (det, tim) = md.split_once("\n编码耗时").unwrap();
        std::fs::write(format!("{o}/report.md"), det).unwrap();
        std::fs::write(format!("{o}/timing.md"), format!("编码耗时{tim}")).unwrap();
        std::fs::write(format!("{o}/report.json"), format!("[\n{}\n]\n", json.join(",\n"))).unwrap();
        std::fs::write(format!("{o}/timing.json"), timing).unwrap();
    }
    if let Some(d) = &ledger_dir {
        ledger::write_bytes(d, &ledgers, &std::env::var("HJ_PARAMS").unwrap_or_default());
        ledger::write_timing(d, &ledgers);
        ledger::write_cands(d, &ledgers, results.iter().map(|(r, _)| r.bytes).sum());
    }
    print!("{md}");
    if tot.fails > 0 { std::process::exit(1); }
    if nondet > 0 { std::process::exit(2); }
}

/// 外部编码器对照用的原始帧出入口：`--emit` 写出每个变化帧（rgba 或 rgb24），`--verify-raw` 读回比对。
/// 帧序 = 编码器入口的变化帧序（与 hj-bench 评测同一输入）；stderr 第一行是 `w h 帧数`。
fn raw_io(dir: &std::path::Path, emit: bool, fmt: &str, stride: usize) {
    use std::io::{Read, Write};
    let tr = Trace::load(dir).expect("trace 加载失败");
    let bpp = match fmt { "rgba" => 4, "rgb24" | "bgr24" | "gbrp" => 3, f => panic!("--raw-fmt rgba|rgb24|bgr24|gbrp，不是 {f}") };
    let plane = tr.w * tr.h;
    let mut rep = trace::Replay::new(&tr);
    let mut px: Vec<u32> = Vec::new();
    let mut buf = vec![0u8; tr.w * tr.h * bpp];
    let (mut n, mut bad, mut got, mut first_bad) = (0u64, 0u64, 0u64, None);
    let (mut out, mut inp) = (std::io::BufWriter::with_capacity(1 << 22, std::io::stdout().lock()), std::io::stdin().lock());
    let mut frame = vec![0u8; tr.w * tr.h * bpp];
    let (mut sq_sum, mut psnr_min) = (0.0f64, 99.0f64);
    let mut idx = 0usize;
    while let Some(_) = rep.advance().expect("trace 读取失败") {
        idx += 1;
        if (idx - 1) % stride != 0 { continue; }
        rep.cur_px_into(&mut px);
        for (i, p) in px.iter().enumerate() {
            let (r, g, b) = ((p & 0xFF) as u8, (p >> 8 & 0xFF) as u8, (p >> 16 & 0xFF) as u8);
            match fmt {
                "rgba" => buf[i * 4..i * 4 + 4].copy_from_slice(&[r, g, b, 255]),
                "rgb24" => buf[i * 3..i * 3 + 3].copy_from_slice(&[r, g, b]),
                "bgr24" => buf[i * 3..i * 3 + 3].copy_from_slice(&[b, g, r]),
                _ => { buf[i] = g; buf[plane + i] = b; buf[2 * plane + i] = r; } // gbrp：G、B、R 三个平面
            }
        }
        if emit {
            if n == 0 { eprintln!("{} {} {}", tr.w, tr.h, tr.recs_len()); }
            if out.write_all(&buf).is_err() { break; }
        } else if inp.read_exact(&mut frame).is_ok() {
            got += 1;
            if frame != buf {
                bad += 1; first_bad.get_or_insert(n);
                let se: u64 = frame.iter().zip(&buf).map(|(a, b)| { let d = *a as i32 - *b as i32; (d * d) as u64 }).sum();
                let mse = se as f64 / frame.len() as f64;
                let ps = 10.0 * (255.0f64 * 255.0 / mse).log10(); sq_sum += ps; psnr_min = psnr_min.min(ps);
            } else { sq_sum += 99.0; }
        }
        n += 1;
    }
    if emit { let _ = out.flush(); } else {
        println!("{{\"frames\":{n},\"decoded\":{got},\"mismatch\":{bad},\"first_bad\":{},\"psnr_mean\":{:.2},\"psnr_min\":{:.2}}}", first_bad.map_or("null".into(), |v| v.to_string()), if got > 0 { sq_sum / got as f64 } else { 0.0 }, psnr_min);
    }
}
