// TGA (Truevision Targa) decoder: colour-mapped, true-colour and grey, uncompressed and RLE,
// 8/15/16/24/32 bits, both origins (bottom-up / top-down, right-to-left).
use super::{le16, Image, max_pixels};

pub fn header_ok(d: &[u8]) -> bool {
    if d.len() < 18 {
        return false;
    }
    let cmap_type = d[1];
    let it = d[2];
    let (w, h) = (le16(d, 12), le16(d, 14));
    let bpp = d[16];
    cmap_type <= 1 && matches!(it, 1 | 2 | 3 | 9 | 10 | 11) && w > 0 && h > 0 && matches!(bpp, 8 | 15 | 16 | 24 | 32)
}

pub fn decode(d: &[u8]) -> Option<Image> {
    if !header_ok(d) {
        return None;
    }
    let id_len = d[0] as usize;
    let cmap_type = d[1];
    let it = d[2];
    let cmap_first = le16(d, 3) as usize;
    let cmap_len = le16(d, 5) as usize;
    let cmap_bits = d[7] as usize;
    let (w, h) = (le16(d, 12) as usize, le16(d, 14) as usize);
    let bpp = d[16] as usize;
    let desc = d[17];
    let alpha_bits = desc & 15;
    let right_to_left = desc & 0x10 != 0;
    let top_down = desc & 0x20 != 0;
    if (w as u64 * h as u64) > max_pixels() {
        return None;
    }
    let mut p = 18 + id_len;
    // colour map
    let mut cmap: Vec<[u8; 4]> = Vec::new();
    if cmap_type == 1 {
        let eb = cmap_bits.div_ceil(8);
        for i in 0..cmap_len {
            let q = p + i * eb;
            if q + eb > d.len() {
                return None;
            }
            cmap.push(px(&d[q..q + eb], cmap_bits, true));
        }
        p += cmap_len * eb;
    }
    let base = it & 7; // 1 = mapped, 2 = true colour, 3 = grey
    let rle = it & 8 != 0;
    let pb = bpp.div_ceil(8);
    let n = w * h;
    // the file must be able to hold that many pixels (RLE packs at most 128 pixels into one packet)
    if !super::plausible(n as u64 * pb as u64, d.len().saturating_sub(p) as u64, if rle { super::RATIO_RLE } else { super::RATIO_RAW }) {
        return None;
    }
    // pixels in file order
    let mut src: Vec<u8> = super::zeroed(n * pb)?;
    if rle {
        let mut o = 0usize;
        while o < src.len() && p < d.len() {
            let c = d[p] as usize;
            p += 1;
            let cnt = (c & 127) + 1;
            if c & 128 != 0 {
                if p + pb > d.len() {
                    break;
                }
                for _ in 0..cnt {
                    if o + pb > src.len() {
                        break;
                    }
                    src[o..o + pb].copy_from_slice(&d[p..p + pb]);
                    o += pb;
                }
                p += pb;
            } else {
                let bytes = (cnt * pb).min(src.len() - o).min(d.len() - p);
                src[o..o + bytes].copy_from_slice(&d[p..p + bytes]);
                o += bytes;
                p += cnt * pb;
            }
        }
    } else {
        let avail = (d.len().saturating_sub(p)).min(src.len());
        src[..avail].copy_from_slice(&d[p..p + avail]);
    }
    // a 32-bit picture whose alpha is all zero is treated as opaque (common with old exporters)
    let use_alpha = bpp == 32 || (bpp == 16 && alpha_bits == 1);
    let mut img = Image::try_new(w as u32, h as u32)?;
    let out = &mut img.rgba;
    let mut any_alpha = false;
    for y in 0..h {
        let oy = if top_down { y } else { h - 1 - y };
        for x in 0..w {
            let ox = if right_to_left { w - 1 - x } else { x };
            let s = &src[(y * w + x) * pb..(y * w + x + 1) * pb];
            let c = match base {
                1 => {
                    let idx = if pb == 1 { s[0] as usize } else { le16(s, 0) as usize };
                    cmap.get(idx.wrapping_sub(cmap_first)).copied().unwrap_or([0, 0, 0, 255])
                }
                3 => {
                    let v = s[0];
                    [v, v, v, if pb == 2 { s[1] } else { 255 }]
                }
                _ => px(s, bpp, use_alpha),
            };
            if c[3] != 0 {
                any_alpha = true;
            }
            let o = (oy * w + ox) * 4;
            out[o..o + 4].copy_from_slice(&c);
        }
    }
    if !any_alpha {
        for q in out.chunks_exact_mut(4) {
            q[3] = 255;
        }
    }
    Some(img)
}

fn px(s: &[u8], bits: usize, alpha: bool) -> [u8; 4] {
    match bits {
        15 | 16 => {
            let v = le16(s, 0);
            let e = |c: u32| ((c << 3) | (c >> 2)) as u8;
            let a = if bits == 16 && alpha { if v & 0x8000 != 0 { 255 } else { 0 } } else { 255 };
            [e((v >> 10) & 31), e((v >> 5) & 31), e(v & 31), a]
        }
        24 => [s[2], s[1], s[0], 255],
        32 => [s[2], s[1], s[0], if alpha { s[3] } else { 255 }],
        _ => [s[0], s[0], s[0], 255],
    }
}
