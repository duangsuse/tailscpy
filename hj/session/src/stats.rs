//! 服务端统计：最近的帧记录 + 汇总，`GET /stats` 以 JSON 输出（e2e 脚本读它）。

use hjvc::FrameStat;

/// 一次输入 → 它引起的第一帧发出，各环节耗时（µs）。B 上同一时钟，不含 A 端：网络往返、A 端解码上屏另见 decode_ms 与 e2e 的页面测量。
#[derive(Clone, Copy, Default)]
pub struct Chain {
    /// B 收到输入包 → Kotlin 取走命令。
    pub drain: u32,
    /// → 第一个事件注入完。
    pub inject: u32,
    /// → ImageReader 回调：App 响应 + 合成 + 虚拟屏出图。
    pub render: u32,
    /// 回调 → submit 入口（acquireLatestImage + JNI）。
    pub acq: u32,
    /// submit 内：去行跨距 + 置 alpha。
    pub copy: u32,
    /// → 编码线程开始编码（帧率上限睡眠 + 背压 + 唤醒）。
    pub queue: u32,
    pub enc: u32,
    pub send: u32,
    pub total: u32,
}

pub struct FrameRec {
    pub fid: u32,
    /// 发出时刻，自服务器启动（µs）。
    pub t_us: u64,
    pub bytes: u32,
    pub enc_us: u32,
    pub send_us: u32,
    /// 从 Kotlin 交来像素到这一帧写完的时间。
    pub cap_to_sent_us: u32,
    pub acq_us: u32,
    pub copy_us: u32,
    pub queue_us: u32,
    /// cmp 基线：Kotlin 采集序号（相邻两帧序号差 − 1 = 中间被槽覆盖、没编码的采集帧数）/ ImageReader 回调时刻 / 开始编码时刻（B 的 Marks 时钟，µs；非抓屏帧为 0）。
    pub seq: u64,
    pub cb_us: u64,
    pub enc_start_us: u64,
    /// 这一帧是某次输入之后的第一个新帧时才有。
    pub chain: Option<Chain>,
    pub st: FrameStat,
}

#[derive(Default)]
pub struct Stats {
    pub pkg: String,
    size: (u16, u16),
    fps: u32,
    frames: Vec<FrameRec>,
    pub n_frames: u64,
    pub bytes: u64,
    n_ref: u64,
    n_copy: u64,
    decode_us: Vec<u32>,
    pub inputs: u64,
    pub verify_ok: u64,
    pub verify_bad: u64,
    pub verify_lost: u64,
    /// 诊断：抓屏槽里被新帧覆盖、没编码就丢掉的帧数；背压等待总时长（µs）；Kotlin 交来的帧数。
    pub slot_skip: u64,
    pub bp_wait_us: u64,
    pub cap_frames: u64,
    bad_fids: Vec<u32>,
    pub report: Option<String>,
    /// B 查到的 Activity 栈深度与栈顶（0 = 还没查到）。
    pub stack: (u32, String),
    /// 精灵池现状（条带数, 字节），B 端镜像；A 端同样大小。
    pub pool: hjvc::PoolInfo,
    /// 页面上传的 canvas PNG（调试）。
    pub shot: Option<Vec<u8>>,
}

const KEEP: usize = 4000;

fn pct(v: &[u32], q: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[((s.len() - 1) as f64 * q) as usize]
}

fn dist(name: &str, v: &[u32], scale: f64) -> String {
    let f = |q| pct(v, q) as f64 / scale;
    format!("\"{name}\":{{\"n\":{},\"p50\":{:.2},\"p90\":{:.2},\"max\":{:.2}}}", v.len(), f(0.5), f(0.9), f(1.0))
}

impl Stats {
    pub fn new_session(&mut self, w: u16, h: u16, fps: u32, pkg: &str) {
        // 截图是诊断用的：换会话（换 App）时别清掉，否则 e2e 事后取不到
        let shot = self.shot.take();
        *self = Stats { pkg: pkg.into(), size: (w, h), fps, ..Default::default() };
        self.shot = shot;
    }

    pub fn frame(&mut self, r: FrameRec) {
        self.n_frames += 1;
        self.bytes += r.bytes as u64;
        self.n_ref += r.st.frame_ref as u64;
        self.n_copy += (r.st.copies > 0) as u64;
        if self.frames.len() >= KEEP {
            self.frames.remove(0);
        }
        self.frames.push(r);
    }

    pub fn shown(&mut self, decode_us: u32) {
        if self.decode_us.len() >= KEEP {
            self.decode_us.remove(0);
        }
        self.decode_us.push(decode_us);
    }

    pub fn verify(&mut self, fid: u32, ok: bool) {
        if ok {
            self.verify_ok += 1;
        } else {
            self.verify_bad += 1;
            self.bad_fids.push(fid);
        }
    }

    /// 全部保留的帧（≤KEEP）的明细，消融与 fling 分析用：[fid, t_us, bytes, enc_us, copies, shift, lits, lit_px, fills, ref, rows_dirty, rows_resid]。
    pub fn frames_json(&self) -> String {
        let rows: Vec<String> = self
            .frames
            .iter()
            .map(|f| {
                let s = &f.st;
                format!("[{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}]", f.fid, f.t_us, f.bytes, f.enc_us, s.copies, s.shift, s.lits, s.lit_px, s.fills, s.frame_ref as u8, s.rows_dirty, s.rows_resid, s.bytes[0], s.bytes[1], s.bytes[2], s.bytes[3], s.bytes[4], s.bytes[5], s.pool_rows, s.canvas_rows, s.shifts, s.cv_none, s.cv_diff, s.cv_short, s.lit_edge_px, s.lit_edge_bytes, s.edge_copy_rows, f.seq, f.cb_us, f.enc_start_us, f.send_us, f.cap_to_sent_us, f.acq_us, f.copy_us, f.queue_us, s.us_diff, s.us_motion, s.us_find, s.probe.us_pool, s.probe.us_edge, s.probe.us_block, s.us_resid, s.probe.us_rects, s.probe.us_lossy, s.probe.us_zstd, s.probe.us_jpeg, s.probe.us_retain, s.us_mirror, s.us_guard, s.probe.cell_tables, s.probe.guard_bytes, s.probe.us_apply)
            })
            .collect();
        format!("{{\"cols\":[\"fid\",\"t_us\",\"bytes\",\"enc_us\",\"copies\",\"shift\",\"lits\",\"lit_px\",\"fills\",\"ref\",\"rows_dirty\",\"rows_resid\",\"b_hist\",\"b_copy\",\"b_fill\",\"b_lit_ui\",\"b_lit_img\",\"b_pool\",\"pool_rows\",\"canvas_rows\",\"shifts\",\"cv_none\",\"cv_diff\",\"cv_short\",\"lit_edge_px\",\"lit_edge_bytes\",\"edge_copy_rows\",\"seq\",\"cb_us\",\"enc_start_us\",\"send_us\",\"cap_to_sent_us\",\"acq_us\",\"copy_us\",\"queue_us\",\"us_diff\",\"us_motion\",\"us_find\",\"us_pool\",\"us_edge\",\"us_block\",\"us_resid\",\"us_rects\",\"us_lossy\",\"us_zstd\",\"us_jpeg\",\"us_retain\",\"us_mirror\",\"us_guard\",\"cell_tables\",\"guard_bytes\",\"us_apply\"],\"rows\":[{}]}}", rows.join(","))
    }

    pub fn json(&self) -> String {
        let col = |f: fn(&FrameRec) -> u32| -> Vec<u32> { self.frames.iter().map(f).collect() };
        let ch = |f: fn(&Chain) -> u32| -> Vec<u32> { self.frames.iter().filter_map(|r| r.chain.as_ref().map(f)).collect() };
        let last: Vec<String> = self
            .frames
            .iter()
            .rev()
            .take(12)
            .map(|f| format!("{{\"fid\":{},\"bytes\":{},\"enc_us\":{},\"copies\":{},\"shift\":{},\"lits\":{},\"fills\":{},\"ref\":{},\"rows\":{}}}", f.fid, f.bytes, f.enc_us, f.st.copies, f.st.shift, f.st.lits, f.st.fills, f.st.frame_ref, f.st.rows_dirty))
            .collect();
        format!(
            "{{\"pkg\":{:?},\"w\":{},\"h\":{},\"fps\":{},\"frames\":{},\"bytes\":{},\"ref\":{},\"copy\":{},\"inputs\":{},\"verify_ok\":{},\"verify_bad\":{},\"verify_lost\":{},\"slot_skip\":{},\"bp_wait_ms\":{},\"cap_frames\":{},\"pool_strips\":{},\"pool_bytes\":{},\"pool_limit\":{},\"canvas_spans\":{},\"canvas_extent\":{},\"canvas_origin\":{},\"stack_depth\":{},\"stack_top\":{:?},\"bad_fids\":{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},\"last\":[{}],\"report\":{}}}",
            self.pkg,
            self.size.0,
            self.size.1,
            self.fps,
            self.n_frames,
            self.bytes,
            self.n_ref,
            self.n_copy,
            self.inputs,
            self.verify_ok,
            self.verify_bad,
            self.verify_lost,
            self.slot_skip,
            self.bp_wait_us / 1000,
            self.cap_frames,
            self.pool.strips,
            self.pool.bytes,
            self.pool.limit,
            self.pool.spans,
            self.pool.extent,
            self.pool.origin,
            self.stack.0,
            self.stack.1,
            self.bad_fids,
            dist("frame_bytes", &col(|f| f.bytes), 1.0),
            dist("enc_ms", &col(|f| f.enc_us), 1000.0),
            dist("send_ms", &col(|f| f.send_us), 1000.0),
            dist("cap_to_sent_ms", &col(|f| f.cap_to_sent_us), 1000.0),
            dist("acq_ms", &col(|f| f.acq_us), 1000.0),
            dist("copy_ms", &col(|f| f.copy_us), 1000.0),
            dist("queue_ms", &col(|f| f.queue_us), 1000.0),
            dist("enc_diff_ms", &col(|f| f.st.us_diff), 1000.0),
            dist("enc_motion_ms", &col(|f| f.st.us_motion), 1000.0),
            dist("enc_find_ms", &col(|f| f.st.us_find), 1000.0),
            dist("enc_resid_ms", &col(|f| f.st.us_resid), 1000.0),
            dist("enc_other_ms", &col(|f| f.enc_us.saturating_sub(f.st.us_diff + f.st.us_motion + f.st.us_resid)), 1000.0),
            dist("input_to_sent_ms", &ch(|c| c.total), 1000.0),
            dist("in_drain_ms", &ch(|c| c.drain), 1000.0),
            dist("in_inject_ms", &ch(|c| c.inject), 1000.0),
            dist("in_render_ms", &ch(|c| c.render), 1000.0),
            dist("in_acq_ms", &ch(|c| c.acq), 1000.0),
            dist("in_copy_ms", &ch(|c| c.copy), 1000.0),
            dist("in_queue_ms", &ch(|c| c.queue), 1000.0),
            dist("in_enc_ms", &ch(|c| c.enc), 1000.0),
            dist("in_send_ms", &ch(|c| c.send), 1000.0),
            dist("decode_ms", &self.decode_us, 1000.0),
            last.join(","),
            self.report.as_deref().unwrap_or("null"),
        )
    }
}
