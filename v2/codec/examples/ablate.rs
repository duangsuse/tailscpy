//! 消融：同一份语料下逐个关掉编码器特性，看每个特性对「下行字节」和「编码耗时」的实际贡献；
//! 并按交互类型（kind）与 App 统计字节落在哪里。
//!
//! 用法: cargo run --release -p hj-codec --example ablate -- [语料目录] [配置名过滤]
//!   配置名过滤：如「全开」只跑一个配置；环境变量 HJ_VERBOSE=1 打印每帧统计。
//!
//! 与 `corpus` 的差别：这里给编码器喂了模拟时钟（每帧 33ms），否则 `now_ms` 恒为 0，
//! 「整页稳定 120ms 才登记」「滚动间隔 150ms」这些池相关逻辑不会生效，测不出精灵池的真实贡献。

use std::collections::BTreeMap;
use std::time::Instant;

use hj_codec::{layer, Config, Decoder, Encoder};

/// 只读 PNG 头拿尺寸（不解码整张图）。
fn png_size(path: &str) -> (usize, usize) {
    let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    (info.width as usize, info.height as usize)
}

fn load(path: &str) -> (usize, usize, Vec<u32>) {
    let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    assert!(matches!(info.color_type, png::ColorType::Rgba), "{:?}", info.color_type);
    let px = buf[..info.buffer_size()].chunks_exact(4).map(|c| 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32).collect();
    (info.width as usize, info.height as usize, px)
}

/// 取 JSON 里的一个字段值（字符串或数字）。
fn field<'a>(l: &'a str, k: &str) -> &'a str {
    let pat = format!("\"{k}\":");
    let i = l.find(&pat).unwrap() + pat.len();
    let rest = &l[i..].trim_start();
    if let Some(r) = rest.strip_prefix('"') {
        &r[..r.find('"').unwrap()]
    } else {
        rest[..rest.find(|c: char| c == ',' || c == '}').unwrap()].trim_start()
    }
}

/// 一组帧（按采集顺序）。**像素按需加载**（786 帧 × 11MB = 9GB，不能全留在内存里）。
struct Frames {
    app: String,
    seq: u32,
    kind: String,
    w: usize,
    h: usize,
    path: String,
    png_bytes: usize,
}

fn corpus(root: &str) -> Vec<Frames> {
    let meta = std::fs::read_to_string(format!("{root}/meta.jsonl")).unwrap();
    let mut rows: Vec<(String, u32, String)> = meta
        .lines()
        .map(|l| (field(l, "app").to_string(), field(l, "seq").parse().unwrap(), field(l, "kind").to_string()))
        .collect();
    rows.sort();
    rows.iter()
        .map(|(app, seq, kind)| {
            let p = format!("{root}/{app}/{seq:04}.png");
            let (w, h) = png_size(&p);
            let png_bytes = std::fs::metadata(&p).unwrap().len() as usize;
            Frames { app: app.clone(), seq: *seq, kind: kind.clone(), w, h, path: p, png_bytes }
        })
        .collect()
}

struct Out {
    total: usize,
    changed: usize,
    per_layer: [usize; layer::N],
    lossy_diff_px: u64,
    times: Vec<f64>,
    dec_times: Vec<f64>,
    by_kind: BTreeMap<String, (usize, usize, usize)>, // 帧数 / 字节 / PNG 字节
    kind_bytes: BTreeMap<String, Vec<usize>>,        // 每种交互的每帧字节
    copy_hits: usize,                                 // COPY 命中的帧数
    resid_ratio: Vec<f64>,                            // 平移后残差行数占比
    by_app: BTreeMap<String, (usize, usize)>,
    heaviest: Vec<(usize, String, u32)>,
}

/// 一趟语料同时跑所有配置：PNG 只解码一次（786 帧 × 11MB，解码本身就要两分钟）。
fn run_all(frames: &[Frames], cases: &[(String, (bool, usize, bool, bool, i32))]) -> Vec<Out> {
    let mut outs: Vec<Out> = cases.iter().map(|_| Out {
        total: 0,
        changed: 0,
        per_layer: [0; layer::N],
        lossy_diff_px: 0,
        times: Vec::new(),
        dec_times: Vec::new(),
        by_kind: BTreeMap::new(),
        kind_bytes: BTreeMap::new(),
        copy_hits: 0,
        resid_ratio: Vec::new(),
        by_app: BTreeMap::new(),
        heaviest: Vec::new(),
    })
    .collect();
    let mut encs: Vec<Option<Encoder>> = (0..cases.len()).map(|_| None).collect();
    let mut decs: Vec<Option<Decoder>> = (0..cases.len()).map(|_| None).collect();
    let mut cur_app = String::new();
    let mut clock = 0u64;
    let step = step_ms();
    for f in frames {
        if f.app != cur_app {
            cur_app = f.app.clone();
            for (i, (_, c)) in cases.iter().enumerate() {
                encs[i] = Some(Encoder::new(f.w, f.h, cfg(c.0, c.1, c.2, c.3, c.4)));
                decs[i] = Some(Decoder::new(f.w, f.h, 4));
            }
        }
        clock += step;
        let (_, _, px) = load(&f.path);
        for (i, _) in cases.iter().enumerate() {
            let o = &mut outs[i];
            let e = encs[i].as_mut().unwrap();
            e.set_time(clock);
            let t = Instant::now();
            let (enc_res, _) = e.encode(px.clone());
            let dt = t.elapsed().as_secs_f64() * 1e3;
            let d = decs[i].as_mut().unwrap();
            let mut bytes = 0usize;
            match enc_res {
                None => {
                    d.apply(&[]).unwrap();
                }
                Some(e) => {
                    if std::env::var("HJ_VERBOSE").is_ok() {
                        eprintln!("{:>40} {:>5} dirty={:<5} resid={:<5} copies={} shift={} bytes={:?}", f.app, f.seq, e.stat.rows_dirty, e.stat.rows_resid, e.stat.copies, e.stat.shift, e.stat.bytes);
                    }
                    o.changed += 1;
                    if e.stat.copies > 0 {
                        o.copy_hits += 1;
                    }
                    if e.stat.rows_dirty > 0 {
                        o.resid_ratio.push(e.stat.rows_resid as f64 / e.stat.rows_dirty as f64);
                    }
                    o.times.push(dt);
                    o.total += e.ops.len();
                    bytes = e.ops.len();
                    for (j, b) in e.stat.bytes.iter().enumerate() {
                        o.per_layer[j] += *b as usize;
                    }
                    let td = Instant::now();
                    d.apply_at(e.epoch, e.origin, &e.ops).unwrap();
                    o.dec_times.push(td.elapsed().as_secs_f64() * 1e3);
                    assert_eq!(d.hash(), e.hash, "哈希不一致");
                }
            }
            // `HJ_REFINE=1`：每帧之后都当作停稳，补发高质量（步进语料每帧之间都是静止的；上限估计）
            if std::env::var_os("HJ_REFINE").is_some() {
                if let Some(r) = e.refine() {
                    o.total += r.ops.len();
                    bytes += r.ops.len();
                    for (j, b) in r.stat.bytes.iter().enumerate() {
                        o.per_layer[j] += *b as usize;
                    }
                    d.apply_at(r.epoch, r.origin, &r.ops).unwrap();
                    assert_eq!(d.hash(), r.hash, "补发哈希不一致");
                }
            }
            // 正确性：不同的像素只允许在照片区（有损）
            if d.fb() != &px[..] {
                let mut bl = hj_codec::lossy::Blocks::new(&px, f.w, f.h);
                for (k, (a, b)) in d.fb().iter().zip(px.iter()).enumerate() {
                    if a != b {
                        o.lossy_diff_px += 1;
                        assert!(bl.near(k % f.w, k / f.w), "{}:{:04} 照片区以外与原图不同 ({}, {})", f.app, f.seq, k % f.w, k / f.w);
                    }
                }
            }
            let k = o.by_kind.entry(f.kind.clone()).or_insert((0, 0, 0));
            k.0 += 1;
            k.1 += bytes;
            k.2 += f.png_bytes;
            o.kind_bytes.entry(f.kind.clone()).or_default().push(bytes);
            let a = o.by_app.entry(f.app.clone()).or_insert((0, 0));
            a.0 += bytes;
            a.1 += f.png_bytes;
            o.heaviest.push((bytes, format!("{}:{:04} {}", f.app, f.seq, f.kind), f.seq));
        }
    }
    outs
}

/// 显式列出所有字段（Config 没有 Clone，就不靠 `..base`）。
fn cfg(motion: bool, pool_bytes: usize, canvas: bool, edge_copy: bool, zstd_level: i32) -> Config {
    let s3 = std::env::var_os("HJ_S3").is_some();
    Config {
        hist: 4,
        zstd_level,
        motion,
        pool_bytes,
        retain_gap_ms: 150,
        page_stable_ms: 120,
        canvas,
        canvas_min_rows: 4,
        shift_rounds: 3,
        min_votes: 24,
        min_seg: 16,
        edge_copy,
        xform: true,
        // S3 之前的行为（与 S0 / S1 基线逐位一致）；`HJ_S3=1` 打开 S3 的全部机制（delta_lit 除外：语料没有对应的客户端能力问题，一并打开）
        cell_copy: s3,
        cell_min_seg: 8,
        lit_try_both: s3,
        block_copy: s3,
        delta_lit: s3,
        approx_milli: 0,
        cell_vote: true,
        jpeg_est: false,
        // S2：`HJ_LOSSY=<q>` 打开有损图片（照片块 JPEG）；其余有损参数用默认
        jpeg_ok: lossy_q() > 0,
        lossy_q: lossy_q(),
        ..Config::default()
    }
}

fn lossy_q() -> u8 {
    std::env::var("HJ_LOSSY").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// 模拟时钟间隔（ms）：`--clock-ms N`，其次环境变量 `HJ_STEP_MS`，默认 33。
/// 池 / 整页登记的结论必须用 ≥ 200 的间隔（doc/60-bench-e2e §2）。
fn step_ms() -> u64 {
    let v: Vec<String> = std::env::args().collect();
    v.iter().position(|s| s == "--clock-ms").and_then(|i| v.get(i + 1)).cloned().or_else(|| std::env::var("HJ_STEP_MS").ok()).and_then(|v| v.parse().ok()).unwrap_or(33)
}

fn main() {
    let mut a: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = a.iter().position(|s| s == "--clock-ms") {
        a.drain(i..(i + 2).min(a.len()));
    }
    println!("模拟时钟 {} ms/帧", step_ms());
    let root = a.first().filter(|s| !s.starts_with("--")).cloned().unwrap_or("/tmp/corpus".into());
    let frames = corpus(&root);
    let png: usize = frames.iter().map(|f| f.png_bytes).sum();
    println!("语料 {} 帧（{} 个 App），{}×{}，设备 PNG {:.1} MB", frames.len(), frames.iter().map(|f| f.app.clone()).collect::<std::collections::BTreeSet<_>>().len(), frames[0].w, frames[0].h, png as f64 / 1e6);
    println!(
        "{:<20} {:>9} {:>8} {:>7} | {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} | {:>8} {:>8} {:>8}",
        "配置", "总KB", "KB/帧", "PNG%", "history", "copy", "fill", "lit-ui", "lit-img", "pool", "enc中位", "enc p90", "dec中位"
    );
    let cases: Vec<(String, (bool, usize, bool, bool, i32))> = vec![
        ("全开（当前默认）".into(), (true, 64 << 20, true, true, 3)),
        ("关滚动检测(COPY)".into(), (false, 64 << 20, true, true, 3)),
        ("关精灵池".into(), (true, 0, true, true, 3)),
        ("关滚动画布".into(), (true, 64 << 20, false, true, 3)),
        ("关边缘带COPY".into(), (true, 64 << 20, true, false, 3)),
        ("只留 FILL/LIT".into(), (false, 0, true, false, 3)),
        ("zstd 级别 1".into(), (true, 64 << 20, true, true, 1)),
        ("zstd 级别 19".into(), (true, 64 << 20, true, true, 19)),
    ];
    let cases: Vec<(String, (bool, usize, bool, bool, i32))> = cases
        .into_iter()
        .filter(|(n, _)| a.get(1).map_or(true, |f| n.contains(f.as_str())))
        .collect();
    let outs = run_all(&frames, &cases);
    for (i, (name, _)) in cases.iter().enumerate() {
        let o = &outs[i];
        let mut t = o.times.clone();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |f: f64| t.get(((t.len() - 1) as f64 * f) as usize).copied().unwrap_or(0.0);
        let mut dt = o.dec_times.clone();
        dt.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let dq = |f: f64| dt.get(((dt.len() - 1) as f64 * f) as usize).copied().unwrap_or(0.0);
        let kb = o.total as f64 / 1e3;
        println!(
            "{:<20} {:>9.1} {:>8.1} {:>6.1}% | {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} | {:>7.1}ms {:>7.1}ms {:>7.1}ms",
            name,
            kb,
            kb / o.changed.max(1) as f64,
            100.0 * o.total as f64 / png as f64,
            o.per_layer[layer::HIST as usize] / 1000,
            o.per_layer[layer::COPY as usize] / 1000,
            o.per_layer[layer::FILL as usize] / 1000,
            o.per_layer[layer::LIT_UI as usize] / 1000,
            o.per_layer[layer::LIT_IMG as usize] / 1000,
            o.per_layer[layer::POOL as usize] / 1000,
            q(0.5),
            q(0.9),
            dq(0.5),
        );
    }
    // 字节落在哪种交互上
    let b = &outs[0];
    println!("\n按交互类型（默认配置）：");
    println!("{:<14} {:>6} {:>10} {:>10} {:>8}", "kind", "帧数", "下行KB", "PNG KB", "占比");
    let mut rows: Vec<(&String, &(usize, usize, usize))> = b.by_kind.iter().collect();
    rows.sort_by_key(|(_, v)| std::cmp::Reverse(v.1));
    for (k, v) in rows {
        println!("{:<14} {:>6} {:>10.1} {:>10.1} {:>7.1}%", k, v.0, v.1 as f64 / 1e3, v.2 as f64 / 1e3, 100.0 * v.1 as f64 / b.total.max(1) as f64);
    }
    println!("\n每帧字节分布（KB）：");
    println!("{:<14} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8}", "kind", "帧数", "中位", "p90", "p99", "最大", ">30KB");
    let mut rows: Vec<(&String, &Vec<usize>)> = b.kind_bytes.iter().collect();
    rows.sort_by_key(|(_, v)| std::cmp::Reverse(v.iter().sum::<usize>()));
    for (k, v) in rows {
        let mut s2 = v.clone();
        s2.sort_unstable();
        let q = |f: f64| s2.get(((s2.len() - 1) as f64 * f) as usize).copied().unwrap_or(0) as f64 / 1024.0;
        let over = s2.iter().filter(|&&x| x > 30 * 1024).count();
        println!("{:<14} {:>6} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>7.0}%", k, s2.len(), q(0.5), q(0.9), q(0.99), q(1.0), 100.0 * over as f64 / s2.len().max(1) as f64);
    }
    let all: Vec<usize> = b.kind_bytes.values().flatten().copied().collect();
    let mut s2 = all.clone();
    s2.sort_unstable();
    let q = |f: f64| s2.get(((s2.len() - 1) as f64 * f) as usize).copied().unwrap_or(0) as f64 / 1024.0;
    println!("{:<14} {:>6} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>7.0}%", "全部", s2.len(), q(0.5), q(0.9), q(0.99), q(1.0), 100.0 * s2.iter().filter(|&&x| x > 30 * 1024).count() as f64 / s2.len().max(1) as f64);

    println!("\nCOPY 命中 {}/{} 帧（{}%），平移后残差行占比中位 {:.0}%",
        b.copy_hits, b.changed, 100 * b.copy_hits / b.changed.max(1),
        { let mut v = b.resid_ratio.clone(); v.sort_by(|a, c| a.partial_cmp(c).unwrap()); v.get(v.len() / 2).copied().unwrap_or(0.0) * 100.0 });

    println!("\n按 App：");
    let mut rows: Vec<(&String, &(usize, usize))> = b.by_app.iter().collect();
    rows.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
    for (k, v) in rows {
        println!("{:<40} {:>10.1} KB 下行  {:>10.1} KB PNG", k, v.0 as f64 / 1e3, v.1 as f64 / 1e3);
    }
    let mut h = b.heaviest.clone();
    h.sort_by(|x, y| y.0.cmp(&x.0));
    println!("\n最重的 10 帧：");
    for (bytes, name, _) in h.iter().take(10) {
        println!("{:>10.1} KB  {}", *bytes as f64 / 1e3, name);
    }
}
