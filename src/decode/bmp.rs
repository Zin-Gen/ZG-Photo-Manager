// BMP decoder: 1/4/8/16/24/32 bpp, RLE4/RLE8, bit fields, OS/2 and Windows headers, top-down and bottom-up.
use super::{le16, le32, Image, max_pixels};

struct Hdr {
    w: u32,
    h: u32,
    top_down: bool,
    bpp: u32,
    comp: u32,
    hdr: usize,
    colors: u32,
}

fn header(d: &[u8]) -> Option<Hdr> {
    if d.len() < 26 || &d[0..2] != b"BM" {
        return None;
    }
    let hdr = le32(d, 14) as usize;
    let (w, h, bpp, comp, colors, top_down);
    if hdr == 12 {
        w = le16(d, 18) as i64;
        h = le16(d, 20) as i64;
        bpp = le16(d, 24);
        comp = 0;
        colors = 0;
        top_down = false;
    } else if hdr >= 40 && d.len() >= 54 {
        w = le32(d, 18) as i32 as i64;
        let hh = le32(d, 22) as i32 as i64;
        bpp = le16(d, 28);
        comp = le32(d, 30);
        colors = le32(d, 46);
        top_down = hh < 0;
        h = hh.abs();
    } else {
        return None;
    }
    if w <= 0 || h <= 0 || w >= 1_000_000 || h >= 1_000_000 {
        return None;
    }
    Some(Hdr { w: w as u32, h: h as u32, top_down, bpp, comp, hdr, colors })
}

fn shift_of(m: u32) -> u32 {
    if m == 0 { 0 } else { m.trailing_zeros() }
}
fn scale(px: u32, mask: u32, shift: u32) -> u8 {
    if mask == 0 {
        return 255;
    }
    let max = mask >> shift;
    ((((px & mask) >> shift) as u64 * 255 + max as u64 / 2) / max as u64) as u8
}

pub fn decode(d: &[u8]) -> Option<Image> {
    let hd = header(d)?;
    let (w, h, bpp, comp) = (hd.w as usize, hd.h as usize, hd.bpp, hd.comp);
    if (w as u64 * h as u64) > max_pixels() {
        return None;
    }
    let dib = 14usize;
    let data_off = le32(d, 10) as usize;
    let mut pal_start = dib + hd.hdr;
    let (mut mr, mut mg, mut mb, mut ma) = (0u32, 0u32, 0u32, 0u32);
    let mut use_masks = false;
    if comp == 3 || comp == 6 {
        let mp = if hd.hdr >= 52 { dib + 40 } else { pal_start };
        if mp + 12 > d.len() {
            return None;
        }
        mr = le32(d, mp);
        mg = le32(d, mp + 4);
        mb = le32(d, mp + 8);
        if (hd.hdr >= 56 || comp == 6) && mp + 16 <= d.len() {
            ma = le32(d, mp + 12);
        }
        if hd.hdr == 40 {
            pal_start += if comp == 6 { 16 } else { 12 };
        }
        use_masks = true;
    } else if hd.hdr >= 108 && comp == 0 && (bpp == 16 || bpp == 32) && d.len() >= dib + 56 {
        mr = le32(d, dib + 40);
        mg = le32(d, dib + 44);
        mb = le32(d, dib + 48);
        ma = le32(d, dib + 52);
        use_masks = mr != 0 || mg != 0 || mb != 0;
    }
    if !use_masks && bpp == 16 {
        mr = 0x7C00;
        mg = 0x03E0;
        mb = 0x001F;
        ma = 0;
    }
    if !use_masks && bpp == 32 {
        mr = 0x00FF0000;
        mg = 0x0000FF00;
        mb = 0x000000FF;
        ma = 0xFF000000;
    }
    let (rs, gs, bs, as_) = (shift_of(mr), shift_of(mg), shift_of(mb), shift_of(ma));
    let mut pal = vec![0u32; 256];
    if bpp <= 8 {
        let n = if hd.colors > 0 && hd.colors <= 1 << bpp { hd.colors } else { 1 << bpp } as usize;
        let es = if hd.hdr == 12 { 3 } else { 4 };
        for (i, pe) in pal.iter_mut().enumerate().take(n) {
            let p = pal_start + i * es;
            if p + 3 > d.len() {
                break;
            }
            *pe = (d[p + 2] as u32) << 16 | (d[p + 1] as u32) << 8 | d[p] as u32;
        }
    }
    if data_off == 0 || data_off >= d.len() {
        return None;
    }
    // RLE (compression 1 and 2) packs runs; everything else stores the pixels
    let stored = (w as u64 * h as u64) * (bpp as u64).max(1) / 8;
    if !super::plausible(stored, (d.len() - data_off) as u64, if comp == 1 || comp == 2 { super::RATIO_RLE } else { super::RATIO_RAW }) {
        return None;
    }
    let mut img = Image::try_new(w as u32, h as u32)?;
    let out = &mut img.rgba;
    let put = |out: &mut Vec<u8>, x: usize, y: usize, rgb: u32| {
        if x < w && y < h {
            let oy = if hd.top_down { y } else { h - 1 - y };
            let o = (oy * w + x) * 4;
            out[o] = (rgb >> 16) as u8;
            out[o + 1] = (rgb >> 8) as u8;
            out[o + 2] = rgb as u8;
            out[o + 3] = 255;
        }
    };
    if comp == 1 || comp == 2 {
        if bpp != if comp == 1 { 8 } else { 4 } {
            return None;
        }
        // RLE: pixels not written stay transparent
        let (mut x, mut y, mut p) = (0usize, 0usize, data_off);
        while p + 1 < d.len() && y < h {
            let n = d[p] as usize;
            let c = d[p + 1] as usize;
            p += 2;
            if n > 0 {
                for i in 0..n {
                    let idx = if comp == 1 { c } else if i & 1 == 0 { c >> 4 } else { c & 15 };
                    put(out, x, y, pal[idx]);
                    x += 1;
                }
            } else if c == 0 {
                x = 0;
                y += 1;
            } else if c == 1 {
                break;
            } else if c == 2 {
                if p + 1 >= d.len() {
                    break;
                }
                x += d[p] as usize;
                y += d[p + 1] as usize;
                p += 2;
            } else {
                let bytes = if comp == 1 { c } else { (c + 1) / 2 };
                if p + bytes > d.len() {
                    break;
                }
                for i in 0..c {
                    let idx = if comp == 1 { d[p + i] as usize } else if i & 1 == 0 { (d[p + i / 2] >> 4) as usize } else { (d[p + i / 2] & 15) as usize };
                    put(out, x, y, pal[idx]);
                    x += 1;
                }
                p += bytes + (bytes & 1);
            }
        }
        return Some(img);
    }
    if comp != 0 && comp != 3 && comp != 6 {
        return None;
    }
    if ![1, 4, 8, 16, 24, 32].contains(&bpp) {
        return None;
    }
    let stride = (w * bpp as usize).div_ceil(32) * 4;
    let mut any_alpha = false;
    for y in 0..h {
        let ro = data_off + stride * y;
        if ro + (w * bpp as usize).div_ceil(8) > d.len() {
            break;
        }
        let oy = if hd.top_down { y } else { h - 1 - y };
        for x in 0..w {
            let (r, g, b, mut a) = match bpp {
                1 | 4 | 8 => {
                    let idx = match bpp {
                        1 => (d[ro + (x >> 3)] >> (7 - (x & 7))) & 1,
                        4 => (d[ro + (x >> 1)] >> if x & 1 == 0 { 4 } else { 0 }) & 15,
                        _ => d[ro + x],
                    };
                    let rgb = pal[idx as usize];
                    ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255u8)
                }
                24 => (d[ro + 3 * x + 2], d[ro + 3 * x + 1], d[ro + 3 * x], 255),
                _ => {
                    let px = if bpp == 16 { le16(d, ro + 2 * x) } else { le32(d, ro + 4 * x) };
                    (scale(px, mr, rs), scale(px, mg, gs), scale(px, mb, bs), 255)
                }
            };
            if (bpp == 16 || bpp == 32) && ma != 0 {
                let px = if bpp == 16 { le16(d, ro + 2 * x) } else { le32(d, ro + 4 * x) };
                a = scale(px, ma, as_);
                if a != 0 {
                    any_alpha = true;
                }
            }
            let o = (oy * w + x) * 4;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
            out[o + 3] = a;
        }
    }
    // an alpha mask whose every value is 0 means "no alpha"
    if ma != 0 && !any_alpha {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some(img)
}
