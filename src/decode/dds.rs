// DDS (DirectDraw Surface) decoder: BC1–BC5 and BC7 block compression, common uncompressed formats
// (legacy bit masks and DX10 formats), all mipmap levels. Cubemaps / arrays / volumes show their first face.
use super::bc7tab::{P2, P3};
use super::{le16, le32, Image, Picture, max_pixels};

#[derive(Clone, Copy, PartialEq)]
enum Fmt {
    Bc1,
    Bc2,
    Bc3,
    Bc4(bool), // signed
    Bc5(bool),
    Bc7,
    Rgba8,
    Bgra8,
    Bgrx8,
    R8,
    Rg8,
    B565,
    B5551,
    Bgra4,
    Rgb10a2,
    Masks { bits: u32, r: u32, g: u32, b: u32, a: u32, lum: bool },
}

impl Fmt {
    fn name(self) -> String {
        match self {
            Fmt::Bc1 => "BC1".into(),
            Fmt::Bc2 => "BC2".into(),
            Fmt::Bc3 => "BC3".into(),
            Fmt::Bc4(s) => if s { "BC4 signed".into() } else { "BC4".into() },
            Fmt::Bc5(s) => if s { "BC5 signed".into() } else { "BC5".into() },
            Fmt::Bc7 => "BC7".into(),
            Fmt::Rgba8 => "RGBA8".into(),
            Fmt::Bgra8 => "BGRA8".into(),
            Fmt::Bgrx8 => "BGRX8".into(),
            Fmt::R8 => "R8".into(),
            Fmt::Rg8 => "RG8".into(),
            Fmt::B565 => "B5G6R5".into(),
            Fmt::B5551 => "B5G5R5A1".into(),
            Fmt::Bgra4 => "B4G4R4A4".into(),
            Fmt::Rgb10a2 => "R10G10B10A2".into(),
            Fmt::Masks { bits, lum, .. } => if lum { format!("L{}", bits) } else { format!("RGB{}", bits) },
        }
    }
    fn block_bytes(self) -> Option<usize> {
        match self {
            Fmt::Bc1 | Fmt::Bc4(_) => Some(8),
            Fmt::Bc2 | Fmt::Bc3 | Fmt::Bc5(_) | Fmt::Bc7 => Some(16),
            _ => None,
        }
    }
    fn pixel_bytes(self) -> usize {
        match self {
            Fmt::R8 => 1,
            Fmt::Rg8 | Fmt::B565 | Fmt::B5551 | Fmt::Bgra4 => 2,
            Fmt::Masks { bits, .. } => bits.div_ceil(8) as usize,
            _ => 4,
        }
    }
    fn level_size(self, w: usize, h: usize) -> usize {
        match self.block_bytes() {
            Some(b) => w.div_ceil(4).max(1) * h.div_ceil(4).max(1) * b,
            None => w * h * self.pixel_bytes(),
        }
    }
}

pub fn decode(d: &[u8]) -> Option<Picture> {
    if d.len() < 128 || &d[0..4] != b"DDS " || le32(d, 4) != 124 {
        return None;
    }
    let flags = le32(d, 8);
    let h = le32(d, 12) as usize;
    let w = le32(d, 16) as usize;
    let depth = le32(d, 24).max(1);
    let mip_count = if flags & 0x20000 != 0 { le32(d, 28).max(1) as usize } else { 1 };
    let pf_flags = le32(d, 80);
    let fourcc = &d[84..88];
    let caps2 = le32(d, 112);
    if w == 0 || h == 0 || (w as u64 * h as u64) > max_pixels() {
        return None;
    }
    let mut off = 128usize;
    let mut extra = String::new();
    let fmt = if pf_flags & 4 != 0 {
        match fourcc {
            b"DXT1" => Fmt::Bc1,
            b"DXT2" | b"DXT3" => Fmt::Bc2,
            b"DXT4" | b"DXT5" => Fmt::Bc3,
            b"ATI1" | b"BC4U" => Fmt::Bc4(false),
            b"BC4S" => Fmt::Bc4(true),
            b"ATI2" | b"BC5U" => Fmt::Bc5(false),
            b"BC5S" => Fmt::Bc5(true),
            b"DX10" => {
                if d.len() < 148 {
                    return None;
                }
                off = 148;
                let dxgi = le32(d, 128);
                let array = le32(d, 140);
                if le32(d, 136) & 4 != 0 {
                    extra = " · cubemap".into();
                } else if array > 1 {
                    extra = format!(" · array of {}", array);
                }
                match dxgi {
                    70..=72 => Fmt::Bc1,
                    73..=75 => Fmt::Bc2,
                    76..=78 => Fmt::Bc3,
                    79 | 80 => Fmt::Bc4(false),
                    81 => Fmt::Bc4(true),
                    82 | 83 => Fmt::Bc5(false),
                    84 => Fmt::Bc5(true),
                    97..=99 => Fmt::Bc7,
                    27..=29 => Fmt::Rgba8,
                    87 | 90 | 91 => Fmt::Bgra8,
                    88 | 92 | 93 => Fmt::Bgrx8,
                    60 | 61 => Fmt::R8,
                    48 | 49 => Fmt::Rg8,
                    85 => Fmt::B565,
                    86 => Fmt::B5551,
                    115 => Fmt::Bgra4,
                    23 | 24 => Fmt::Rgb10a2,
                    _ => return None, // BC6H (HDR), float and other formats are not supported yet
                }
            }
            _ => return None,
        }
    } else {
        let bits = le32(d, 88);
        let (r, g, b, a) = (le32(d, 92), le32(d, 96), le32(d, 100), if pf_flags & 3 != 0 { le32(d, 104) } else { 0 });
        let lum = pf_flags & 0x20000 != 0;
        if !(8..=32).contains(&bits) || bits % 8 != 0 {
            return None;
        }
        Fmt::Masks { bits, r, g, b, a, lum }
    };
    if caps2 & 0x200 != 0 {
        extra = " · cubemap".into();
    }
    // DXT2 and DXT4 store colours already multiplied by alpha
    let premul = pf_flags & 4 != 0 && (fourcc == b"DXT2" || fourcc == b"DXT4");
    if premul {
        extra += " · premultiplied";
    }
    let levels = if depth > 1 { 1 } else { mip_count.min(16) };
    let mut imgs = Vec::new();
    let (mut lw, mut lh) = (w, h);
    for _ in 0..levels {
        let size = fmt.level_size(lw, lh);
        if off + size > d.len() {
            break;
        }
        let mut img = decode_level(&d[off..off + size], fmt, lw, lh);
        if premul {
            for p in img.rgba.chunks_exact_mut(4) {
                let a = p[3] as u32;
                if a > 0 && a < 255 {
                    for c in &mut p[..3] {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        }
        imgs.push(img);
        off += size;
        if lw == 1 && lh == 1 {
            break;
        }
        lw = (lw / 2).max(1);
        lh = (lh / 2).max(1);
    }
    if imgs.is_empty() {
        return None;
    }
    let n = imgs.len();
    let mut it = imgs.into_iter();
    let first = it.next()?;
    let mut pic = Picture::still("DDS", first);
    pic.mips = it.collect();
    pic.detail = format!("{}{}{}", fmt.name(), if n > 1 { format!(" · {} mips", n) } else { String::new() }, extra);
    Some(pic)
}

fn decode_level(s: &[u8], fmt: Fmt, w: usize, h: usize) -> Image {
    let mut img = Image::new(w as u32, h as u32);
    let out = &mut img.rgba;
    if let Some(bb) = fmt.block_bytes() {
        let bw = w.div_ceil(4).max(1);
        let bh = h.div_ceil(4).max(1);
        let mut blk = [0u8; 64];
        for by in 0..bh {
            for bx in 0..bw {
                let b = &s[(by * bw + bx) * bb..(by * bw + bx + 1) * bb];
                match fmt {
                    Fmt::Bc1 => color_block(b, &mut blk, true),
                    Fmt::Bc2 => {
                        color_block(&b[8..], &mut blk, false);
                        for i in 0..16 {
                            let v = (b[i / 2] >> ((i & 1) * 4)) & 15;
                            blk[i * 4 + 3] = v * 17;
                        }
                    }
                    Fmt::Bc3 => {
                        color_block(&b[8..], &mut blk, false);
                        let mut a = [0u8; 16];
                        bc4_block(b, &mut a, false);
                        for i in 0..16 {
                            blk[i * 4 + 3] = a[i];
                        }
                    }
                    Fmt::Bc4(sg) => {
                        let mut a = [0u8; 16];
                        bc4_block(b, &mut a, sg);
                        for i in 0..16 {
                            blk[i * 4..i * 4 + 4].copy_from_slice(&[a[i], a[i], a[i], 255]);
                        }
                    }
                    Fmt::Bc5(sg) => {
                        let (mut r, mut g) = ([0u8; 16], [0u8; 16]);
                        bc4_block(b, &mut r, sg);
                        bc4_block(&b[8..], &mut g, sg);
                        for i in 0..16 {
                            blk[i * 4..i * 4 + 4].copy_from_slice(&[r[i], g[i], 0, 255]);
                        }
                    }
                    _ => bc7_block(b, &mut blk),
                }
                for py in 0..4 {
                    let y = by * 4 + py;
                    if y >= h {
                        break;
                    }
                    for px in 0..4 {
                        let x = bx * 4 + px;
                        if x >= w {
                            break;
                        }
                        let o = (y * w + x) * 4;
                        let i = (py * 4 + px) * 4;
                        out[o..o + 4].copy_from_slice(&blk[i..i + 4]);
                    }
                }
            }
        }
        return img;
    }
    let pb = fmt.pixel_bytes();
    for i in 0..w * h {
        let p = &s[i * pb..(i + 1) * pb];
        let c: [u8; 4] = match fmt {
            Fmt::Rgba8 => [p[0], p[1], p[2], p[3]],
            Fmt::Bgra8 => [p[2], p[1], p[0], p[3]],
            Fmt::Bgrx8 => [p[2], p[1], p[0], 255],
            Fmt::R8 => [p[0], p[0], p[0], 255],
            Fmt::Rg8 => [p[0], p[1], 0, 255],
            Fmt::B565 => {
                let v = le16(p, 0);
                [e5((v >> 11) & 31), e6((v >> 5) & 63), e5(v & 31), 255]
            }
            Fmt::B5551 => {
                let v = le16(p, 0);
                [e5((v >> 10) & 31), e5((v >> 5) & 31), e5(v & 31), if v & 0x8000 != 0 { 255 } else { 0 }]
            }
            Fmt::Bgra4 => {
                let v = le16(p, 0);
                [((v >> 8) & 15) as u8 * 17, ((v >> 4) & 15) as u8 * 17, (v & 15) as u8 * 17, ((v >> 12) & 15) as u8 * 17]
            }
            Fmt::Rgb10a2 => {
                let v = le32(p, 0);
                [((v & 1023) >> 2) as u8, (((v >> 10) & 1023) >> 2) as u8, (((v >> 20) & 1023) >> 2) as u8, ((v >> 30) * 85) as u8]
            }
            Fmt::Masks { r, g, b, a, lum, .. } => {
                let mut v = 0u32;
                for (k, &byte) in p.iter().enumerate() {
                    v |= (byte as u32) << (8 * k);
                }
                if lum {
                    let l = mask(v, r);
                    [l, l, l, if a != 0 { mask(v, a) } else { 255 }]
                } else {
                    [mask(v, r), mask(v, g), mask(v, b), if a != 0 { mask(v, a) } else { 255 }]
                }
            }
            _ => [0, 0, 0, 255],
        };
        out[i * 4..i * 4 + 4].copy_from_slice(&c);
    }
    img
}

fn mask(v: u32, m: u32) -> u8 {
    if m == 0 {
        return 0;
    }
    let s = m.trailing_zeros();
    let max = (m >> s) as u64;
    ((((v & m) >> s) as u64 * 255 + max / 2) / max) as u8
}
fn e5(v: u32) -> u8 {
    ((v << 3) | (v >> 2)) as u8
}
fn e6(v: u32) -> u8 {
    ((v << 2) | (v >> 4)) as u8
}

/// BC1 colour block (also the colour part of BC2/BC3, where the 3-colour mode does not exist).
fn color_block(b: &[u8], out: &mut [u8; 64], bc1: bool) {
    let c0 = le16(b, 0);
    let c1 = le16(b, 2);
    let rgb = |c: u32| [e5((c >> 11) & 31) as u32, e6((c >> 5) & 63) as u32, e5(c & 31) as u32];
    let (a, bb) = (rgb(c0), rgb(c1));
    let mut pal = [[0u32; 4]; 4];
    pal[0] = [a[0], a[1], a[2], 255];
    pal[1] = [bb[0], bb[1], bb[2], 255];
    if c0 > c1 || !bc1 {
        for k in 0..3 {
            pal[2][k] = (2 * a[k] + bb[k] + 1) / 3;
            pal[3][k] = (a[k] + 2 * bb[k] + 1) / 3;
        }
        pal[2][3] = 255;
        pal[3][3] = 255;
    } else {
        for k in 0..3 {
            pal[2][k] = (a[k] + bb[k]) / 2;
        }
        pal[2][3] = 255;
        pal[3] = [0, 0, 0, 0];
    }
    let idx = le32(b, 4);
    for i in 0..16 {
        let p = pal[((idx >> (2 * i)) & 3) as usize];
        out[i * 4..i * 4 + 4].copy_from_slice(&[p[0] as u8, p[1] as u8, p[2] as u8, p[3] as u8]);
    }
}

/// BC4 block (one channel); signed blocks are mapped to 0..255 for display.
fn bc4_block(b: &[u8], out: &mut [u8; 16], signed: bool) {
    let (r0, r1) = if signed { ((b[0] as i8).max(-127) as i32, (b[1] as i8).max(-127) as i32) } else { (b[0] as i32, b[1] as i32) };
    let mut pal = [0i32; 8];
    pal[0] = r0;
    pal[1] = r1;
    if r0 > r1 {
        for i in 1..7 {
            pal[i + 1] = ((7 - i as i32) * r0 + i as i32 * r1 + 3) / 7;
        }
    } else {
        for i in 1..5 {
            pal[i + 1] = ((5 - i as i32) * r0 + i as i32 * r1 + 2) / 5;
        }
        pal[6] = if signed { -127 } else { 0 };
        pal[7] = if signed { 127 } else { 255 };
    }
    let mut bits = 0u64;
    for k in 0..6 {
        bits |= (b[2 + k] as u64) << (8 * k);
    }
    for (i, o) in out.iter_mut().enumerate() {
        let v = pal[((bits >> (3 * i)) & 7) as usize];
        *o = if signed { ((v + 127) * 255 / 254) as u8 } else { v as u8 };
    }
}

// ---------------- BC7 ----------------
struct Rd(u128, u32);
impl Rd {
    fn get(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = (self.0 >> self.1) as u32 & ((1u32 << n) - 1);
        self.1 += n;
        v
    }
}

// subsets, partition bits, rotation bits, index selection bits, colour bits, alpha bits, endpoint p-bits, shared p-bits, index bits, index2 bits
const MODES: [[u32; 10]; 8] = [
    [3, 4, 0, 0, 4, 0, 1, 0, 3, 0],
    [2, 6, 0, 0, 6, 0, 0, 1, 3, 0],
    [3, 6, 0, 0, 5, 0, 0, 0, 2, 0],
    [2, 6, 0, 0, 7, 0, 1, 0, 2, 0],
    [1, 0, 2, 1, 5, 6, 0, 0, 2, 3],
    [1, 0, 2, 0, 7, 8, 0, 0, 2, 2],
    [1, 0, 0, 0, 7, 7, 1, 0, 4, 0],
    [2, 6, 0, 0, 5, 5, 1, 0, 2, 0],
];
const W2: [u32; 4] = [0, 21, 43, 64];
const W3: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const W4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

fn weights(bits: u32) -> &'static [u32] {
    match bits {
        2 => &W2,
        3 => &W3,
        _ => &W4,
    }
}

fn bc7_block(b: &[u8], out: &mut [u8; 64]) {
    let mut v = 0u128;
    for (k, &x) in b.iter().enumerate().take(16) {
        v |= (x as u128) << (8 * k);
    }
    if b[0] == 0 {
        out.fill(0);
        return;
    }
    let mode = b[0].trailing_zeros() as usize;
    let m = MODES[mode];
    let mut r = Rd(v, mode as u32 + 1);
    let ns = m[0] as usize;
    let partition = r.get(m[1]) as usize;
    let rotation = r.get(m[2]);
    let isel = r.get(m[3]);
    let (cb, ab) = (m[4], m[5]);
    let mut ep = [[0u32; 4]; 6];
    for c in 0..3 {
        for e in ep.iter_mut().take(ns * 2) {
            e[c] = r.get(cb);
        }
    }
    if ab > 0 {
        for e in ep.iter_mut().take(ns * 2) {
            e[3] = r.get(ab);
        }
    }
    let (mut cbits, mut abits) = (cb, ab);
    if m[6] == 1 || m[7] == 1 {
        let mut pb = [0u32; 6];
        if m[6] == 1 {
            for p in pb.iter_mut().take(ns * 2) {
                *p = r.get(1);
            }
        } else {
            for s in 0..ns {
                let p = r.get(1);
                pb[s * 2] = p;
                pb[s * 2 + 1] = p;
            }
        }
        for (i, e) in ep.iter_mut().enumerate().take(ns * 2) {
            for c in 0..3 {
                e[c] = (e[c] << 1) | pb[i];
            }
            if ab > 0 {
                e[3] = (e[3] << 1) | pb[i];
            }
        }
        cbits += 1;
        if ab > 0 {
            abits += 1;
        }
    }
    let expand = |x: u32, bits: u32| -> u32 { (x << (8 - bits)) | (x >> (2 * bits - 8)) };
    for e in ep.iter_mut().take(ns * 2) {
        for c in 0..3 {
            e[c] = expand(e[c], cbits);
        }
        e[3] = if ab > 0 { expand(e[3], abits) } else { 255 };
    }
    let (part, anchor) = match ns {
        2 => P2[partition],
        3 => P3[partition],
        _ => (0u32, 1u16),
    };
    let ib = m[8];
    let mut idx = [0u32; 16];
    for (i, x) in idx.iter_mut().enumerate() {
        let a = if ns == 1 { i == 0 } else { anchor & (1 << i) != 0 };
        *x = r.get(if a { ib - 1 } else { ib });
    }
    let ib2 = m[9];
    let mut idx2 = [0u32; 16];
    if ib2 > 0 {
        for (i, x) in idx2.iter_mut().enumerate() {
            *x = r.get(if i == 0 { ib2 - 1 } else { ib2 });
        }
    }
    let lerp = |a: u32, b: u32, w: u32| ((64 - w) * a + w * b + 32) >> 6;
    for i in 0..16 {
        let s = ((part >> (2 * i)) & 3) as usize;
        let (e0, e1) = (ep[s * 2], ep[s * 2 + 1]);
        let (wc, wa) = if ib2 == 0 {
            let w = weights(ib)[idx[i] as usize];
            (w, w)
        } else if isel == 0 {
            (weights(ib)[idx[i] as usize], weights(ib2)[idx2[i] as usize])
        } else {
            (weights(ib2)[idx2[i] as usize], weights(ib)[idx[i] as usize])
        };
        let mut c = [lerp(e0[0], e1[0], wc), lerp(e0[1], e1[1], wc), lerp(e0[2], e1[2], wc), lerp(e0[3], e1[3], wa)];
        match rotation {
            1 => c.swap(0, 3),
            2 => c.swap(1, 3),
            3 => c.swap(2, 3),
            _ => {}
        }
        out[i * 4..i * 4 + 4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, c[3] as u8]);
    }
}

#[cfg(test)]
pub fn test_bc7(b: &[u8]) -> [u8; 64] {
    let mut o = [0u8; 64];
    bc7_block(b, &mut o);
    o
}
#[cfg(test)]
pub fn test_bc1(b: &[u8], bc1: bool) -> [u8; 64] {
    let mut o = [0u8; 64];
    color_block(b, &mut o, bc1);
    o
}

#[cfg(test)]
mod tests {
    #[test]
    fn bc7_and_bc1_match_reference() {
        let mut seed = 0x12345678u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut bad = 0;
        for n in 0..200000 {
            let mut b = [0u8; 16];
            for x in b.iter_mut() {
                *x = rnd() as u8;
            }
            if n % 8 != 0 {
                b[0] = (b[0] & !0) | (1 << (n % 8)); // cover all modes
                b[0] &= !((1u8 << (n % 8)) - 1);
            }
            let mine = super::test_bc7(&b);
            let mut r = [0u8; 64];
            bcdec_rs::bc7(&b, &mut r, 16);
            if mine != r {
                bad += 1;
                if bad < 5 {
                    println!("mode {} {:?}\n mine {:?}\n ref  {:?}", b[0].trailing_zeros(), b, &mine[..16], &r[..16]);
                }
            }
            let m1 = super::test_bc1(&b[..8], true);
            let mut r1 = [0u8; 64];
            bcdec_rs::bc1(&b[..8], &mut r1, 16);
            let d = m1.iter().zip(r1.iter()).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
            assert!(d <= 1, "bc1 diff {}", d);
        }
        assert_eq!(bad, 0, "{} BC7 blocks differ", bad);
    }
}
