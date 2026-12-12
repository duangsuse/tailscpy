//! 语料重放评测（goal-v2 S0）。
//!   hj-bench [--clock trace|<ms>] [--twice] [--out <目录>] [--app-preset on|off] <trace 目录或其父目录>…
//! trace 目录 = 含 manifest.json 的录制目录（host 的 `POST /rec/start` 写出，格式见 host/src/rec.rs）。
//! 时钟：`trace`（默认）用录制的时间戳喂 `set_time`；`<ms>` 是固定步长的模拟时钟（对照旧基线用）。
//! 输出：`report.md` / `report.json`（**无墙钟**，同输入两次逐字节相同）+ `timing.json`（编码墙钟耗时，不参与确定性）。
//! 退出码：有任何 0px 失败 → 1；`--twice` 且两次流哈希不同 → 2。

mod trace;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Instant;

use hj_codec::{Config, Decoder, Encoder, msg};
use trace::Trace;

/// 与 host 同源的分 App 预设（S1 之后移到 session crate，两处共用）。
const PRESETS: &[(&str, &[(&str, f64)])] = &[
    ("com.google.android.calendar", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.sirma.mobile.bible.android", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.aefyr.sai", &[("zstd_level", 1.0), ("pool_mb", 32.0)]),
    ("com.android.settings", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("org.qpython.qpy", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.absinthe.libchecker", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("de.szalkowski.activitylauncher", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.azefsw.audioconnect", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.and96.aggregator_news", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
    ("com.miui.calculator", &[("zstd_level", 5.0), ("pool_mb", 64.0)]),
];

#[derive(Default, Clone)]
struct Res {
    name: String,
    pkg: String,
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

fn run(tr: &Trace, clock: Option<u64>, presets: bool) -> Res {
    let pkg = tr.manifest["meta"]["pkg"].as_str().unwrap_or("").to_string();
    let mut r = Res { name: tr.name.clone(), pkg: pkg.clone(), w: tr.w, h: tr.h, hash: 0xcbf29ce484222325, ..Default::default() };
    let mut enc = Encoder::new(tr.w, tr.h, Config { hist: 4, zstd_level: 3, xform: true, ..Default::default() });
    if presets {
        if let Some((_, kv)) = PRESETS.iter().find(|(p, _)| *p == pkg) {
            for (k, v) in *kv { enc.set_param(k, *v); }
        }
    }
    let mut dec = Decoder::new(tr.w, tr.h, 4);
    let (mut fid, mut first) = (0u32, true);
    let mut rep = trace::Replay::new(tr);
    let mut spare: Vec<u32> = Vec::new();
    let mut i = 0u64;
    while let Some((_seq, t)) = rep.advance().expect("trace 读取失败") {
        r.frames += 1;
        let px = rep.cur_px();
        enc.set_time(clock.map_or(t as u64, |c| i * c));
        enc.set_depth(1, 1);
        i += 1;
        let t0 = Instant::now();
        let (e, rec) = enc.encode(px.clone());
        let dt = t0.elapsed();
        spare = rec.unwrap_or(spare);
        // 与 host 一致：第一条有内容的帧带 RESET；None 不消耗“首帧”
        let flags = if first && e.is_some() { msg::RESET } else { 0 };
        first &= e.is_none();
        if let Some(e) = e {
            r.changed += 1;
            fid += 1;
            let m = msg::frame(fid, flags, e.epoch, e.origin, &e.ops);
            r.bytes += m.len() as u64;
            r.sizes.push(m.len() as u32);
            r.frame_ref += e.stat.frame_ref as usize;
            r.copy_frames += (e.stat.copies > 0) as usize;
            r.copy_rows += e.stat.rows_dirty as u64 - e.stat.rows_resid as u64;
            r.pool_rows += e.stat.pool_rows as u64;
            r.canvas_rows += e.stat.canvas_rows as u64;
            r.resid_rows += e.stat.rows_resid as u64;
            r.reset_frames += (flags & msg::RESET != 0) as usize;
            fnv(&mut r.hash, &m);
            r.enc_ms.push(dt.as_secs_f64() * 1e3);
            if flags & msg::RESET != 0 { dec.reset(); }
            if dec.apply_at(e.epoch, e.origin, &e.ops).is_err() || dec.hash() != e.hash { r.fails += 1; }
        }
        if dec.fb() != &px[..] { r.fails += 1; }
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
    let mut opt = |k: &str| a.iter().position(|s| s == k).map(|i| { let v = a.remove(i + 1); a.remove(i); v });
    let clock = match opt("--clock").as_deref() { None | Some("trace") => None, Some(v) => Some(v.parse::<u64>().expect("--clock trace|<ms>")) };
    let out = opt("--out");
    let presets = opt("--app-preset").as_deref() != Some("off");
    let mut dirs = Vec::new();
    for p in &a { collect(std::path::Path::new(p), &mut dirs); }
    if dirs.is_empty() { eprintln!("用法: hj-bench [--clock trace|<ms>] [--twice] [--out 目录] <trace 目录…>"); std::process::exit(64); }
    let mut results = Vec::new();
    let mut nondet = 0;
    let mut timing = String::from("{\n");
    for d in &dirs {
        let tr = Trace::load(d).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&tr, clock, presets);
        if twice && run(&tr, clock, presets).hash != r.hash { nondet += 1; eprintln!("!! 非确定: {}", r.name); }
        let mut t = r.enc_ms.clone();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |f: f64| t.get(((t.len().max(1) - 1) as f64 * f) as usize).copied().unwrap_or(0.0);
        let _ = writeln!(timing, "  {:?}: {{\"enc_ms_p50\":{:.2},\"enc_ms_p90\":{:.2},\"enc_ms_max\":{:.2}}},", r.name, q(0.5), q(0.9), q(1.0));
        eprintln!("{:48} {:4} 帧 {:8.1} KB  失败 {}", r.name, r.frames, r.bytes as f64 / 1e3, r.fails);
        results.push((r, (q(0.5), q(0.9), q(1.0))));
    }
    timing.push_str("  \"_\": 0\n}\n");
    // ---- 报表（无墙钟）
    let mut md = String::new();
    let ck = clock.map_or("trace（录制时间戳）".to_string(), |c| format!("固定 {c} ms/帧"));
    let _ = writeln!(md, "# hj-bench 报表\n\n时钟：{ck}　分 App 预设：{}\n", if presets { "开" } else { "关" });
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
    print!("{md}");
    if tot.fails > 0 { std::process::exit(1); }
    if nondet > 0 { std::process::exit(2); }
}
