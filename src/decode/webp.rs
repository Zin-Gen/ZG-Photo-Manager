// WebP decoder: lossless (VP8L) and lossy (VP8 key frame, with ALPH alpha); still pictures and the first frame of
// animations. Written from RFC 6386 and the WebP lossless bitstream specification (ported from Picture Sorter).
#[path = "webp_tab.rs"]
mod tab;
use super::{le32, Image, max_pixels};
use tab::*;

fn le24(d: &[u8], o: usize) -> usize {
    d[o] as usize | (d[o + 1] as usize) << 8 | (d[o + 2] as usize) << 16
}

#[derive(Default)]
struct Layout {
    width: usize,
    height: usize,
    lossless: bool,
    img_off: usize,
    img_len: usize,
    alph: Option<(usize, usize)>,
    fx: usize,
    fy: usize,
    fw: usize,
    fh: usize,
}

fn parse(d: &[u8]) -> Option<Layout> {
    if d.len() < 20 || &d[0..4] != b"RIFF" || &d[8..12] != b"WEBP" {
        return None;
    }
    let mut l = Layout::default();
    let end = d.len().min(8 + le32(d, 4) as usize);
    let mut p = 12usize;
    let (mut have_canvas, mut in_frame, mut frame_end) = (false, false, 0usize);
    while p + 8 <= end {
        let mut size = le32(d, p + 4) as usize;
        let body = p + 8;
        if body + size > d.len() {
            size = d.len() - body;
        }
        let tag = &d[p..p + 4];
        if tag == b"VP8X" && size >= 10 {
            l.width = le24(d, body + 4) + 1;
            l.height = le24(d, body + 7) + 1;
            have_canvas = true;
        } else if tag == b"ANMF" && size >= 16 && !in_frame {
            l.fx = le24(d, body) * 2;
            l.fy = le24(d, body + 3) * 2;
            l.fw = le24(d, body + 6) + 1;
            l.fh = le24(d, body + 9) + 1;
            in_frame = true;
            frame_end = body + size;
            p = body + 16;
            continue;
        } else if tag == b"ALPH" && l.alph.is_none() {
            l.alph = Some((body, size));
        } else if tag == b"VP8 " || tag == b"VP8L" {
            l.lossless = tag[3] == b'L';
            l.img_off = body;
            l.img_len = size;
            let (w, h);
            if !l.lossless {
                if size < 10 || d[body + 3] != 0x9d || d[body + 4] != 0x01 || d[body + 5] != 0x2a {
                    return None;
                }
                w = (d[body + 6] as usize | (d[body + 7] as usize) << 8) & 0x3fff;
                h = (d[body + 8] as usize | (d[body + 9] as usize) << 8) & 0x3fff;
            } else {
                if size < 5 || d[body] != 0x2f {
                    return None;
                }
                let bits = le32(d, body + 1) as usize;
                w = (bits & 0x3fff) + 1;
                h = ((bits >> 14) & 0x3fff) + 1;
            }
            if w == 0 || h == 0 {
                return None;
            }
            if !in_frame {
                l.fx = 0;
                l.fy = 0;
                l.fw = w;
                l.fh = h;
            }
            if !have_canvas {
                l.width = w;
                l.height = h;
            }
            return Some(l);
        }
        p = body + size + (size & 1);
        if in_frame && p >= frame_end {
            break;
        }
    }
    None
}

pub fn decode(d: &[u8]) -> Option<Image> {
    let l = parse(d)?;
    let (fw, fh) = (l.fw, l.fh);
    if (fw as u64 * fh as u64) > max_pixels() || (l.width as u64 * l.height as u64) > max_pixels() {
        return None;
    }
    // VP8 / VP8L expand a lot, but not without limit
    if !super::plausible((fw * fh * 4) as u64, l.img_len.min(d.len()) as u64, 16384) {
        return None;
    }
    let mut frame: Vec<u8> = super::zeroed(fw * fh * 4)?;
    if l.lossless {
        let mut dec = Vp8l { br: LBits::new(&d[l.img_off + 5..(l.img_off + l.img_len).min(d.len())]) };
        let argb = dec.decode_image(fw, fh).filter(|a| a.len() == fw * fh)?;
        let has_alpha = d[l.img_off + 4] & 0x10 != 0;
        for (i, c) in argb.iter().enumerate() {
            frame[i * 4] = (c >> 16) as u8;
            frame[i * 4 + 1] = (c >> 8) as u8;
            frame[i * 4 + 2] = *c as u8;
            frame[i * 4 + 3] = if has_alpha { (c >> 24) as u8 } else { 255 };
        }
    } else {
        let (yp, up, vp, ys, uvs) = vp8_decode(&d[l.img_off..(l.img_off + l.img_len).min(d.len())])?;
        // the frame size comes from the container; the planes must cover it
        if ys < fw || uvs < fw.div_ceil(2) || yp.len() < ys * fh || up.len() < uvs * fh.div_ceil(2) || vp.len() < uvs * fh.div_ceil(2) {
            return None;
        }
        // chroma is upsampled like libwebp ("fancy"): each pixel mixes its four nearest chroma samples 9:3:3:1
        let (cw, ch) = (fw.div_ceil(2), fh.div_ceil(2));
        let near = |x: usize, n: usize| -> (usize, usize) {
            let i = x >> 1;
            (i, if x & 1 == 0 { i.saturating_sub(1) } else { (i + 1).min(n - 1) })
        };
        let cols: Vec<(usize, usize)> = (0..fw).map(|x| near(x, cw)).collect();
        let mix = |p: &[u8], ra: usize, rb: usize, (i, j): (usize, usize)| -> i32 {
            (9 * p[ra + i] as i32 + 3 * p[ra + j] as i32 + 3 * p[rb + i] as i32 + p[rb + j] as i32 + 8) >> 4
        };
        for y in 0..fh {
            let (ry, rn) = near(y, ch);
            let (ra, rb) = (ry * uvs, rn * uvs);
            for (x, &cx) in cols.iter().enumerate() {
                let c = yp[y * ys + x] as i32 - 16;
                let u = mix(&up, ra, rb, cx) - 128;
                let v = mix(&vp, ra, rb, cx) - 128;
                let o = (y * fw + x) * 4;
                frame[o] = super::clamp8((298 * c + 409 * v + 128) >> 8);
                frame[o + 1] = super::clamp8((298 * c - 100 * u - 208 * v + 128) >> 8);
                frame[o + 2] = super::clamp8((298 * c + 516 * u + 128) >> 8);
                frame[o + 3] = 255;
            }
        }
        if let Some((ao, al)) = l.alph {
            if let Some(a) = decode_alpha(&d[ao..(ao + al).min(d.len())], fw, fh) {
                for (i, v) in a.iter().enumerate() {
                    frame[i * 4 + 3] = *v;
                }
            }
        }
    }
    let (w, h) = (l.width, l.height);
    if fw == w && fh == h && l.fx == 0 && l.fy == 0 {
        return Some(Image { w: w as u32, h: h as u32, rgba: frame });
    }
    let mut img = Image::try_new(w as u32, h as u32)?;
    for y in 0..fh {
        let ty = y + l.fy;
        if ty >= h {
            break;
        }
        for x in 0..fw {
            let tx = x + l.fx;
            if tx >= w {
                break;
            }
            let (s, t) = ((y * fw + x) * 4, (ty * w + tx) * 4);
            img.rgba[t..t + 4].copy_from_slice(&frame[s..s + 4]);
        }
    }
    Some(img)
}

fn decode_alpha(d: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    if d.len() < 2 {
        return None;
    }
    let (comp, filter) = (d[0] & 3, (d[0] >> 2) & 3);
    let mut a = vec![0u8; w * h];
    match comp {
        0 => {
            if d.len() - 1 < a.len() {
                return None;
            }
            a.copy_from_slice(&d[1..1 + w * h]);
        }
        1 => {
            let mut dec = Vp8l { br: LBits::new(&d[1..]) };
            let argb = dec.decode_image(w, h)?;
            for (i, v) in a.iter_mut().enumerate() {
                *v = (argb[i] >> 8) as u8;
            }
        }
        _ => return None,
    }
    if filter != 0 {
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let pred = if y == 0 {
                    if x == 0 { 0 } else { a[i - 1] as i32 }
                } else if x == 0 {
                    a[i - w] as i32
                } else {
                    match filter {
                        1 => a[i - 1] as i32,
                        2 => a[i - w] as i32,
                        _ => (a[i - 1] as i32 + a[i - w] as i32 - a[i - w - 1] as i32).clamp(0, 255),
                    }
                };
                a[i] = a[i].wrapping_add(pred as u8);
            }
        }
    }
    Some(a)
}

// ───────────── VP8L (lossless) ─────────────
struct LBits<'a> {
    d: &'a [u8],
    pos: usize,
    extra: usize,
    buf: u64,
    n: u32,
}
impl<'a> LBits<'a> {
    fn new(d: &'a [u8]) -> Self {
        LBits { d, pos: 0, extra: 0, buf: 0, n: 0 }
    }
    fn overrun(&self) -> bool {
        self.extra > 64
    }
    #[inline]
    fn fill(&mut self) {
        while self.n <= 56 {
            if self.pos < self.d.len() {
                self.buf |= (self.d[self.pos] as u64) << self.n;
                self.pos += 1;
            } else {
                self.extra += 1;
            }
            self.n += 8;
        }
    }
    #[inline]
    fn skip(&mut self, k: u32) {
        self.buf >>= k;
        self.n -= k;
    }
    #[inline]
    fn bits(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        self.fill();
        let v = (self.buf & ((1u64 << k) - 1)) as u32;
        self.skip(k);
        v
    }
}

const LFAST: u32 = 8;
struct LHuff {
    single: i32,
    fast: Vec<u32>,
    count: [i32; 16],
    sorted: Vec<u32>,
}
impl LHuff {
    fn build(lengths: &[u32]) -> Option<LHuff> {
        // the fast table is made only for codes with more than one symbol (a file can have many single-symbol ones)
        let mut h = LHuff { single: -1, fast: Vec::new(), count: [0; 16], sorted: Vec::new() };
        let (mut used, mut last) = (0, 0usize);
        for (i, &l) in lengths.iter().enumerate() {
            if l > 0 {
                used += 1;
                last = i;
                h.count[l as usize] += 1;
            }
        }
        if used == 0 {
            return None;
        }
        if used == 1 {
            h.single = last as i32;
            return Some(h);
        }
        let mut left = 1i32;
        for l in 1..16 {
            left <<= 1;
            left -= h.count[l];
            if left < 0 {
                return None;
            }
        }
        if left != 0 {
            return None;
        }
        h.fast = vec![0; 1 << LFAST];
        let mut offs = [0usize; 17];
        for l in 1..16 {
            offs[l + 1] = offs[l] + h.count[l] as usize;
        }
        h.sorted = vec![0; used];
        for (i, &l) in lengths.iter().enumerate() {
            if l > 0 {
                h.sorted[offs[l as usize]] = i as u32;
                offs[l as usize] += 1;
            }
        }
        let (mut code, mut idx) = (0u32, 0usize);
        for l in 1..16u32 {
            for _ in 0..h.count[l as usize] {
                if l <= LFAST {
                    let mut rev = 0u32;
                    for b in 0..l {
                        if code & (1 << b) != 0 {
                            rev |= 1 << (l - 1 - b);
                        }
                    }
                    let mut f = rev;
                    while f < 1 << LFAST {
                        h.fast[f as usize] = (l << 16) | h.sorted[idx];
                        f += 1 << l;
                    }
                }
                code += 1;
                idx += 1;
            }
            code <<= 1;
        }
        Some(h)
    }
    #[inline]
    fn decode(&self, br: &mut LBits) -> u32 {
        if self.single >= 0 {
            return self.single as u32;
        }
        br.fill();
        let e = self.fast[(br.buf & ((1 << LFAST) - 1)) as usize];
        if e != 0 {
            br.skip(e >> 16);
            return e & 0xffff;
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        let bits = br.buf;
        for len in 1..16 {
            code |= ((bits >> (len - 1)) & 1) as i32;
            let c = self.count[len];
            if code - c < first {
                br.skip(len as u32);
                return self.sorted[(index + (code - first)) as usize];
            }
            index += c;
            first += c;
            first <<= 1;
            code <<= 1;
        }
        br.skip(15);
        self.sorted[0]
    }
}

struct Transform {
    typ: u32,
    bits: u32,
    xs: usize,
    ys: usize,
    data: Vec<u32>,
}

const CODE_LENGTH_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const DIST_MAP: [i8; 240] = [
    0, 1, 1, 0, 1, 1, -1, 1, 0, 2, 2, 0, 1, 2, -1, 2, 2, 1, -2, 1, 2, 2, -2, 2, 0, 3, 3, 0, 1, 3, -1, 3, 3, 1, -3, 1, 2, 3, -2, 3, 3, 2, -3, 2, 0, 4, 4, 0, 1, 4, -1, 4, 4, 1, -4, 1, 3, 3, -3, 3,
    2, 4, -2, 4, 4, 2, -4, 2, 0, 5, 3, 4, -3, 4, 4, 3, -4, 3, 5, 0, 1, 5, -1, 5, 5, 1, -5, 1, 2, 5, -2, 5, 5, 2, -5, 2, 4, 4, -4, 4, 3, 5, -3, 5, 5, 3, -5, 3, 0, 6, 6, 0, 1, 6, -1, 6, 6, 1,
    -6, 1, 2, 6, -2, 6, 6, 2, -6, 2, 4, 5, -4, 5, 5, 4, -5, 4, 3, 6, -3, 6, 6, 3, -6, 3, 0, 7, 7, 0, 1, 7, -1, 7, 5, 5, -5, 5, 7, 1, -7, 1, 4, 6, -4, 6, 6, 4, -6, 4, 2, 7, -2, 7, 7, 2, -7, 2,
    3, 7, -3, 7, 7, 3, -7, 3, 5, 6, -5, 6, 6, 5, -6, 5, 8, 0, 4, 7, -4, 7, 7, 4, -7, 4, 8, 1, 8, 2, 6, 6, -6, 6, 8, 3, 5, 7, -5, 7, 7, 5, -7, 5, 8, 4, 6, 7, -6, 7, 7, 6, -7, 6, 8, 5, 7, 7, -7, 7, 8, 6, 8, 7,
];

fn sub(size: usize, bits: u32) -> usize {
    (size + (1 << bits) - 1) >> bits
}

struct Vp8l<'a> {
    br: LBits<'a>,
}

impl<'a> Vp8l<'a> {
    fn decode_image(&mut self, width: usize, height: usize) -> Option<Vec<u32>> {
        let mut tr: Vec<Transform> = Vec::new();
        let mut xs = width;
        let mut seen = [false; 4];
        while self.br.bits(1) == 1 {
            let typ = self.br.bits(2);
            if seen[typ as usize] {
                return None;
            }
            seen[typ as usize] = true;
            let mut t = Transform { typ, bits: 0, xs, ys: height, data: Vec::new() };
            match typ {
                0 | 1 => {
                    t.bits = self.br.bits(3) + 2;
                    t.data = self.decode_stream(sub(xs, t.bits), sub(height, t.bits), false)?;
                }
                3 => {
                    let size = self.br.bits(8) as usize + 1;
                    t.bits = if size > 16 { 0 } else if size > 4 { 1 } else if size > 2 { 2 } else { 3 };
                    let table = self.decode_stream(size, 1, false)?;
                    let mut full = vec![0u32; 256];
                    let mut prev = 0u32;
                    for i in 0..size {
                        let r = if i == 0 { table[0] } else { add(prev, table[i]) };
                        full[i] = r;
                        prev = r;
                    }
                    t.data = full;
                    xs = sub(xs, t.bits);
                }
                _ => {}
            }
            tr.push(t);
        }
        let mut data = self.decode_stream(xs, height, true)?;
        for t in tr.iter().rev() {
            data = inverse(t, data)?;
        }
        Some(data)
    }

    fn decode_stream(&mut self, xsize: usize, ysize: usize, level0: bool) -> Option<Vec<u32>> {
        if xsize == 0 || ysize == 0 || (xsize as u64 * ysize as u64) > max_pixels() {
            return None;
        }
        let mut cache_bits = 0u32;
        if self.br.bits(1) == 1 {
            cache_bits = self.br.bits(4);
            if !(1..=11).contains(&cache_bits) {
                return None;
            }
        }
        let (mut meta_bits, mut bw) = (0u32, 0usize);
        let mut meta: Option<Vec<u32>> = None;
        let mut groups = 1usize;
        if level0 && self.br.bits(1) == 1 {
            meta_bits = self.br.bits(3) + 2;
            bw = sub(xsize, meta_bits);
            let m = self.decode_stream(bw, sub(ysize, meta_bits), false)?;
            for &v in &m {
                groups = groups.max(((v >> 8) & 0xffff) as usize + 1);
            }
            if groups > 100_000 {
                return None;
            }
            meta = Some(m);
        }
        let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
        let mut codes: Vec<LHuff> = Vec::with_capacity(groups * 5);
        for _ in 0..groups {
            for j in 0..5 {
                let alpha = if j == 0 { 256 + 24 + cache_size } else if j == 4 { 40 } else { 256 };
                codes.push(self.read_code(alpha)?);
            }
        }
        let total = xsize * ysize;
        let mut data = vec![0u32; total];
        let mut cache = vec![0u32; cache_size];
        let shift = 32 - cache_bits;
        let mask = if meta_bits > 0 { (1usize << meta_bits) - 1 } else { usize::MAX };
        let (mut pos, mut x, mut y) = (0usize, 0usize, 0usize);
        let gidx = |m: &Vec<u32>, x: usize, y: usize| ((m[(y >> meta_bits) * bw + (x >> meta_bits)] >> 8) & 0xffff) as usize * 5;
        let mut gi = meta.as_ref().map(|m| gidx(m, 0, 0)).unwrap_or(0);
        let hash = |c: u32| (0x1e35a7bdu32.wrapping_mul(c) >> shift) as usize;
        while pos < total {
            if let Some(m) = meta.as_ref() {
                if x & mask == 0 {
                    gi = gidx(m, x, y);
                }
            }
            let code = codes[gi].decode(&mut self.br);
            if code < 256 {
                let red = codes[gi + 1].decode(&mut self.br);
                let blue = codes[gi + 2].decode(&mut self.br);
                let alpha = codes[gi + 3].decode(&mut self.br);
                let argb = (alpha << 24) | (red << 16) | (code << 8) | blue;
                data[pos] = argb;
                pos += 1;
                if cache_size > 0 {
                    cache[hash(argb)] = argb;
                }
                x += 1;
                if x >= xsize {
                    x = 0;
                    y += 1;
                }
            } else if code < 280 {
                let length = self.prefix(code - 256);
                let dsym = codes[gi + 4].decode(&mut self.br);
                let dcode = self.prefix(dsym);
                let dist = if dcode > 120 {
                    dcode - 120
                } else {
                    let k = (dcode - 1) * 2;
                    let dd = DIST_MAP[k] as isize + DIST_MAP[k + 1] as isize * xsize as isize;
                    if dd < 1 { 1 } else { dd as usize }
                };
                if pos < dist || total - pos < length {
                    return None;
                }
                for _ in 0..length {
                    let argb = data[pos - dist];
                    data[pos] = argb;
                    pos += 1;
                    if cache_size > 0 {
                        cache[hash(argb)] = argb;
                    }
                }
                x += length;
                while x >= xsize {
                    x -= xsize;
                    y += 1;
                }
                if let Some(m) = meta.as_ref() {
                    if pos < total {
                        gi = gidx(m, x, y);
                    }
                }
            } else {
                let ci = (code - 280) as usize;
                if ci >= cache_size {
                    return None;
                }
                let argb = cache[ci];
                data[pos] = argb;
                pos += 1;
                cache[hash(argb)] = argb;
                x += 1;
                if x >= xsize {
                    x = 0;
                    y += 1;
                }
            }
            if self.br.overrun() {
                return None;
            }
        }
        Some(data)
    }

    fn prefix(&mut self, sym: u32) -> usize {
        if sym < 4 {
            return sym as usize + 1;
        }
        let extra = (sym - 2) >> 1;
        let offset = (2 + (sym & 1)) << extra;
        (offset + self.br.bits(extra) + 1) as usize
    }

    fn read_code(&mut self, alphabet: usize) -> Option<LHuff> {
        let mut lengths = vec![0u32; alphabet];
        if self.br.bits(1) == 1 {
            let num = self.br.bits(1) + 1;
            let first8 = self.br.bits(1) == 1;
            let s0 = self.br.bits(if first8 { 8 } else { 1 }) as usize;
            if s0 >= alphabet {
                return None;
            }
            lengths[s0] = 1;
            if num == 2 {
                let s1 = self.br.bits(8) as usize;
                if s1 >= alphabet {
                    return None;
                }
                lengths[s1] = 1;
            }
        } else {
            let num_cl = self.br.bits(4) as usize + 4;
            if num_cl > 19 {
                return None;
            }
            let mut cl = [0u32; 19];
            for &o in CODE_LENGTH_ORDER.iter().take(num_cl) {
                cl[o] = self.br.bits(3);
            }
            let clh = LHuff::build(&cl)?;
            let mut max_symbol = if self.br.bits(1) == 1 {
                let nb = 2 + 2 * self.br.bits(3);
                2 + self.br.bits(nb) as usize
            } else {
                alphabet
            };
            let (mut symbol, mut prev) = (0usize, 8u32);
            while symbol < alphabet {
                if max_symbol == 0 {
                    break;
                }
                max_symbol -= 1;
                let len = clh.decode(&mut self.br);
                if len < 16 {
                    lengths[symbol] = len;
                    symbol += 1;
                    if len != 0 {
                        prev = len;
                    }
                } else {
                    let extra = match len {
                        16 => 2,
                        17 => 3,
                        _ => 7,
                    };
                    let rep = (if len == 18 { 11 } else { 3 }) + self.br.bits(extra) as usize;
                    if symbol + rep > alphabet {
                        return None;
                    }
                    let v = if len == 16 { prev } else { 0 };
                    for _ in 0..rep {
                        lengths[symbol] = v;
                        symbol += 1;
                    }
                }
                if self.br.overrun() {
                    return None;
                }
            }
        }
        LHuff::build(&lengths)
    }
}

#[inline]
fn add(a: u32, b: u32) -> u32 {
    (((a & 0xff00ff00) + (b & 0xff00ff00)) & 0xff00ff00) | (((a & 0x00ff00ff) + (b & 0x00ff00ff)) & 0x00ff00ff)
}
#[inline]
fn avg2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefefefe) >> 1) + (a & b)
}
#[inline]
fn ch(v: u32, s: u32) -> i32 {
    ((v >> s) & 0xff) as i32
}

fn predict(mode: u32, d: &[u32], i: usize, w: usize) -> u32 {
    let (l, t, tr, tl) = (d[i - 1], d[i - w], d[i - w + 1], d[i - w - 1]);
    match mode {
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => avg2(avg2(l, tr), t),
        6 => avg2(l, tl),
        7 => avg2(l, t),
        8 => avg2(tl, t),
        9 => avg2(t, tr),
        10 => avg2(avg2(l, tl), avg2(t, tr)),
        11 => {
            let (mut sl, mut st) = (0, 0);
            for s in [0, 8, 16, 24] {
                sl += (ch(l, s) - ch(tl, s)).abs();
                st += (ch(t, s) - ch(tl, s)).abs();
            }
            if st < sl { l } else { t }
        }
        12 => {
            let mut r = 0u32;
            for s in [0, 8, 16, 24] {
                r |= ((ch(l, s) + ch(t, s) - ch(tl, s)).clamp(0, 255) as u32) << s;
            }
            r
        }
        13 => {
            let a = avg2(l, t);
            let mut r = 0u32;
            for s in [0, 8, 16, 24] {
                let av = ch(a, s);
                r |= ((av + (av - ch(tl, s)) / 2).clamp(0, 255) as u32) << s;
            }
            r
        }
        _ => 0xff000000,
    }
}

fn delta(t: u32, c: u32) -> i32 {
    ((t as u8 as i8 as i32) * (c as u8 as i8 as i32)) >> 5
}

fn inverse(t: &Transform, mut data: Vec<u32>) -> Option<Vec<u32>> {
    let (w, h) = (t.xs, t.ys);
    match t.typ {
        0 => {
            let bw = sub(w, t.bits);
            data[0] = add(data[0], 0xff000000);
            for x in 1..w {
                data[x] = add(data[x], data[x - 1]);
            }
            for y in 1..h {
                let row = y * w;
                data[row] = add(data[row], data[row - w]);
                for x in 1..w {
                    let mode = (t.data[(y >> t.bits) * bw + (x >> t.bits)] >> 8) & 0xf;
                    let p = predict(mode, &data, row + x, w);
                    data[row + x] = add(data[row + x], p);
                }
            }
            Some(data)
        }
        1 => {
            let bw = sub(w, t.bits);
            for y in 0..h {
                for x in 0..w {
                    let cte = t.data[(y >> t.bits) * bw + (x >> t.bits)];
                    let (g2r, g2b, r2b) = (cte & 0xff, (cte >> 8) & 0xff, (cte >> 16) & 0xff);
                    let px = data[y * w + x];
                    let green = (px >> 8) & 0xff;
                    let red = (((px >> 16) & 0xff) as i32 + delta(g2r, green)) & 0xff;
                    let blue = ((px & 0xff) as i32 + delta(g2b, green) + delta(r2b, red as u32)) & 0xff;
                    data[y * w + x] = (px & 0xff00ff00) | ((red as u32) << 16) | blue as u32;
                }
            }
            Some(data)
        }
        2 => {
            for px in data.iter_mut() {
                let green = (*px >> 8) & 0xff;
                let rb = ((*px & 0x00ff00ff) + ((green << 16) | green)) & 0x00ff00ff;
                *px = (*px & 0xff00ff00) | rb;
            }
            Some(data)
        }
        3 => {
            let mut out = vec![0u32; w * h];
            let bpp = 8 >> t.bits;
            let pw = sub(w, t.bits);
            for y in 0..h {
                for x in 0..w {
                    let g = (data[y * pw + (x >> t.bits)] >> 8) & 0xff;
                    let idx = if t.bits == 0 { g } else { (g >> (bpp * (x as u32 & ((1 << t.bits) - 1)))) & ((1 << bpp) - 1) };
                    out[y * w + x] = t.data[idx as usize];
                }
            }
            Some(out)
        }
        _ => None,
    }
}

// ───────────── VP8 (lossy) ─────────────
struct BoolDec<'a> {
    b: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    bit_count: u32,
}
impl<'a> BoolDec<'a> {
    fn new(b: &'a [u8]) -> Self {
        let mut d = BoolDec { b, pos: 0, value: 0, range: 255, bit_count: 0 };
        d.value = (d.next() << 8) | d.next();
        d
    }
    fn next(&mut self) -> u32 {
        if self.pos < self.b.len() {
            self.pos += 1;
            self.b[self.pos - 1] as u32
        } else {
            0
        }
    }
    #[inline]
    fn bit(&mut self, prob: u32) -> u32 {
        let split = 1 + (((self.range - 1) * prob) >> 8);
        let big = split << 8;
        let ret = if self.value >= big {
            self.range -= split;
            self.value -= big;
            1
        } else {
            self.range = split;
            0
        };
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.bit_count += 1;
            if self.bit_count == 8 {
                self.bit_count = 0;
                self.value |= self.next();
            }
        }
        ret
    }
    fn flag(&mut self) -> bool {
        self.bit(128) != 0
    }
    fn lit(&mut self, n: u32) -> i32 {
        let mut v = 0i32;
        for _ in 0..n {
            v = (v << 1) | self.bit(128) as i32;
        }
        v
    }
    fn signed_lit(&mut self, n: u32) -> i32 {
        let v = self.lit(n);
        if self.flag() { -v } else { v }
    }
}

const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];
const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
const CAT3456: [&[u32]; 4] = [&[173, 148, 140], &[176, 155, 140, 135], &[180, 157, 141, 134, 130], &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]];
const BPS: usize = 32;
const YO: usize = BPS + 8;
const UO: usize = BPS + 8;

#[inline]
fn clip8(v: i32) -> i32 {
    v.clamp(0, 255)
}

#[derive(Clone, Copy, Default)]
struct Seg {
    y1dc: i32,
    y1ac: i32,
    y2dc: i32,
    y2ac: i32,
    uvdc: i32,
    uvac: i32,
}

type Planes = (Vec<u8>, Vec<u8>, Vec<u8>, usize, usize);

thread_local! {
    /// The quantizer index (0 best .. 127 worst) of the last lossy frame decoded on this thread (segments: their mean).
    pub static LAST_Q: std::cell::Cell<i32> = const { std::cell::Cell::new(-1) };
}

/// Quality estimate (1–100) from a quantizer index, as Pixel Sorter makes it.
pub fn quality_of(q: i32) -> u32 {
    let v = 1.0 - q as f64 / 127.0;
    let lin = v * v * v;
    let c = if lin < 0.5 { lin * 1.5 } else { (lin + 1.0) / 2.0 };
    (c * 100.0).round().clamp(1.0, 100.0) as u32
}

/// Whether the (first) picture of a WebP is lossless.
pub fn is_lossless(d: &[u8]) -> bool {
    parse(d).map(|l| l.lossless).unwrap_or(false)
}

fn vp8_decode(d: &[u8]) -> Option<Planes> {
    let r = std::panic::catch_unwind(|| vp8_core(d));
    r.ok().flatten()
}

fn vp8_core(d: &[u8]) -> Option<Planes> {
    if d.len() < 10 {
        return None;
    }
    let bits = d[0] as usize | (d[1] as usize) << 8 | (d[2] as usize) << 16;
    if bits & 1 != 0 {
        return None;
    }
    let part_len = bits >> 5;
    let width = (d[6] as usize | (d[7] as usize) << 8) & 0x3fff;
    let height = (d[8] as usize | (d[9] as usize) << 8) & 0x3fff;
    let (mbw, mbh) = (width.div_ceil(16), height.div_ceil(16));
    let p0 = 10;
    if part_len > d.len() - p0 {
        return None;
    }
    let mut br = BoolDec::new(&d[p0..p0 + part_len]);
    br.flag();
    br.flag();
    let use_segment = br.flag();
    let (mut update_map, mut abs_delta) = (false, true);
    let (mut seg_quant, mut seg_filter) = ([0i32; 4], [0i32; 4]);
    let mut seg_prob = [255u32; 3];
    if use_segment {
        update_map = br.flag();
        if br.flag() {
            abs_delta = br.flag();
            for q in seg_quant.iter_mut() {
                *q = if br.flag() { br.signed_lit(7) } else { 0 };
            }
            for f in seg_filter.iter_mut() {
                *f = if br.flag() { br.signed_lit(6) } else { 0 };
            }
        }
        if update_map {
            for p in seg_prob.iter_mut() {
                *p = if br.flag() { br.lit(8) as u32 } else { 255 };
            }
        }
    }
    let simple = br.flag();
    let level = br.lit(6);
    let sharpness = br.lit(3);
    let use_lf_delta = br.flag();
    let (mut ref_delta, mut mode_delta) = ([0i32; 4], [0i32; 4]);
    if use_lf_delta && br.flag() {
        for r in ref_delta.iter_mut() {
            if br.flag() {
                *r = br.signed_lit(6);
            }
        }
        for m in mode_delta.iter_mut() {
            if br.flag() {
                *m = br.signed_lit(6);
            }
        }
    }
    let filter_type = if level == 0 { 0 } else if simple { 1 } else { 2 };
    let n_parts = 1usize << br.lit(2);
    let pp = p0 + part_len;
    let table_end = pp + 3 * (n_parts - 1);
    if table_end > d.len() {
        return None;
    }
    let mut parts: Vec<BoolDec> = Vec::new();
    let (mut start, mut remain) = (table_end, d.len() - table_end);
    for i in 0..n_parts {
        let mut sz = remain;
        if i < n_parts - 1 {
            sz = (d[pp + 3 * i] as usize | (d[pp + 3 * i + 1] as usize) << 8 | (d[pp + 3 * i + 2] as usize) << 16).min(remain);
        }
        parts.push(BoolDec::new(&d[start..start + sz]));
        start += sz;
        remain -= sz;
    }
    let base_q = br.lit(7);
    let dq: Vec<i32> = (0..5).map(|_| if br.flag() { br.signed_lit(4) } else { 0 }).collect();
    let (dq_y1dc, dq_y2dc, dq_y2ac, dq_uvdc, dq_uvac) = (dq[0], dq[1], dq[2], dq[3], dq[4]);
    let mut seg = [Seg::default(); 4];
    let mut q_sum = 0;
    for i in 0..4 {
        let q = if use_segment {
            let mut q = seg_quant[i];
            if !abs_delta {
                q += base_q;
            }
            q_sum += q;
            q
        } else {
            if i > 0 {
                seg[i] = seg[0];
                continue;
            }
            base_q
        };
        let c = |v: i32, hi: i32| v.clamp(0, hi) as usize;
        let mut m = Seg {
            y1dc: DC_TABLE[c(q + dq_y1dc, 127)] as i32,
            y1ac: AC_TABLE[c(q, 127)],
            y2dc: DC_TABLE[c(q + dq_y2dc, 127)] as i32 * 2,
            y2ac: (AC_TABLE[c(q + dq_y2ac, 127)] * 101581) >> 16,
            uvdc: DC_TABLE[c(q + dq_uvdc, 117)] as i32,
            uvac: AC_TABLE[c(q + dq_uvac, 127)],
        };
        if m.y2ac < 8 {
            m.y2ac = 8;
        }
        seg[i] = m;
    }
    LAST_Q.with(|c| c.set(if use_segment { q_sum / 4 } else { base_q }));
    br.flag();
    let mut proba = [0u8; 1056];
    for (i, p) in proba.iter_mut().enumerate() {
        *p = if br.bit(COEFF_UPDATE_PROBA[i] as u32) != 0 { br.lit(8) as u8 } else { COEFF_PROBA0[i] };
    }
    let use_skip = br.flag();
    let skip_p = if use_skip { br.lit(8) as u32 } else { 0 };

    let (mut f_limit, mut f_ilevel, mut f_hev) = ([[0i32; 2]; 4], [[0i32; 2]; 4], [[0i32; 2]; 4]);
    if filter_type > 0 {
        for s in 0..4 {
            for i4 in 0..2 {
                let base = if use_segment { if abs_delta { seg_filter[s] } else { seg_filter[s] + level } } else { level };
                let mut lv = base;
                if use_lf_delta {
                    lv += ref_delta[0];
                    if i4 != 0 {
                        lv += mode_delta[0];
                    }
                }
                lv = lv.clamp(0, 63);
                if lv > 0 {
                    let mut il = lv;
                    if sharpness > 0 {
                        il >>= if sharpness > 4 { 2 } else { 1 };
                        if il > 9 - sharpness {
                            il = 9 - sharpness;
                        }
                    }
                    if il < 1 {
                        il = 1;
                    }
                    f_ilevel[s][i4] = il;
                    f_limit[s][i4] = 2 * lv + il;
                    f_hev[s][i4] = if lv >= 40 { 2 } else if lv >= 15 { 1 } else { 0 };
                }
            }
        }
    }

    let (ys, uvs) = (mbw * 16, mbw * 8);
    let mut yp = vec![0u8; ys * mbh * 16];
    let mut up = vec![0u8; uvs * mbh * 8];
    let mut vp = vec![0u8; uvs * mbh * 8];
    let (mut top_y, mut top_u, mut top_v) = (vec![0u8; ys], vec![0u8; uvs], vec![0u8; uvs]);
    let mut intra_t = vec![0u8; mbw * 4];
    let mut intra_l: [u8; 4];
    let mut mb_seg = vec![0u8; mbw * mbh];
    let mut mb_i4 = vec![false; mbw * mbh];
    let mut mb_inner = vec![false; mbw * mbh];
    let (mut tnz_y, mut tnz_u, mut tnz_v, mut tnz_dc) = (vec![0u8; mbw * 4], vec![0u8; mbw * 2], vec![0u8; mbw * 2], vec![0u8; mbw]);
    let mut yw = vec![0u8; BPS * 18];
    let mut uw = vec![0u8; BPS * 10];
    let mut vw = vec![0u8; BPS * 10];
    let mut coeffs = [0i32; 25 * 16];
    let mut modes = [0usize; 16];

    for mby in 0..mbh {
        let tok_i = mby & (n_parts - 1);
        intra_l = [0; 4];
        let (mut lnz_y, mut lnz_u, mut lnz_v, mut lnz_dc) = ([0u8; 4], [0u8; 2], [0u8; 2], 0u8);
        for j in 0..16 {
            yw[YO + j * BPS - 1] = 129;
        }
        for j in 0..8 {
            uw[UO + j * BPS - 1] = 129;
            vw[UO + j * BPS - 1] = 129;
        }
        if mby > 0 {
            yw[YO - BPS - 1] = 129;
            uw[UO - BPS - 1] = 129;
            vw[UO - BPS - 1] = 129;
        } else {
            for i in 0..21 {
                yw[YO - BPS - 1 + i] = 127;
            }
            for i in 0..9 {
                uw[UO - BPS - 1 + i] = 127;
                vw[UO - BPS - 1 + i] = 127;
            }
        }
        for mbx in 0..mbw {
            let mbi = mby * mbw + mbx;
            let mut segment = 0usize;
            if update_map {
                segment = if br.bit(seg_prob[0]) == 0 { br.bit(seg_prob[1]) as usize } else { br.bit(seg_prob[2]) as usize + 2 };
            }
            let skip = if use_skip { br.bit(skip_p) } else { 0 };
            let i4 = br.bit(145) == 0;
            let mut ymode = 0usize;
            if !i4 {
                ymode = if br.bit(156) != 0 { if br.bit(128) != 0 { 1 } else { 3 } } else if br.bit(163) != 0 { 2 } else { 0 };
                for i in 0..4 {
                    intra_t[mbx * 4 + i] = ymode as u8;
                    intra_l[i] = ymode as u8;
                }
            } else {
                for y in 0..4 {
                    let mut lm = intra_l[y] as usize;
                    for x in 0..4 {
                        let pi = (intra_t[mbx * 4 + x] as usize * 10 + lm) * 9;
                        let pr = |k: usize| BMODE_PROBA[pi + k] as u32;
                        let m = if br.bit(pr(0)) == 0 {
                            0
                        } else if br.bit(pr(1)) == 0 {
                            1
                        } else if br.bit(pr(2)) == 0 {
                            2
                        } else if br.bit(pr(3)) == 0 {
                            if br.bit(pr(4)) == 0 { 3 } else if br.bit(pr(5)) == 0 { 4 } else { 5 }
                        } else if br.bit(pr(6)) == 0 {
                            6
                        } else if br.bit(pr(7)) == 0 {
                            7
                        } else if br.bit(pr(8)) == 0 {
                            8
                        } else {
                            9
                        };
                        intra_t[mbx * 4 + x] = m as u8;
                        modes[y * 4 + x] = m;
                        lm = m;
                    }
                    intra_l[y] = lm as u8;
                }
            }
            let uvmode = if br.bit(142) == 0 { 0 } else if br.bit(114) == 0 { 2 } else if br.bit(183) != 0 { 1 } else { 3 };

            coeffs.fill(0);
            let mut code_y = [0u8; 16];
            let mut code_uv = [0u8; 8];
            let mut any_nz = false;
            let q = seg[segment];
            let tok = &mut parts[tok_i];
            if skip == 0 {
                let (first, band_type);
                if !i4 {
                    let mut dc = [0i32; 16];
                    let ctx = (tnz_dc[mbx] + lnz_dc) as usize;
                    let nz = get_coeffs(tok, &proba, 1, ctx, q.y2dc, q.y2ac, 0, &mut dc);
                    let f = if nz > 0 { 1 } else { 0 };
                    tnz_dc[mbx] = f;
                    lnz_dc = f;
                    let mut tmp = [0i32; 16];
                    for i in 0..4 {
                        let (a0, a1, a2, a3) = (dc[i] + dc[12 + i], dc[4 + i] + dc[8 + i], dc[4 + i] - dc[8 + i], dc[i] - dc[12 + i]);
                        tmp[i] = a0 + a1;
                        tmp[8 + i] = a0 - a1;
                        tmp[4 + i] = a3 + a2;
                        tmp[12 + i] = a3 - a2;
                    }
                    for i in 0..4 {
                        let dcv = tmp[i * 4] + 3;
                        let (a0, a1, a2, a3) = (dcv + tmp[3 + i * 4], tmp[1 + i * 4] + tmp[2 + i * 4], tmp[1 + i * 4] - tmp[2 + i * 4], dcv - tmp[3 + i * 4]);
                        coeffs[(i * 4) * 16] = (a0 + a1) >> 3;
                        coeffs[(i * 4 + 1) * 16] = (a3 + a2) >> 3;
                        coeffs[(i * 4 + 2) * 16] = (a0 - a1) >> 3;
                        coeffs[(i * 4 + 3) * 16] = (a3 - a2) >> 3;
                    }
                    first = 1;
                    band_type = 0;
                } else {
                    first = 0;
                    band_type = 3;
                }
                for y in 0..4 {
                    let mut l = lnz_y[y];
                    for x in 0..4 {
                        let ctx = (l + tnz_y[mbx * 4 + x]) as usize;
                        let blk = y * 4 + x;
                        let nz = get_coeffs(tok, &proba, band_type, ctx, q.y1dc, q.y1ac, first, &mut coeffs[blk * 16..blk * 16 + 16]);
                        l = if nz > first { 1 } else { 0 };
                        tnz_y[mbx * 4 + x] = l;
                        code_y[blk] = if nz > 3 { 3 } else if nz > 1 { 2 } else if coeffs[blk * 16] != 0 { 1 } else { 0 };
                    }
                    lnz_y[y] = l;
                }
                for c in 0..2 {
                    for y in 0..2 {
                        let mut l = if c == 0 { lnz_u[y] } else { lnz_v[y] };
                        for x in 0..2 {
                            let tn = if c == 0 { &mut tnz_u } else { &mut tnz_v };
                            let ctx = (l + tn[mbx * 2 + x]) as usize;
                            let blk = 16 + c * 4 + y * 2 + x;
                            let nz = get_coeffs(tok, &proba, 2, ctx, q.uvdc, q.uvac, 0, &mut coeffs[blk * 16..blk * 16 + 16]);
                            l = if nz > 0 { 1 } else { 0 };
                            tn[mbx * 2 + x] = l;
                            code_uv[c * 4 + y * 2 + x] = if nz > 3 { 3 } else if nz > 1 { 2 } else if coeffs[blk * 16] != 0 { 1 } else { 0 };
                        }
                        if c == 0 {
                            lnz_u[y] = l;
                        } else {
                            lnz_v[y] = l;
                        }
                    }
                }
                any_nz = code_y.iter().any(|&v| v != 0) || code_uv.iter().any(|&v| v != 0);
            } else {
                lnz_y = [0; 4];
                for i in 0..4 {
                    tnz_y[mbx * 4 + i] = 0;
                }
                lnz_u = [0; 2];
                lnz_v = [0; 2];
                tnz_u[mbx * 2] = 0;
                tnz_u[mbx * 2 + 1] = 0;
                tnz_v[mbx * 2] = 0;
                tnz_v[mbx * 2 + 1] = 0;
                if !i4 {
                    tnz_dc[mbx] = 0;
                    lnz_dc = 0;
                }
            }
            mb_seg[mbi] = segment as u8;
            mb_i4[mbi] = i4;
            mb_inner[mbi] = i4 || any_nz;

            if mbx > 0 {
                for j in 0..17 {
                    let r = YO + j * BPS - BPS;
                    for k in 0..4 {
                        yw[r - 4 + k] = yw[r + 12 + k];
                    }
                }
                for j in 0..9 {
                    let r = UO + j * BPS - BPS;
                    for k in 0..4 {
                        uw[r - 4 + k] = uw[r + 4 + k];
                        vw[r - 4 + k] = vw[r + 4 + k];
                    }
                }
            }
            if mby > 0 {
                yw[YO - BPS..YO - BPS + 16].copy_from_slice(&top_y[mbx * 16..mbx * 16 + 16]);
                uw[UO - BPS..UO - BPS + 8].copy_from_slice(&top_u[mbx * 8..mbx * 8 + 8]);
                vw[UO - BPS..UO - BPS + 8].copy_from_slice(&top_v[mbx * 8..mbx * 8 + 8]);
            }
            if i4 {
                if mby > 0 {
                    for k in 0..4 {
                        yw[YO - BPS + 16 + k] = if mbx >= mbw - 1 { top_y[mbx * 16 + 15] } else { top_y[(mbx + 1) * 16 + k] };
                    }
                }
                for k in 0..4 {
                    let tr = yw[YO - BPS + 16 + k];
                    yw[YO + 3 * BPS + 16 + k] = tr;
                    yw[YO + 7 * BPS + 16 + k] = tr;
                    yw[YO + 11 * BPS + 16 + k] = tr;
                }
                for n in 0..16 {
                    let dst = YO + (n >> 2) * 4 * BPS + (n & 3) * 4;
                    pred4(&mut yw, dst, modes[n]);
                    if code_y[n] != 0 {
                        transform(&coeffs[n * 16..n * 16 + 16], &mut yw, dst);
                    }
                }
            } else {
                pred16(&mut yw, YO, 16, ymode, mbx, mby);
                for n in 0..16 {
                    if code_y[n] != 0 {
                        transform(&coeffs[n * 16..n * 16 + 16], &mut yw, YO + (n >> 2) * 4 * BPS + (n & 3) * 4);
                    }
                }
            }
            pred16(&mut uw, UO, 8, uvmode, mbx, mby);
            pred16(&mut vw, UO, 8, uvmode, mbx, mby);
            for n in 0..4 {
                let o = UO + (n >> 1) * 4 * BPS + (n & 1) * 4;
                if code_uv[n] != 0 {
                    transform(&coeffs[(16 + n) * 16..(17 + n) * 16], &mut uw, o);
                }
                if code_uv[4 + n] != 0 {
                    transform(&coeffs[(20 + n) * 16..(21 + n) * 16], &mut vw, o);
                }
            }
            if mby < mbh - 1 {
                top_y[mbx * 16..mbx * 16 + 16].copy_from_slice(&yw[YO + 15 * BPS..YO + 15 * BPS + 16]);
                top_u[mbx * 8..mbx * 8 + 8].copy_from_slice(&uw[UO + 7 * BPS..UO + 7 * BPS + 8]);
                top_v[mbx * 8..mbx * 8 + 8].copy_from_slice(&vw[UO + 7 * BPS..UO + 7 * BPS + 8]);
            }
            for j in 0..16 {
                let o = (mby * 16 + j) * ys + mbx * 16;
                yp[o..o + 16].copy_from_slice(&yw[YO + j * BPS..YO + j * BPS + 16]);
            }
            for j in 0..8 {
                let o = (mby * 8 + j) * uvs + mbx * 8;
                up[o..o + 8].copy_from_slice(&uw[UO + j * BPS..UO + j * BPS + 8]);
                vp[o..o + 8].copy_from_slice(&vw[UO + j * BPS..UO + j * BPS + 8]);
            }
        }
    }

    if filter_type > 0 {
        for mby in 0..mbh {
            for mbx in 0..mbw {
                let mbi = mby * mbw + mbx;
                let (s, i4) = (mb_seg[mbi] as usize, mb_i4[mbi] as usize);
                let limit = f_limit[s][i4];
                if limit == 0 {
                    continue;
                }
                let (il, hev) = (f_ilevel[s][i4], f_hev[s][i4]);
                let inner = mb_inner[mbi];
                let yo = mby * 16 * ys + mbx * 16;
                let uo = mby * 8 * uvs + mbx * 8;
                if filter_type == 1 {
                    if mbx > 0 {
                        simple_loop(&mut yp, yo, 1, ys, 16, limit + 4);
                    }
                    if inner {
                        for k in [4, 8, 12] {
                            simple_loop(&mut yp, yo + k, 1, ys, 16, limit);
                        }
                    }
                    if mby > 0 {
                        simple_loop(&mut yp, yo, ys, 1, 16, limit + 4);
                    }
                    if inner {
                        for k in [4, 8, 12] {
                            simple_loop(&mut yp, yo + k * ys, ys, 1, 16, limit);
                        }
                    }
                } else {
                    if mbx > 0 {
                        complex_loop(&mut yp, yo, 1, ys, 16, limit + 4, il, hev, true);
                        complex_loop(&mut up, uo, 1, uvs, 8, limit + 4, il, hev, true);
                        complex_loop(&mut vp, uo, 1, uvs, 8, limit + 4, il, hev, true);
                    }
                    if inner {
                        for k in [4, 8, 12] {
                            complex_loop(&mut yp, yo + k, 1, ys, 16, limit, il, hev, false);
                        }
                        complex_loop(&mut up, uo + 4, 1, uvs, 8, limit, il, hev, false);
                        complex_loop(&mut vp, uo + 4, 1, uvs, 8, limit, il, hev, false);
                    }
                    if mby > 0 {
                        complex_loop(&mut yp, yo, ys, 1, 16, limit + 4, il, hev, true);
                        complex_loop(&mut up, uo, uvs, 1, 8, limit + 4, il, hev, true);
                        complex_loop(&mut vp, uo, uvs, 1, 8, limit + 4, il, hev, true);
                    }
                    if inner {
                        for k in [4, 8, 12] {
                            complex_loop(&mut yp, yo + k * ys, ys, 1, 16, limit, il, hev, false);
                        }
                        complex_loop(&mut up, uo + 4 * uvs, uvs, 1, 8, limit, il, hev, false);
                        complex_loop(&mut vp, uo + 4 * uvs, uvs, 1, 8, limit, il, hev, false);
                    }
                }
            }
        }
    }
    Some((yp, up, vp, ys, uvs))
}

#[allow(clippy::too_many_arguments)]
fn get_coeffs(br: &mut BoolDec, proba: &[u8; 1056], typ: usize, ctx: usize, dcq: i32, acq: i32, mut n: usize, out: &mut [i32]) -> usize {
    let mut pb = ((typ * 8 + BANDS[n]) * 3 + ctx) * 11;
    while n < 16 {
        if br.bit(proba[pb] as u32) == 0 {
            return n;
        }
        while br.bit(proba[pb + 1] as u32) == 0 {
            n += 1;
            pb = (typ * 8 + BANDS[n]) * 3 * 11;
            if n == 16 {
                return 16;
            }
        }
        let next_band = (typ * 8 + BANDS[n + 1]) * 3;
        let v;
        if br.bit(proba[pb + 2] as u32) == 0 {
            v = 1;
            pb = (next_band + 1) * 11;
        } else {
            v = large_value(br, proba, pb);
            pb = (next_band + 2) * 11;
        }
        let sv = if br.bit(128) != 0 { -v } else { v };
        out[ZIGZAG[n]] = sv * if n > 0 { acq } else { dcq };
        n += 1;
    }
    16
}

fn large_value(br: &mut BoolDec, p: &[u8; 1056], pb: usize) -> i32 {
    let pr = |k: usize| p[pb + k] as u32;
    if br.bit(pr(3)) == 0 {
        if br.bit(pr(4)) == 0 { 2 } else { 3 + br.bit(pr(5)) as i32 }
    } else if br.bit(pr(6)) == 0 {
        if br.bit(pr(7)) == 0 {
            5 + br.bit(159) as i32
        } else {
            let v = 7 + 2 * br.bit(165) as i32;
            v + br.bit(145) as i32
        }
    } else {
        let bit1 = br.bit(pr(8)) as usize;
        let bit0 = br.bit(pr(9 + bit1)) as usize;
        let cat = 2 * bit1 + bit0;
        let mut v = 0i32;
        for &t in CAT3456[cat] {
            v = 2 * v + br.bit(t) as i32;
        }
        v + 3 + (8 << cat)
    }
}

fn transform(c: &[i32], buf: &mut [u8], dst: usize) {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let (i0, i4, i8, i12) = (c[i], c[4 + i], c[8 + i], c[12 + i]);
        let (a, b) = (i0 + i8, i0 - i8);
        let cc = ((i4 * 35468) >> 16) - (((i12 * 20091) >> 16) + i12);
        let dd = (((i4 * 20091) >> 16) + i4) + ((i12 * 35468) >> 16);
        t[i * 4] = a + dd;
        t[i * 4 + 1] = b + cc;
        t[i * 4 + 2] = b - cc;
        t[i * 4 + 3] = a - dd;
    }
    for i in 0..4 {
        let dcv = t[i] + 4;
        let (a, b) = (dcv + t[8 + i], dcv - t[8 + i]);
        let cc = ((t[4 + i] * 35468) >> 16) - (((t[12 + i] * 20091) >> 16) + t[12 + i]);
        let dd = (((t[4 + i] * 20091) >> 16) + t[4 + i]) + ((t[12 + i] * 35468) >> 16);
        let o = dst + i * BPS;
        buf[o] = clip8(buf[o] as i32 + ((a + dd) >> 3)) as u8;
        buf[o + 1] = clip8(buf[o + 1] as i32 + ((b + cc) >> 3)) as u8;
        buf[o + 2] = clip8(buf[o + 2] as i32 + ((b - cc) >> 3)) as u8;
        buf[o + 3] = clip8(buf[o + 3] as i32 + ((a - dd) >> 3)) as u8;
    }
}

fn pred16(b: &mut [u8], o: usize, size: usize, mode: usize, mbx: usize, mby: usize) {
    match mode {
        0 => {
            let shift = if size == 16 { 3 } else { 2 };
            let mut sum = 0i32;
            let v = if mbx > 0 && mby > 0 {
                for j in 0..size {
                    sum += b[o - 1 + j * BPS] as i32 + b[o + j - BPS] as i32;
                }
                (sum + size as i32) >> (shift + 2)
            } else if mbx > 0 {
                for j in 0..size {
                    sum += b[o - 1 + j * BPS] as i32;
                }
                (sum + size as i32 / 2) >> (shift + 1)
            } else if mby > 0 {
                for j in 0..size {
                    sum += b[o + j - BPS] as i32;
                }
                (sum + size as i32 / 2) >> (shift + 1)
            } else {
                0x80
            };
            for j in 0..size {
                for i in 0..size {
                    b[o + j * BPS + i] = v as u8;
                }
            }
        }
        1 => {
            let tl = b[o - BPS - 1] as i32;
            for j in 0..size {
                let l = b[o + j * BPS - 1] as i32 - tl;
                for i in 0..size {
                    b[o + j * BPS + i] = clip8(b[o - BPS + i] as i32 + l) as u8;
                }
            }
        }
        2 => {
            for j in 0..size {
                for i in 0..size {
                    b[o + j * BPS + i] = b[o - BPS + i];
                }
            }
        }
        _ => {
            for j in 0..size {
                let l = b[o + j * BPS - 1];
                for i in 0..size {
                    b[o + j * BPS + i] = l;
                }
            }
        }
    }
}

fn avg3(a: i32, b: i32, c: i32) -> i32 {
    (a + 2 * b + c + 2) >> 2
}
fn avg2i(a: i32, b: i32) -> i32 {
    (a + b + 1) >> 1
}

fn pred4(b: &mut [u8], o: usize, mode: usize) {
    let top: [i32; 8] = std::array::from_fn(|i| b[o - BPS + i] as i32);
    let x = b[o - BPS - 1] as i32;
    let (i, j, k, l) = (b[o - 1] as i32, b[o - 1 + BPS] as i32, b[o - 1 + 2 * BPS] as i32, b[o - 1 + 3 * BPS] as i32);
    let [a, bb, c, d, e, f, g, h] = top;
    let mut r = [[0i32; 4]; 4];
    match mode {
        0 => {
            let mut dc = 4;
            for n in 0..4 {
                dc += top[n] + b[o - 1 + n * BPS] as i32;
            }
            dc >>= 3;
            r = [[dc; 4]; 4];
        }
        1 => {
            for y in 0..4 {
                for xx in 0..4 {
                    r[y][xx] = clip8(top[xx] + b[o - 1 + y * BPS] as i32 - x);
                }
            }
        }
        2 => {
            let v = [avg3(x, a, bb), avg3(a, bb, c), avg3(bb, c, d), avg3(c, d, e)];
            for row in r.iter_mut() {
                *row = v;
            }
        }
        3 => {
            let v = [avg3(x, i, j), avg3(i, j, k), avg3(j, k, l), avg3(k, l, l)];
            for (y, row) in r.iter_mut().enumerate() {
                *row = [v[y]; 4];
            }
        }
        4 => {
            r[3][0] = avg3(j, k, l);
            r[3][1] = avg3(i, j, k);
            r[2][0] = r[3][1];
            r[3][2] = avg3(x, i, j);
            r[2][1] = r[3][2];
            r[1][0] = r[3][2];
            r[3][3] = avg3(a, x, i);
            r[2][2] = r[3][3];
            r[1][1] = r[3][3];
            r[0][0] = r[3][3];
            r[2][3] = avg3(bb, a, x);
            r[1][2] = r[2][3];
            r[0][1] = r[2][3];
            r[1][3] = avg3(c, bb, a);
            r[0][2] = r[1][3];
            r[0][3] = avg3(d, c, bb);
        }
        5 => {
            r[0][0] = avg2i(x, a);
            r[2][1] = r[0][0];
            r[0][1] = avg2i(a, bb);
            r[2][2] = r[0][1];
            r[0][2] = avg2i(bb, c);
            r[2][3] = r[0][2];
            r[0][3] = avg2i(c, d);
            r[3][0] = avg3(k, j, i);
            r[2][0] = avg3(j, i, x);
            r[1][0] = avg3(i, x, a);
            r[3][1] = r[1][0];
            r[1][1] = avg3(x, a, bb);
            r[3][2] = r[1][1];
            r[1][2] = avg3(a, bb, c);
            r[3][3] = r[1][2];
            r[1][3] = avg3(bb, c, d);
        }
        6 => {
            r[0][0] = avg3(a, bb, c);
            r[0][1] = avg3(bb, c, d);
            r[1][0] = r[0][1];
            r[0][2] = avg3(c, d, e);
            r[1][1] = r[0][2];
            r[2][0] = r[0][2];
            r[0][3] = avg3(d, e, f);
            r[1][2] = r[0][3];
            r[2][1] = r[0][3];
            r[3][0] = r[0][3];
            r[1][3] = avg3(e, f, g);
            r[2][2] = r[1][3];
            r[3][1] = r[1][3];
            r[2][3] = avg3(f, g, h);
            r[3][2] = r[2][3];
            r[3][3] = avg3(g, h, h);
        }
        7 => {
            r[0][0] = avg2i(a, bb);
            r[0][1] = avg2i(bb, c);
            r[2][0] = r[0][1];
            r[0][2] = avg2i(c, d);
            r[2][1] = r[0][2];
            r[0][3] = avg2i(d, e);
            r[2][2] = r[0][3];
            r[1][0] = avg3(a, bb, c);
            r[1][1] = avg3(bb, c, d);
            r[3][0] = r[1][1];
            r[1][2] = avg3(c, d, e);
            r[3][1] = r[1][2];
            r[1][3] = avg3(d, e, f);
            r[3][2] = r[1][3];
            r[2][3] = avg3(e, f, g);
            r[3][3] = avg3(f, g, h);
        }
        8 => {
            r[0][0] = avg2i(i, x);
            r[1][2] = r[0][0];
            r[1][0] = avg2i(j, i);
            r[2][2] = r[1][0];
            r[2][0] = avg2i(k, j);
            r[3][2] = r[2][0];
            r[3][0] = avg2i(l, k);
            r[0][3] = avg3(a, bb, c);
            r[0][2] = avg3(x, a, bb);
            r[0][1] = avg3(i, x, a);
            r[1][3] = r[0][1];
            r[1][1] = avg3(j, i, x);
            r[2][3] = r[1][1];
            r[2][1] = avg3(k, j, i);
            r[3][3] = r[2][1];
            r[3][1] = avg3(l, k, j);
        }
        _ => {
            r[0][0] = avg2i(i, j);
            r[0][2] = avg2i(j, k);
            r[1][0] = r[0][2];
            r[1][2] = avg2i(k, l);
            r[2][0] = r[1][2];
            r[0][1] = avg3(i, j, k);
            r[0][3] = avg3(j, k, l);
            r[1][1] = r[0][3];
            r[1][3] = avg3(k, l, l);
            r[2][1] = r[1][3];
            r[2][2] = l;
            r[2][3] = l;
            r[3][0] = l;
            r[3][1] = l;
            r[3][2] = l;
            r[3][3] = l;
        }
    }
    for y in 0..4 {
        for xx in 0..4 {
            b[o + y * BPS + xx] = r[y][xx] as u8;
        }
    }
}

fn sclip1(v: i32) -> i32 {
    v.clamp(-128, 127)
}
fn sclip2(v: i32) -> i32 {
    v.clamp(-16, 15)
}

fn filter2(p: &mut [u8], i: usize, step: usize) {
    let (p1, p0, q0, q1) = (p[i - 2 * step] as i32, p[i - step] as i32, p[i] as i32, p[i + step] as i32);
    let a = 3 * (q0 - p0) + sclip1(p1 - q1);
    let (a1, a2) = (sclip2((a + 4) >> 3), sclip2((a + 3) >> 3));
    p[i - step] = clip8(p0 + a2) as u8;
    p[i] = clip8(q0 - a1) as u8;
}

fn simple_loop(p: &mut [u8], mut o: usize, hs: usize, vs: usize, size: usize, thresh: i32) {
    let t2 = 2 * thresh + 1;
    for _ in 0..size {
        let (p1, p0, q0, q1) = (p[o - 2 * hs] as i32, p[o - hs] as i32, p[o] as i32, p[o + hs] as i32);
        if 4 * (p0 - q0).abs() + (p1 - q1).abs() <= t2 {
            filter2(p, o, hs);
        }
        o += vs;
    }
}

#[allow(clippy::too_many_arguments)]
fn complex_loop(p: &mut [u8], mut o: usize, hs: usize, vs: usize, size: usize, thresh: i32, ith: i32, hev_t: i32, mb_edge: bool) {
    let t2 = 2 * thresh + 1;
    for _ in 0..size {
        let g = |k: isize| p[(o as isize + k * hs as isize) as usize] as i32;
        let (p3, p2, p1, p0, q0, q1, q2, q3) = (g(-4), g(-3), g(-2), g(-1), g(0), g(1), g(2), g(3));
        let skip = 4 * (p0 - q0).abs() + (p1 - q1).abs() > t2
            || (p3 - p2).abs() > ith
            || (p2 - p1).abs() > ith
            || (p1 - p0).abs() > ith
            || (q3 - q2).abs() > ith
            || (q2 - q1).abs() > ith
            || (q1 - q0).abs() > ith;
        if !skip {
            let hev = (p1 - p0).abs() > hev_t || (q1 - q0).abs() > hev_t;
            if hev {
                filter2(p, o, hs);
            } else if mb_edge {
                let a = sclip1(3 * (q0 - p0) + sclip1(p1 - q1));
                let (a1, a2, a3) = ((27 * a + 63) >> 7, (18 * a + 63) >> 7, (9 * a + 63) >> 7);
                p[o - 3 * hs] = clip8(p2 + a3) as u8;
                p[o - 2 * hs] = clip8(p1 + a2) as u8;
                p[o - hs] = clip8(p0 + a1) as u8;
                p[o] = clip8(q0 - a1) as u8;
                p[o + hs] = clip8(q1 - a2) as u8;
                p[o + 2 * hs] = clip8(q2 - a3) as u8;
            } else {
                let a = 3 * (q0 - p0);
                let (a1, a2) = (sclip2((a + 4) >> 3), sclip2((a + 3) >> 3));
                let a3 = (a1 + 1) >> 1;
                p[o - 2 * hs] = clip8(p1 + a3) as u8;
                p[o - hs] = clip8(p0 + a2) as u8;
                p[o] = clip8(q0 - a1) as u8;
                p[o + hs] = clip8(q1 - a3) as u8;
            }
        }
        o += vs;
    }
}

/// WebP still picture or animation (ANMF frames become an `anim::Anim`).
pub fn decode_pic(d: &[u8]) -> Option<super::Picture> {
    use super::anim::{Anim, Dispose, Frame, Src};
    if d.len() < 30 || &d[0..4] != b"RIFF" || &d[8..12] != b"WEBP" || &d[12..16] != b"VP8X" || d[20] & 0x02 == 0 {
        return decode(d).map(|i| super::Picture::still("WEBP", i));
    }
    let (w, h) = (le24(d, 24) + 1, le24(d, 27) + 1);
    if (w as u64 * h as u64) > max_pixels() {
        return None;
    }
    // a canvas too large to play: the first frame as a still picture, without the canvas
    if !super::anim::playable(w, h) {
        return decode(d).map(|i| super::Picture::still("WEBP", i));
    }
    let mut frames = Vec::new();
    let end = d.len().min(8 + le32(d, 4) as usize);
    let mut p = 12usize;
    while p + 8 <= end {
        let size = (le32(d, p + 4) as usize).min(d.len() - p - 8);
        let body = p + 8;
        if &d[p..p + 4] == b"ANMF" && size >= 16 {
            let fl = d[body + 15];
            let sub = &d[body + 16..body + size];
            let mut file = b"RIFF".to_vec();
            file.extend_from_slice(&((sub.len() + 4) as u32).to_le_bytes());
            file.extend_from_slice(b"WEBP");
            file.extend_from_slice(sub);
            let (fx, fy, fw, fh) = (le24(d, body) * 2, le24(d, body + 3) * 2, le24(d, body + 6) + 1, le24(d, body + 9) + 1);
            // frames must lie inside the canvas (the WebP specification requires it)
            if fx + fw <= w && fy + fh <= h {
                frames.push(Frame {
                    x: fx,
                    y: fy,
                    w: fw,
                    h: fh,
                    delay_ms: (le24(d, body + 12) as u32).max(20),
                    dispose: if fl & 1 != 0 { Dispose::Clear } else { Dispose::None },
                    blend: fl & 2 == 0,
                    src: Src::Webp(file),
                });
            }
        }
        p = body + size + (size & 1);
    }
    if frames.is_empty() {
        return None;
    }
    let n = frames.len();
    let mut a = Anim::new(w, h, frames)?;
    let mut pic = super::Picture::still("WEBP", a.goto(0).clone());
    if n > 1 && super::anim::playable(w, h) {
        pic.detail = format!("{} frames", n);
        pic.anim = Some(a);
    }
    Some(pic)
}
