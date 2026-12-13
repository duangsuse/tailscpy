//! A 端解码：把 `Tx` 的 Op 应用到画布（RGBA）。wasm 和 bench 的校验共用。
//! 每像素记一个“最后写入的层”：0 空 / 1 bg（无损）/ 2 lit（有损图片）。r 遮罩的“图/文”着色与 `Verify` 都用它。

use crate::hash::{fold, row_hash_masked, Mask};
use crate::lit;
use crate::wire::*;

pub struct Canvas { pub w: usize, pub h: usize, pub px: Vec<u8>, pub layer: Vec<u8>, pub scroll: Option<crate::scroll::ScrollView> }

/// 应用一批 Op 的结果
#[derive(Default)]
pub struct Applied {
    /// 每个写入矩形：(目标, Op 种类, 层)
    pub rects: Vec<(Dst, &'static str, u8)>,
    /// 待解码的有损图片（JPEG）：A 用 createImageBitmap 解，再 `put_rgba`
    pub images: Vec<(Dst, Vec<u8>)>,
    /// 校验失败的行段
    pub verify_fail: Vec<(u32, u32)>,
}

pub const LAYER_EMPTY: u8 = 0; pub const LAYER_BG: u8 = 1; pub const LAYER_LIT: u8 = 2;

impl Canvas {
    fn apply_scroll(&mut self, op: &Op, ap: &mut Applied) -> Result<(), String> {
        let sv = self.scroll.as_mut().ok_or("没有 Scroll 区域却收到区域 1 的 Op")?;
        match op {
            Op::Fill { dst, color } => { sv.check(dst)?; sv.fill(dst, *color); ap.rects.push((*dst, "Fill", LAYER_BG)) }
            Op::Lit { dst, enc, data, .. } => {
                sv.check(dst)?;
                let raw = lit::zstd_decode(data)?; let (w, h) = (dst.w as usize, dst.h as usize);
                let rgba = match enc { LitEnc::Palette => lit::palette_decode(&raw, w, h)?, LitEnc::Residual => lit::residual_decode(&raw, w, h)?, LitEnc::Raw => lit::raw_decode(&raw, w, h)? };
                sv.blit(dst, &rgba); ap.rects.push((*dst, op.kind(), LAYER_BG))
            }
            Op::Copy { src: Src::Canvas { region, x, y, .. }, dst } if *region == crate::scroll::REGION => { sv.check(dst)?; sv.copy(*x, *y, dst); ap.rects.push((*dst, "Copy", LAYER_BG)) }
            Op::Overlay { id, dst, ops } => {
                sv.check(dst)?;
                let mut buf = vec![0u8; (dst.w * dst.h * 4) as usize];
                for o in ops { match o {
                    Op::Fill { color, .. } => for p in buf.chunks_exact_mut(4) { p.copy_from_slice(&[color[0], color[1], color[2], 255]) },
                    Op::Lit { enc, data, .. } => { let raw = lit::zstd_decode(data)?; let (w, h) = (dst.w as usize, dst.h as usize);
                        buf = match enc { LitEnc::Palette => lit::palette_decode(&raw, w, h)?, LitEnc::Residual => lit::residual_decode(&raw, w, h)?, LitEnc::Raw => lit::raw_decode(&raw, w, h)? } }
                    other => return Err(format!("Overlay 里不支持 {}", other.kind())),
                } }
                sv.overlays.retain(|o| o.0 != *id); sv.overlays.push((*id, *dst, buf)); ap.rects.push((*dst, "Overlay", LAYER_BG))
            }
            other => return Err(format!("Scroll 区域不支持 {}", other.kind())),
        }
        Ok(())
    }

    pub fn new(w: usize, h: usize) -> Canvas { Canvas { w, h, px: vec![0; w * h * 4], layer: vec![0; w * h], scroll: None } }
    /// `Page{Replace}`：B 重置了它对 A 的认识。区域 0 整屏 Fixed；有 `Scroll` 区域就建长画布
    pub fn set_regions(&mut self, regions: &[Region]) {
        self.px.fill(0); self.layer.fill(0);
        self.scroll = regions.iter().find(|r| matches!(r.kind, RegionKind::Scroll)).map(|r| crate::scroll::ScrollView::new(r.rect));
    }
    pub fn row(&self, y: usize) -> &[u8] { &self.px[y * self.w * 4..(y + 1) * self.w * 4] }

    fn check(&self, d: &Dst) -> Result<(), String> {
        if d.region != 0 { return Err(format!("区域 {} 不是整屏画布", d.region)) }
        if d.w == 0 || d.h == 0 || (d.x + d.w) as usize > self.w || (d.y + d.h) as usize > self.h { return Err(format!("目标越界 {:?}", d)) }
        Ok(())
    }

    fn blit(&mut self, d: &Dst, rgba: &[u8], layer: u8) {
        let (x, y, w, h) = (d.x as usize, d.y as usize, d.w as usize, d.h as usize);
        for r in 0..h {
            let o = ((y + r) * self.w + x) * 4;
            self.px[o..o + w * 4].copy_from_slice(&rgba[r * w * 4..(r + 1) * w * 4]);
            let l = (y + r) * self.w + x; self.layer[l..l + w].fill(layer);
        }
    }

    /// JS 解出 JPEG 之后把像素写回画布（有损层）
    pub fn put_rgba(&mut self, d: &Dst, rgba: &[u8]) -> Result<(), String> {
        self.check(d)?;
        if rgba.len() < (d.w * d.h * 4) as usize { return Err("rgba 过短".into()) }
        self.blit(d, rgba, LAYER_LIT); Ok(())
    }

    pub fn apply(&mut self, ops: &[Op]) -> Result<Applied, String> {
        let mut ap = Applied::default();
        for op in ops { self.apply_one(op, &mut ap)? }
        Ok(ap)
    }

    fn apply_one(&mut self, op: &Op, ap: &mut Applied) -> Result<(), String> {
        // Scroll 区域（内容坐标）的 Op 交给长画布
        if let Some(d) = op.dst() { if d.region == crate::scroll::REGION { return self.apply_scroll(op, ap) } }
        match op {
            Op::OverlayDrop { id } => { if let Some(s) = self.scroll.as_mut() { s.overlays.retain(|o| o.0 != *id) } ap.rects.push((Dst { region: crate::scroll::REGION, x: 0, y: 0, w: 0, h: 0 }, "OverlayDrop", LAYER_BG)); return Ok(()) }
            Op::Commit { id } => {
                if let Some(s) = self.scroll.as_mut() { if let Some(i) = s.overlays.iter().position(|o| o.0 == *id) { let (_, d, px) = s.overlays.remove(i); s.blit(&d, &px) } }
                return Ok(())
            }
            Op::Clear { region } if *region == crate::scroll::REGION => { if let Some(s) = self.scroll.as_mut() { s.clear() } return Ok(()) }
            Op::Known { region, y_min, y_max, at_top, at_bottom, .. } if *region == crate::scroll::REGION => {
                if let Some(s) = self.scroll.as_mut() { s.known = Some((*y_min, *y_max, *at_top, *at_bottom)) } return Ok(())
            }
            _ => {}
        }
        match op {
            Op::Fill { dst, color } => {
                self.check(dst)?;
                let row: Vec<u8> = (0..dst.w).flat_map(|_| [color[0], color[1], color[2], 255]).collect();
                let full: Vec<u8> = (0..dst.h).flat_map(|_| row.iter().cloned()).collect();
                self.blit(dst, &full, LAYER_BG); ap.rects.push((*dst, "Fill", LAYER_BG));
            }
            Op::Lit { dst, enc, dict, data } => {
                self.check(dst)?;
                if dict.is_some() { return Err("M1 不支持 Lit.dict".into()) }
                let raw = lit::zstd_decode(data)?;
                let (w, h) = (dst.w as usize, dst.h as usize);
                let rgba = match enc { LitEnc::Palette => lit::palette_decode(&raw, w, h)?, LitEnc::Residual => lit::residual_decode(&raw, w, h)?, LitEnc::Raw => lit::raw_decode(&raw, w, h)? };
                self.blit(dst, &rgba, LAYER_BG); ap.rects.push((*dst, op.kind(), LAYER_BG));
            }
            Op::Image { dst, data, .. } => {
                self.check(dst)?;
                // 解码前先把层标成 lit（占位）；像素由 JS 解码后 put_rgba 写入
                for r in 0..dst.h as usize { let l = (dst.y as usize + r) * self.w + dst.x as usize; self.layer[l..l + dst.w as usize].fill(LAYER_LIT) }
                ap.images.push((*dst, data.clone())); ap.rects.push((*dst, "Image", LAYER_LIT));
            }
            Op::Verify { y0, y1, fold: want, .. } => {
                let mask = Mask::full(self.w as u32);
                let hs: Vec<u64> = (*y0 as usize..(*y1 as usize).min(self.h)).map(|y| row_hash_masked(self.row(y), &mask)).collect();
                if fold(&hs) != *want { ap.verify_fail.push((*y0, *y1)) }
            }
            // 画布内搬移（整屏位移补偿 / 跟随模式的滚动）：源与目标可重叠，按 memmove 语义
            Op::Copy { src: Src::Canvas { region, x, y, .. }, dst } => {
                self.check(dst)?;
                let s = Dst { region: *region, x: *x, y: *y, w: dst.w, h: dst.h }; self.check(&s)?;
                let (w, sx, sy, dx, dy) = (dst.w as usize, *x as usize, *y as usize, dst.x as usize, dst.y as usize);
                let rows: Box<dyn Iterator<Item = usize>> = if dy > sy { Box::new((0..dst.h as usize).rev()) } else { Box::new(0..dst.h as usize) };
                for r in rows {
                    let so = ((sy + r) * self.w + sx) * 4; let d = ((dy + r) * self.w + dx) * 4;
                    self.px.copy_within(so..so + w * 4, d);
                    let (sl, dl) = ((sy + r) * self.w + sx, (dy + r) * self.w + dx);
                    self.layer.copy_within(sl..sl + w, dl);
                }
                ap.rects.push((*dst, "Copy", LAYER_BG));
            }
            Op::Clear { .. } => { self.px.fill(0); self.layer.fill(0) }
            // 还不产生，也不支持：遇到就报错，让 A 走 Resync
            other => return Err(format!("M1 不支持 {}", other.kind())),
        }
        Ok(())
    }
}
