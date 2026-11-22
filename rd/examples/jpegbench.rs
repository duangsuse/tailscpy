//! rd JPEG 编码速度（任务 05 量测项）：读一张 RGBA 原始文件（w h 由参数给），各质量编 n 次取中位数，打印 ms/MP。
//! 在 B 上跑：cargo ndk -t arm64-v8a build --release -p rd --example jpegbench，推到 B 后执行。
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (path, w, h) = (&a[1], a[2].parse::<u16>().unwrap(), a[3].parse::<u16>().unwrap());
    let rgba = std::fs::read(path).unwrap();
    for q in [50u8, 70, 90] {
        let mut ts = vec![]; let mut sz = 0;
        for _ in 0..7 {
            let t = std::time::Instant::now();
            let mut out = vec![];
            jpeg_encoder::Encoder::new(&mut out, q).encode(&rgba, w, h, jpeg_encoder::ColorType::Rgba).unwrap();
            ts.push(t.elapsed().as_secs_f64() * 1e3); sz = out.len();
        }
        ts.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mp = w as f64 * h as f64 / 1e6;
        println!("{{\"q\":{q},\"medianMs\":{:.1},\"msPerMP\":{:.1},\"bytes\":{sz}}}", ts[3], ts[3] / mp);
    }
}
