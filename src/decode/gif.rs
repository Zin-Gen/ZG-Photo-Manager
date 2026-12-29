// GIF decoder: still pictures and animations (frames go to anim::Anim), local palettes, transparency, interlacing.
use super::anim::{Anim, Dispose, Frame, Src};
use super::{Image, Picture, max_pixels};

pub fn info(d: &[u8]) -> Option<(u32, u32)> {
    if d.len() < 13 || &d[0..4] != b"GIF8" {
        return None;
    }
    let (w, h) = (d[6] as u32 | (d[7] as u32) << 8, d[8] as u32 | (d[9] as u32) << 8);
    if w > 0 && h > 0 { Some((w, h)) } else { None }
}

fn parse(d: &[u8]) -> Option<Anim> {
    let (w, h) = info(d)?;
    let (w, h) = (w as usize, h as usize);
    if (w as u64 * h as u64) > max_pixels() || !super::plausible(w as u64 * h as u64, d.len() as u64, super::RATIO_LZW) {
        return None;
    }
    let mut p = 13usize;
    let mut gct: Vec<u8> = Vec::new();
    if d[10] & 0x80 != 0 {
        let n = 3 << ((d[10] & 7) + 1);
        if p + n > d.len() {
            return None;
        }
        gct = d[p..p + n].to_vec();
        p += n;
    }
    let mut frames = Vec::new();
    let (mut transp, mut disposal, mut delay) = (None, 0u8, 0u32);
    while p < d.len() {
        let b = d[p];
        p += 1;
        if b == 0x3B {
            break;
        }
        if b == 0x21 {
            if p >= d.len() {
                break;
            }
            let label = d[p];
            p += 1;
            if label == 0xF9 && p + 5 < d.len() && d[p] >= 4 {
                let fl = d[p + 1];
                disposal = (fl >> 2) & 7;
                delay = (d[p + 2] as u32 | (d[p + 3] as u32) << 8) * 10;
                transp = if fl & 1 != 0 { Some(d[p + 4]) } else { None };
            }
            while p < d.len() {
                let n = d[p] as usize;
                p += 1;
                if n == 0 {
                    break;
                }
                p += n;
            }
            continue;
        }
        if b != 0x2C || p + 9 > d.len() {
            break;
        }
        let rd = |q: usize| d[q] as usize | (d[q + 1] as usize) << 8;
        let (fx, fy, fw, fh) = (rd(p), rd(p + 2), rd(p + 4), rd(p + 6));
        let flags = d[p + 8];
        p += 9;
        let mut pal = gct.clone();
        if flags & 0x80 != 0 {
            let n = 3 << ((flags & 7) + 1);
            if p + n > d.len() {
                break;
            }
            pal = d[p..p + n].to_vec();
            p += n;
        }
        if p >= d.len() {
            break;
        }
        let min_code = d[p];
        p += 1;
        let mut data = Vec::new();
        while p < d.len() {
            let n = d[p] as usize;
            p += 1;
            if n == 0 {
                break;
            }
            let take = n.min(d.len() - p);
            data.extend_from_slice(&d[p..p + take]);
            p += take;
        }
        // a frame larger than the picture is damage (or an attack on memory): left out
        if (1..=11).contains(&min_code) && fw > 0 && fh > 0 && fw <= w && fh <= h && !pal.is_empty() && super::plausible(fw as u64 * fh as u64, data.len() as u64, super::RATIO_LZW) {
            // browsers show very short delays as 100 ms
            let delay_ms = if delay <= 10 { 100 } else { delay };
            let dispose = match disposal {
                2 => Dispose::Clear,
                3 => Dispose::Previous,
                _ => Dispose::None,
            };
            frames.push(Frame { x: fx, y: fy, w: fw, h: fh, delay_ms, dispose, blend: true, src: Src::Gif { interlaced: flags & 0x40 != 0, palette: pal, transp, min_code, data } });
        }
        transp = None;
        disposal = 0;
        delay = 0;
    }
    if frames.is_empty() {
        return None;
    }
    Anim::new(w, h, frames)
}

pub fn decode(d: &[u8]) -> Option<Picture> {
    let mut a = parse(d)?;
    let first = a.goto(0).clone();
    let n = a.frames.len();
    let mut pic = Picture::still("GIF", first);
    if n > 1 && super::anim::playable(a.w, a.h) {
        pic.detail = format!("{} frames", n);
        pic.anim = Some(a);
    }
    Some(pic)
}

/// One frame as RGBA (transparent index → alpha 0).
pub fn frame_rgba(w: usize, h: usize, interlaced: bool, pal: &[u8], transp: Option<u8>, min_code: u8, data: &[u8]) -> Option<Image> {
    let mut idx: Vec<u8> = super::zeroed(w.checked_mul(h)?)?;
    let got = lzw(data, min_code as u32, &mut idx);
    let mut order: Vec<usize> = Vec::with_capacity(h);
    if interlaced {
        for (st, sp) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
            let mut y = st;
            while y < h {
                order.push(y);
                y += sp;
            }
        }
    } else {
        order.extend(0..h);
    }
    let mut img = Image::try_new(w as u32, h as u32)?;
    for (r, &y) in order.iter().enumerate() {
        for x in 0..w {
            let k = r * w + x;
            if k >= got {
                return Some(img);
            }
            let c = idx[k];
            if Some(c) == transp || c as usize * 3 + 2 >= pal.len() {
                continue;
            }
            let o = (y * w + x) * 4;
            let pi = c as usize * 3;
            img.rgba[o..o + 4].copy_from_slice(&[pal[pi], pal[pi + 1], pal[pi + 2], 255]);
        }
    }
    Some(img)
}

/// GIF LZW; returns the number of indices written.
fn lzw(data: &[u8], min_code: u32, out: &mut [u8]) -> usize {
    let clear = 1u32 << min_code;
    let eoi = clear + 1;
    let (mut next, mut size) = (clear + 2, min_code + 1);
    let mut prefix = [0u16; 4096];
    let mut suffix = [0u8; 4096];
    let mut stack = [0u8; 4097];
    let (mut bits, mut nbits, mut bp, mut op) = (0u32, 0u32, 0usize, 0usize);
    let mut prev: i32 = -1;
    let mut first = 0u8;
    while op < out.len() {
        while nbits < size {
            if bp >= data.len() {
                return op;
            }
            bits |= (data[bp] as u32) << nbits;
            bp += 1;
            nbits += 8;
        }
        let code = bits & ((1 << size) - 1);
        bits >>= size;
        nbits -= size;
        if code == clear {
            next = clear + 2;
            size = min_code + 1;
            prev = -1;
            continue;
        }
        if code == eoi {
            break;
        }
        if prev == -1 {
            if code >= clear {
                return op;
            }
            out[op] = code as u8;
            op += 1;
            first = code as u8;
            prev = code as i32;
            continue;
        }
        let mut sp = 0usize;
        let mut cur = code;
        if code >= next {
            if code > next {
                return op;
            }
            stack[sp] = first;
            sp += 1;
            cur = prev as u32;
        }
        while cur >= clear {
            if sp >= 4096 {
                return op;
            }
            stack[sp] = suffix[cur as usize];
            sp += 1;
            cur = prefix[cur as usize] as u32;
        }
        first = cur as u8;
        stack[sp] = first;
        sp += 1;
        while sp > 0 && op < out.len() {
            sp -= 1;
            out[op] = stack[sp];
            op += 1;
        }
        if next < 4096 {
            prefix[next as usize] = prev as u16;
            suffix[next as usize] = first;
            next += 1;
            if next == (1 << size) && size < 12 {
                size += 1;
            }
        }
        prev = code as i32;
    }
    op
}
