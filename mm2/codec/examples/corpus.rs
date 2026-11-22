//! 用 rig.py 采的真机语料（/tmp/corpus）跑编码→解码，逐帧断言 0px，汇报字节与耗时。
//! 用法: cargo run --release -p hj-codec --example corpus -- [语料目录] [--hist N] [--level N] [--nomotion]
//! 低熵画面（颜色数 ≤ 8）会醒目告警，不当正常数据（见 CLAUDE.md）。

use std::collections::HashSet;
use std::time::Instant;

use hj_codec::{Config, Decoder, Encoder};

fn load(path: &str) -> (usize, usize, Vec<u32>) {
    let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    assert!(matches!(info.color_type, png::ColorType::Rgba), "{:?}", info.color_type);
    let px = buf[..info.buffer_size()].chunks_exact(4).map(|c| 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32).collect();
    (info.width as usize, info.height as usize, px)
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let root = a.first().filter(|s| !s.starts_with("--")).cloned().unwrap_or("/tmp/corpus".into());
    let opt = |k: &str| a.iter().position(|s| s == k).and_then(|i| a.get(i + 1)).and_then(|v| v.parse::<i32>().ok());
    let cfg = || Config { hist: opt("--hist").unwrap_or(4) as usize, zstd_level: opt("--level").unwrap_or(3), motion: !a.iter().any(|s| s == "--nomotion"), pool_bytes: if a.iter().any(|s| s == "--nopool") { 0 } else { Config::default().pool_bytes }, ..Config::default() };
    let meta = std::fs::read_to_string(format!("{root}/meta.jsonl")).unwrap();
    let mut rows: Vec<(String, u32)> = meta.lines().map(|l| {
        let v: serde_lite::V = serde_lite::parse(l);
        (v.app, v.seq)
    }).collect();
    rows.sort();
    let (mut tot_png, mut tot) = (0usize, 0usize);
    let (mut n, mut nchg, mut nref, mut ncopy, mut nlow) = (0, 0, 0, 0, 0);
    let mut times = Vec::new();
    let mut by_app: Vec<(String, usize, usize)> = Vec::new();
    let mut cur_app = String::new();
    let (mut enc, mut dec): (Option<Encoder>, Option<Decoder>) = (None, None);
    for (app, seq) in rows {
        let p = format!("{root}/{app}/{seq:04}.png");
        let (w, h, px) = load(&p);
        if app != cur_app {
            cur_app = app.clone();
            enc = Some(Encoder::new(w, h, cfg()));
            dec = Some(Decoder::new(w, h, opt("--hist").unwrap_or(4) as usize));
            by_app.push((app.clone(), 0, 0));
        }
        let mut colors: HashSet<u32> = HashSet::new();
        for &p in &px {
            colors.insert(p);
            if colors.len() > 8 {
                break;
            }
        }
        if colors.len() <= 8 {
            nlow += 1;
            println!("!!!!!! 低熵画面（{} 色）: {p} —— 多半是 App 没拉起/已退出，别当正常数据 !!!!!!", colors.len());
        }
        tot_png += std::fs::metadata(&p).unwrap().len() as usize;
        let t = Instant::now();
        let (e, _) = enc.as_mut().unwrap().encode(px.clone());
        let dt = t.elapsed();
        n += 1;
        let dec = dec.as_mut().unwrap();
        match e {
            None => dec.apply(&[]).unwrap(),
            Some(e) => {
                nchg += 1;
                nref += e.stat.frame_ref as usize;
                ncopy += (e.stat.copies > 0) as usize;
                times.push(dt.as_secs_f64() * 1e3);
                dec.apply(&e.ops).unwrap();
                tot += e.ops.len();
                by_app.last_mut().unwrap().1 += e.ops.len();
                by_app.last_mut().unwrap().2 += 1;
                assert_eq!(dec.hash(), e.hash);
            }
        }
        assert!(dec.fb() == &px[..], "{p}: 解码后与原图不同！");
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let q = |f: f64| times[((times.len() - 1) as f64 * f) as usize];
    println!("{n} 帧全部 0px 一致（其中 {nchg} 帧画面有变化，FRAME_REF {nref}，含 COPY {ncopy}，低熵 {nlow}）");
    println!("设备 PNG {:.1} MB → 本编码 {:.3} MB（{:.1}%）", tot_png as f64 / 1e6, tot as f64 / 1e6, 100.0 * tot as f64 / tot_png as f64);
    println!("编码耗时(本机，单线程，含比较/哈希/压缩) 中位 {:.1} ms  p90 {:.1}  最大 {:.1}", q(0.5), q(0.9), q(1.0));
    for (a, b, c) in by_app {
        println!("  {a:34} {c:3} 个变化帧 {:8.1} KB  平均 {:6.1} KB", b as f64 / 1e3, b as f64 / 1e3 / c.max(1) as f64);
    }
}

/// meta.jsonl 每行是 {"app":..., "seq":...,...}；不为这两个字段拉 serde_json
mod serde_lite {
    pub struct V {
        pub app: String,
        pub seq: u32,
    }
    pub fn parse(l: &str) -> V {
        let get = |k: &str| {
            let i = l.find(&format!("\"{k}\"")).unwrap() + k.len() + 2;
            let r = l[i..].trim_start_matches([':', ' ']);
            if let Some(r) = r.strip_prefix('"') { r[..r.find('"').unwrap()].to_string() } else { r[..r.find([',', '}']).unwrap()].to_string() }
        };
        V { app: get("app"), seq: get("seq").parse().unwrap() }
    }
}
