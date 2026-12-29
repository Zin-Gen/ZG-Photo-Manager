// JPEG decoder: baseline, extended sequential and progressive Huffman (8-bit), 1/3/4 components, any sampling,
// restart intervals, JFIF/Adobe colour handling (YCbCr, RGB, CMYK, YCCK). Accurate integer IDCT ("islow" of the
// IJG reference) and triangle-filter chroma upsampling. IDCT and colour conversion run on all cores.
use super::{be16, clamp8, exif, Image, max_pixels};

const ZIG: [usize; 80] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 63,
];

#[derive(Clone)]
struct Huff {
    max_code: [i32; 18],
    min_code: [i32; 18],
    val_ptr: [i32; 18],
    vals: Vec<u8>,
    fast: Vec<u16>,
}

struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    bw: usize,
    bh: usize,
    cw: usize,
    ch: usize,
    sw: usize,
    sh: usize,
    coef: Vec<i16>,
    pred: i32,
    plane: Vec<u8>,
}

fn is_sof(m: u8) -> bool {
    (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC
}

/// Size and EXIF orientation (when it comes before the frame header).
pub fn info(d: &[u8]) -> Option<(u32, u32, u32)> {
    if d.len() < 4 || d[0] != 0xFF || d[1] != 0xD8 {
        return None;
    }
    let mut orient = 1;
    let mut p = 2;
    while p + 4 <= d.len() {
        if d[p] != 0xFF {
            p += 1;
            continue;
        }
        let m = d[p + 1];
        if m == 0xFF {
            p += 1;
            continue;
        }
        if m == 0 || m == 1 || (0xD0..=0xD8).contains(&m) {
            p += 2;
            continue;
        }
        if m == 0xD9 || m == 0xDA {
            return None;
        }
        let len = be16(d, p + 2) as usize;
        if len < 2 || p + 2 + len > d.len() {
            return None;
        }
        if is_sof(m) {
            if len < 8 {
                return None;
            }
            let (h, w) = (be16(d, p + 5), be16(d, p + 7));
            return if w > 0 && h > 0 { Some((w, h, orient)) } else { None };
        }
        if m == 0xE1 && len >= 14 && &d[p + 4..p + 9] == b"Exif\0" {
            let o = exif::orientation(&d[p + 10..p + 2 + len]);
            if o > 1 {
                orient = o;
            }
        }
        p += 2 + len;
    }
    None
}

pub fn orientation(d: &[u8]) -> u32 {
    info(d).map(|i| i.2).unwrap_or(1)
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: i32,
    marker: bool,
    /// bytes handed out as zeros after the data ended (a marker or the end of the file)
    zeros: u32,
}

impl<'a> Bits<'a> {
    fn fill(&mut self) {
        while self.cnt <= 24 {
            let mut b = 0u32;
            if self.marker {
                self.zeros += 1;
            } else {
                if self.pos >= self.d.len() {
                    self.marker = true;
                } else {
                    b = self.d[self.pos] as u32;
                    self.pos += 1;
                    if b == 0xFF {
                        while self.pos < self.d.len() && self.d[self.pos] == 0xFF {
                            self.pos += 1;
                        }
                        if self.pos >= self.d.len() {
                            self.marker = true;
                            b = 0;
                        } else if self.d[self.pos] == 0 {
                            self.pos += 1;
                        } else {
                            self.marker = true;
                            self.pos -= 1;
                            b = 0;
                        }
                    }
                }
            }
            self.buf |= b << (24 - self.cnt);
            self.cnt += 8;
        }
    }
    #[inline]
    fn get(&mut self, n: i32) -> i32 {
        if n == 0 {
            return 0;
        }
        if self.cnt < n {
            self.fill();
        }
        let v = (self.buf >> (32 - n)) as i32;
        self.buf <<= n;
        self.cnt -= n;
        v
    }
    #[inline]
    fn sym(&mut self, t: &Huff) -> i32 {
        if self.cnt < 16 {
            self.fill();
        }
        let f = t.fast[(self.buf >> 23) as usize];
        if f != 0 {
            let l = (f >> 8) as i32;
            self.buf <<= l;
            self.cnt -= l;
            return (f & 255) as i32;
        }
        let c16 = (self.buf >> 16) as i32;
        for l in 10..=16 {
            let c = c16 >> (16 - l);
            if c <= t.max_code[l] {
                self.buf <<= l;
                self.cnt -= l as i32;
                let i = t.val_ptr[l] + c - t.min_code[l];
                return if i >= 0 && (i as usize) < t.vals.len() { t.vals[i as usize] as i32 } else { 0 };
            }
        }
        self.buf <<= 16;
        self.cnt -= 16;
        0
    }
    fn reset(&mut self) {
        self.buf = 0;
        self.cnt = 0;
    }
}

#[inline]
fn extend(v: i32, s: i32) -> i32 {
    if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
}

fn build(counts: &[u8], vals: Vec<u8>) -> Huff {
    let mut h = Huff { max_code: [0; 18], min_code: [0; 18], val_ptr: [0; 18], vals, fast: vec![0; 512] };
    let (mut code, mut k) = (0i32, 0usize);
    for len in 1..=16 {
        h.val_ptr[len] = k as i32;
        h.min_code[len] = code;
        for _ in 0..counts[len - 1] {
            if k >= h.vals.len() {
                break;
            }
            if len <= 9 {
                let first = (code << (9 - len)) as usize;
                let n = 1usize << (9 - len);
                for j in 0..n {
                    if first + j < 512 {
                        h.fast[first + j] = ((len as u16) << 8) | h.vals[k] as u16;
                    }
                }
            }
            k += 1;
            code += 1;
        }
        h.max_code[len] = if counts[len - 1] > 0 { code - 1 } else { -1 };
        code <<= 1;
    }
    h.max_code[17] = i32::MAX;
    h
}

pub fn decode(d: &[u8]) -> Option<Image> {
    decode_opts(d, false)
}

/// `dc_only`: 1/8 size from the DC coefficients only (no IDCT) — very fast, for thumbnails.
pub fn decode_opts(d: &[u8], dc_only: bool) -> Option<Image> {
    decode_inner(d, dc_only, Keep::Pixels).and_then(|r| r.0)
}

/// One component's quantized DCT coefficients (for the duplicate analysis).
pub struct CoefComp {
    pub h: usize,
    pub v: usize,
    /// blocks across and down (whole MCUs), samples across and down
    pub bw: usize,
    pub bh: usize,
    pub sw: usize,
    pub sh: usize,
    /// `bw × bh` blocks of 64 coefficients, natural order
    pub coef: Vec<i16>,
    /// dequantization table, natural order
    pub q: [u16; 64],
}

/// The DCT coefficients of a JPEG. `mode`: 0 grey, 1 RGB, 2 YCbCr (CMYK files give none).
pub struct Coefs {
    pub w: usize,
    pub h: usize,
    pub hmax: usize,
    pub vmax: usize,
    pub mode: u8,
    pub orient: u32,
    pub comps: Vec<CoefComp>,
}

#[derive(Clone, Copy, PartialEq)]
enum Keep {
    Pixels,
    Coefs,
    Both,
}

/// The coefficients only (the pixels are not made: the GPU makes them).
pub fn decode_coefs(d: &[u8]) -> Option<Coefs> {
    decode_inner(d, false, Keep::Coefs).and_then(|r| r.1)
}

/// The pixels and the coefficients, from one decoding.
pub fn decode_with_coefs(d: &[u8]) -> Option<(Image, Option<Coefs>)> {
    decode_inner(d, false, Keep::Both).and_then(|r| r.0.map(|i| (i, r.1)))
}

fn decode_inner(d: &[u8], dc_only: bool, keep: Keep) -> Option<(Option<Image>, Option<Coefs>)> {
    let (w, h, _) = info(d)?;
    let (w, h) = (w as usize, h as usize);
    // over the limit only at 1/8 (DC coefficients), which still keeps 2 bytes per pixel and channel meanwhile
    if (w as u64 * h as u64) > max_pixels() && !(dc_only && (w as u64 * h as u64) <= 4 * max_pixels()) {
        return None;
    }
    let mut qt: [Option<[u16; 64]>; 4] = [None; 4];
    let mut dct: [Option<Huff>; 4] = [None, None, None, None];
    let mut act: [Option<Huff>; 4] = [None, None, None, None];
    let mut comps: Vec<Comp> = Vec::new();
    let (mut progressive, mut frame_seen, mut any_scan) = (false, false, false);
    let (mut restart, mut adobe, mut jfif) = (0usize, -1i32, false);
    let (mut hmax, mut vmax, mut mcus_x, mut mcus_y) = (1usize, 1usize, 0usize, 0usize);
    let mut p = 2usize;
    let mut scans = 0usize;
    while p + 2 <= d.len() {
        if d[p] != 0xFF {
            p += 1;
            continue;
        }
        let m = d[p + 1];
        if m == 0xFF {
            p += 1;
            continue;
        }
        if m == 0 || m == 1 || (0xD0..=0xD8).contains(&m) {
            p += 2;
            continue;
        }
        if m == 0xD9 || p + 4 > d.len() {
            break;
        }
        let len = be16(d, p + 2) as usize;
        if len < 2 {
            return None;
        }
        let seg = p + 4;
        let end = d.len().min(p + 2 + len);
        match m {
            0xDB => {
                let mut q = seg;
                while q < end {
                    let (pq, tq) = (d[q] >> 4, (d[q] & 15) as usize);
                    q += 1;
                    if tq > 3 {
                        return None;
                    }
                    let mut t = [0u16; 64];
                    for &z in ZIG.iter().take(64) {
                        if pq == 0 {
                            if q >= end {
                                break;
                            }
                            t[z] = d[q] as u16;
                            q += 1;
                        } else {
                            if q + 1 >= end {
                                break;
                            }
                            t[z] = be16(d, q) as u16;
                            q += 2;
                        }
                    }
                    qt[tq] = Some(t);
                }
            }
            0xC4 => {
                let mut q = seg;
                while q + 17 <= end {
                    let (tc, th) = (d[q] >> 4, (d[q] & 15) as usize);
                    q += 1;
                    let counts = &d[q..q + 16];
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    q += 16;
                    if total > 256 || q + total > end || th > 3 || tc > 1 {
                        return None;
                    }
                    let t = build(counts, d[q..q + total].to_vec());
                    q += total;
                    if tc == 0 {
                        dct[th] = Some(t);
                    } else {
                        act[th] = Some(t);
                    }
                }
            }
            0xDD => {
                if end - seg >= 2 {
                    restart = be16(d, seg) as usize;
                }
            }
            0xEE => {
                if end - seg >= 12 && &d[seg..seg + 5] == b"Adobe" {
                    adobe = d[seg + 11] as i32;
                }
            }
            0xE0 => {
                if end - seg >= 5 && &d[seg..seg + 4] == b"JFIF" {
                    jfif = true;
                }
            }
            0xDA => {
                if !frame_seen {
                    return None;
                }
                let ns = d[seg] as usize;
                if !(1..=4).contains(&ns) || seg + 1 + ns * 2 + 3 > end {
                    return None;
                }
                let mut sc = Vec::new();
                for i in 0..ns {
                    let (id, tt) = (d[seg + 1 + i * 2], d[seg + 2 + i * 2]);
                    let ci = comps.iter().position(|c| c.id == id)?;
                    comps[ci].td = (tt >> 4) as usize;
                    comps[ci].ta = (tt & 15) as usize;
                    if comps[ci].td > 3 || comps[ci].ta > 3 {
                        return None;
                    }
                    sc.push(ci);
                }
                let (mut ss, mut se) = (d[seg + 1 + ns * 2] as usize, d[seg + 2 + ns * 2] as usize);
                let ahl = d[seg + 3 + ns * 2];
                let (mut ah, mut al) = ((ahl >> 4) as i32, (ahl & 15) as i32);
                if !progressive {
                    ss = 0;
                    se = 63;
                    ah = 0;
                    al = 0;
                }
                if ss > se || se > 63 || al > 13 {
                    return None;
                }
                // real progressive files have a few dozen scans; thousands of empty ones only burn time
                scans += 1;
                if scans > 1000 {
                    break;
                }
                if dc_only && progressive && ss > 0 {
                    // 1/8 size needs the DC coefficients only: AC scans are skipped, not decoded
                    let mut q = end;
                    while q + 1 < d.len() && !(d[q] == 0xFF && d[q + 1] != 0 && d[q + 1] != 0xFF && !(0xD0..=0xD7).contains(&d[q + 1])) {
                        q += 1;
                    }
                    any_scan = true;
                    p = q;
                    continue;
                }
                let mut br = Bits { d, pos: end, buf: 0, cnt: 0, marker: false, zeros: 0 };
                let sp = ScanParams { prog: progressive, ss, se, ah, al, ri: restart, mcus_x, mcus_y };
                decode_scan(&mut br, &mut comps, &sc, &dct, &act, &sp);
                any_scan = true;
                p = br.pos;
                continue;
            }
            _ if is_sof(m) => {
                if !(m == 0xC0 || m == 0xC1 || m == 0xC2) || frame_seen || d[seg] != 8 {
                    return None; // lossless / arithmetic / hierarchical / 12-bit: not supported
                }
                progressive = m == 0xC2;
                let nc = d[seg + 5] as usize;
                if (nc != 1 && nc != 3 && nc != 4) || seg + 6 + nc * 3 > end {
                    return None;
                }
                for i in 0..nc {
                    let b = seg + 6 + i * 3;
                    let c = Comp {
                        id: d[b],
                        h: (d[b + 1] >> 4) as usize,
                        v: (d[b + 1] & 15) as usize,
                        tq: d[b + 2] as usize,
                        td: 0,
                        ta: 0,
                        bw: 0,
                        bh: 0,
                        cw: 0,
                        ch: 0,
                        sw: 0,
                        sh: 0,
                        coef: Vec::new(),
                        pred: 0,
                        plane: Vec::new(),
                    };
                    if !(1..=4).contains(&c.h) || !(1..=4).contains(&c.v) || c.tq > 3 {
                        return None;
                    }
                    hmax = hmax.max(c.h);
                    vmax = vmax.max(c.v);
                    comps.push(c);
                }
                mcus_x = w.div_ceil(8 * hmax);
                mcus_y = h.div_ceil(8 * vmax);
                // every block takes at least one bit of the first scan: more blocks than bits is a header lie
                let blocks: u64 = comps.iter().map(|c| (mcus_x * c.h * mcus_y * c.v) as u64).sum();
                if blocks > (1 << 20).max(8 * d.len() as u64) {
                    return None;
                }
                let mut mem = 0u64;
                for c in comps.iter_mut() {
                    c.bw = mcus_x * c.h;
                    c.bh = mcus_y * c.v;
                    c.sw = (w * c.h).div_ceil(hmax);
                    c.sh = (h * c.v).div_ceil(vmax);
                    c.cw = c.sw.div_ceil(8);
                    c.ch = c.sh.div_ceil(8);
                    mem += (c.bw * c.bh * 128) as u64;
                }
                if mem > 6_000_000_000 {
                    return None;
                }
                for c in comps.iter_mut() {
                    c.coef = super::zeroed(c.bw * c.bh * 64)?;
                }
                frame_seen = true;
            }
            _ => {}
        }
        p += 2 + len;
    }
    if !frame_seen || !any_scan {
        return None;
    }
    let coefs = if keep != Keep::Pixels && comps.len() != 4 {
        let n = comps.len();
        let rgb = n == 3 && !jfif && if adobe >= 0 { adobe == 0 } else { comps[0].id == b'R' && comps[1].id == b'G' && comps[2].id == b'B' };
        let mode = if n == 1 { 0 } else if rgb { 1 } else { 2 };
        let take = keep == Keep::Coefs;
        let cc = comps
            .iter_mut()
            .map(|c| CoefComp { h: c.h, v: c.v, bw: c.bw, bh: c.bh, sw: c.sw, sh: c.sh, coef: if take { std::mem::take(&mut c.coef) } else { c.coef.clone() }, q: qt[c.tq].unwrap_or([1u16; 64]) })
            .collect();
        Some(Coefs { w, h, hmax, vmax, mode, orient: orientation(d), comps: cc })
    } else {
        None
    };
    if keep == Keep::Coefs {
        return Some((None, coefs));
    }
    let threads = super::threads_for(if dc_only { w * h / 64 } else { w * h }, 32);
    let (w, h, full): (usize, usize, Vec<Vec<u8>>) = if dc_only {
        let (w8, h8) = (w.div_ceil(8), h.div_ceil(8));
        let full = comps
            .iter()
            .map(|c| {
                let q0 = qt[c.tq].map(|q| q[0]).unwrap_or(1) as i32;
                let mut p = vec![0u8; w8 * h8];
                for y in 0..h8 {
                    let by = (y * c.v / vmax).min(c.bh - 1);
                    for x in 0..w8 {
                        let bx = (x * c.h / hmax).min(c.bw - 1);
                        p[y * w8 + x] = clamp8(c.coef[(by * c.bw + bx) * 64] as i32 * q0 / 8 + 128);
                    }
                }
                p
            })
            .collect();
        (w8, h8, full)
    } else {
    // inverse DCT of every component, block rows split between threads
    for c in comps.iter_mut() {
        let q = qt[c.tq].unwrap_or([1u16; 64]);
        let stride = c.bw * 8;
        let mut plane = vec![0u8; stride * c.bh * 8];
        let rows_per = c.bh.div_ceil(threads).max(1);
        let coef = &c.coef;
        let cbw = c.bw;
        let q = &q;
        super::par_chunks(&mut plane, rows_per * 8 * stride, |ti, chunk| {
            let by0 = ti * rows_per;
            let nrows = chunk.len() / (8 * stride);
            for r in 0..nrows {
                let by = by0 + r;
                for bx in 0..cbw {
                    idct(&coef[(by * cbw + bx) * 64..(by * cbw + bx + 1) * 64], q, chunk, r * 8 * stride + bx * 8, stride);
                }
            }
        });
        c.plane = plane;
        c.coef = Vec::new();
    }
        let full = comps.iter().map(|c| upsample(c, hmax, vmax, w, h)).collect();
        (w, h, full)
    };
    let mut img = Image::new(w as u32, h as u32);
    let n = full.len();
    let rgb = if n == 3 {
        if jfif {
            false
        } else if adobe >= 0 {
            adobe == 0
        } else {
            comps[0].id == b'R' && comps[1].id == b'G' && comps[2].id == b'B'
        }
    } else {
        false
    };
    let rows_per = h.div_ceil(threads).max(1);
    let full = &full;
    super::par_chunks(&mut img.rgba, rows_per * w * 4, |ti, chunk| {
                let i0 = ti * rows_per * w;
                for (k, o) in chunk.chunks_exact_mut(4).enumerate() {
                    let i = i0 + k;
                    let v = |c: usize| if c < n { full[c][i] } else { 0 };
                    let px = to_rgba(n, rgb, adobe, [v(0), v(1), v(2), v(3)]);
                    o.copy_from_slice(&px);
                }
    });
    Some((Some(img), coefs))
}

/// One pixel from its component values: grey, YCbCr or RGB, CMYK or YCCK (Adobe).
#[inline]
fn to_rgba(n: usize, rgb: bool, adobe: i32, v: [u8; 4]) -> [u8; 4] {
    match n {
        1 => [v[0], v[0], v[0], 255],
        3 => {
            if rgb {
                [v[0], v[1], v[2], 255]
            } else {
                let c = ycc(v[0] as i32, v[1] as i32, v[2] as i32);
                [c[0], c[1], c[2], 255]
            }
        }
        _ => {
            let k = v[3] as i32;
            let (c, m, y) = if adobe == 2 {
                let t = ycc(v[0] as i32, v[1] as i32, v[2] as i32);
                (255 - t[0] as i32, 255 - t[1] as i32, 255 - t[2] as i32)
            } else {
                (v[0] as i32, v[1] as i32, v[2] as i32)
            };
            if adobe >= 0 {
                [(c * k / 255) as u8, (m * k / 255) as u8, (y * k / 255) as u8, 255]
            } else {
                [((255 - c) * (255 - k) / 255) as u8, ((255 - m) * (255 - k) / 255) as u8, ((255 - y) * (255 - k) / 255) as u8, 255]
            }
        }
    }
}

#[inline]
fn ycc(y: i32, cb: i32, cr: i32) -> [u8; 3] {
    let (cb, cr) = (cb - 128, cr - 128);
    let r = y + ((91881 * cr + 32768) >> 16);
    let g = y + ((-22554 * cb + 32768 - 46802 * cr) >> 16);
    let b = y + ((116130 * cb + 32768) >> 16);
    [clamp8(r), clamp8(g), clamp8(b)]
}

struct ScanParams {
    prog: bool,
    ss: usize,
    se: usize,
    ah: i32,
    al: i32,
    ri: usize,
    mcus_x: usize,
    mcus_y: usize,
}

fn decode_scan(br: &mut Bits, all: &mut [Comp], sc: &[usize], dct: &[Option<Huff>; 4], act: &[Option<Huff>; 4], sp: &ScanParams) {
    for c in all.iter_mut() {
        c.pred = 0;
    }
    let mut eobrun = 0i32;
    let mut count = 0usize;
    if sc.len() == 1 {
        let ci = sc[0];
        let total = all[ci].cw * all[ci].ch;
        for i in 0..total {
            if sp.ri > 0 && count > 0 && count % sp.ri == 0 {
                if !restart(br, all) {
                    return;
                }
                eobrun = 0;
            }
            // the scan's data is used up (only zeros past its end): the rest of the blocks stay as they are
            if br.zeros > 8 {
                break;
            }
            count += 1;
            let c = &mut all[ci];
            let (by, bx) = (i / c.cw, i % c.cw);
            let off = (by * c.bw + bx) * 64;
            block(br, c, off, dct, act, sp, &mut eobrun);
        }
    } else {
        let total = sp.mcus_x * sp.mcus_y;
        for i in 0..total {
            if sp.ri > 0 && count > 0 && count % sp.ri == 0 {
                if !restart(br, all) {
                    return;
                }
                eobrun = 0;
            }
            if br.zeros > 8 {
                break;
            }
            count += 1;
            let (mx, my) = (i % sp.mcus_x, i / sp.mcus_x);
            for &ci in sc {
                let c = &mut all[ci];
                for v in 0..c.v {
                    for hh in 0..c.h {
                        let off = ((my * c.v + v) * c.bw + mx * c.h + hh) * 64;
                        block(br, c, off, dct, act, sp, &mut eobrun);
                    }
                }
            }
        }
    }
    // leave br.pos at the next marker
    br.reset();
    let d = br.d;
    let mut p = br.pos;
    while p + 1 < d.len() {
        if d[p] == 0xFF && d[p + 1] != 0 && d[p + 1] != 0xFF && !(0xD0..=0xD7).contains(&d[p + 1]) {
            break;
        }
        p += 1;
    }
    br.pos = p;
}

fn restart(br: &mut Bits, all: &mut [Comp]) -> bool {
    let d = br.d;
    let mut p = br.pos;
    br.reset();
    while p + 1 < d.len() {
        if d[p] == 0xFF && (0xD0..=0xD7).contains(&d[p + 1]) {
            br.pos = p + 2;
            br.marker = false;
            br.zeros = 0;
            for c in all.iter_mut() {
                c.pred = 0;
            }
            return true;
        }
        if d[p] == 0xFF && d[p + 1] != 0 && d[p + 1] != 0xFF {
            br.pos = p;
            return false;
        }
        p += 1;
    }
    br.pos = d.len();
    false
}

fn block(br: &mut Bits, c: &mut Comp, off: usize, dct: &[Option<Huff>; 4], act: &[Option<Huff>; 4], sp: &ScanParams, eobrun: &mut i32) {
    if off + 64 > c.coef.len() {
        return;
    }
    let coef = &mut c.coef[off..off + 64];
    if !sp.prog {
        let (Some(dc), Some(ac)) = (dct[c.td].as_ref(), act[c.ta].as_ref()) else { return };
        let s = br.sym(dc);
        let diff = if s == 0 { 0 } else { extend(br.get(s & 15), s & 15) };
        c.pred += diff;
        coef[0] = c.pred as i16;
        let mut k = 1usize;
        while k < 64 {
            let rs = br.sym(ac);
            let (r, s) = ((rs >> 4) as usize, rs & 15);
            if s == 0 {
                if r == 15 {
                    k += 16;
                    continue;
                }
                break;
            }
            k += r;
            if k > 63 {
                break;
            }
            coef[ZIG[k]] = extend(br.get(s), s) as i16;
            k += 1;
        }
        return;
    }
    if sp.ss == 0 {
        if sp.ah == 0 {
            let Some(dc) = dct[c.td].as_ref() else { return };
            let s = br.sym(dc) & 15;
            let diff = if s == 0 { 0 } else { extend(br.get(s), s) };
            c.pred += diff;
            coef[0] = (c.pred << sp.al) as i16;
        } else if br.get(1) != 0 {
            coef[0] |= (1 << sp.al) as i16;
        }
        return;
    }
    let Some(ac) = act[c.ta].as_ref() else { return };
    if sp.ah == 0 {
        if *eobrun > 0 {
            *eobrun -= 1;
            return;
        }
        let mut k = sp.ss;
        while k <= sp.se {
            let rs = br.sym(ac);
            let (r, s) = (rs >> 4, rs & 15);
            if s == 0 {
                if r < 15 {
                    *eobrun = (1 << r) - 1;
                    if r > 0 {
                        *eobrun += br.get(r);
                    }
                    break;
                }
                k += 16;
                continue;
            }
            k += r as usize;
            if k > 63 {
                break;
            }
            coef[ZIG[k]] = (extend(br.get(s), s) << sp.al) as i16;
            k += 1;
        }
        return;
    }
    // AC refinement
    let p1 = 1i32 << sp.al;
    let m1 = -1i32 << sp.al;
    let mut k = sp.ss;
    let refine = |br: &mut Bits, v: &mut i16| {
        if br.get(1) != 0 && (*v as i32 & p1) == 0 {
            *v = if *v >= 0 { (*v as i32 + p1) as i16 } else { (*v as i32 + m1) as i16 };
        }
    };
    if *eobrun == 0 {
        while k <= sp.se {
            let rs = br.sym(ac);
            let (mut r, mut s) = (rs >> 4, rs & 15);
            if s != 0 {
                s = if br.get(1) != 0 { p1 } else { m1 };
            } else if r != 15 {
                *eobrun = 1 << r;
                if r > 0 {
                    *eobrun += br.get(r);
                }
                break;
            }
            while k <= sp.se {
                let z = ZIG[k];
                if coef[z] != 0 {
                    refine(br, &mut coef[z]);
                } else {
                    if r == 0 {
                        break;
                    }
                    r -= 1;
                }
                k += 1;
            }
            if s != 0 && k <= 63 {
                coef[ZIG[k]] = s as i16;
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        while k <= sp.se {
            let z = ZIG[k];
            if coef[z] != 0 {
                refine(br, &mut coef[z]);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
}

const F0_298: i32 = 2446;
const F0_390: i32 = 3196;
const F0_541: i32 = 4433;
const F0_765: i32 = 6270;
const F0_899: i32 = 7373;
const F1_175: i32 = 9633;
const F1_501: i32 = 12299;
const F1_847: i32 = 15137;
const F1_961: i32 = 16069;
const F2_053: i32 = 16819;
const F2_562: i32 = 20995;
const F3_072: i32 = 25172;

#[inline]
fn idct_pass(i: [i32; 8], shift: i32) -> [i32; 8] {
    let (z2, z3) = (i[2], i[6]);
    let z1 = (z2 + z3) * F0_541;
    let tmp2 = z1 + z3 * (-F1_847);
    let tmp3 = z1 + z2 * F0_765;
    let tmp0 = (i[0] + i[4]) << 13;
    let tmp1 = (i[0] - i[4]) << 13;
    let (t10, t13, t11, t12) = (tmp0 + tmp3, tmp0 - tmp3, tmp1 + tmp2, tmp1 - tmp2);
    let (mut a0, mut a1, mut a2, mut a3) = (i[7], i[5], i[3], i[1]);
    let (mut z1, mut z2, mut z3, mut z4) = (a0 + a3, a1 + a2, a0 + a2, a1 + a3);
    let z5 = (z3 + z4) * F1_175;
    a0 *= F0_298;
    a1 *= F2_053;
    a2 *= F3_072;
    a3 *= F1_501;
    z1 *= -F0_899;
    z2 *= -F2_562;
    z3 *= -F1_961;
    z4 *= -F0_390;
    z3 += z5;
    z4 += z5;
    a0 += z1 + z3;
    a1 += z2 + z4;
    a2 += z2 + z3;
    a3 += z1 + z4;
    let rnd = 1 << (shift - 1);
    [
        (t10 + a3 + rnd) >> shift,
        (t11 + a2 + rnd) >> shift,
        (t12 + a1 + rnd) >> shift,
        (t13 + a0 + rnd) >> shift,
        (t13 - a0 + rnd) >> shift,
        (t12 - a1 + rnd) >> shift,
        (t11 - a2 + rnd) >> shift,
        (t10 - a3 + rnd) >> shift,
    ]
}

fn idct(coef: &[i16], q: &[u16; 64], out: &mut [u8], o0: usize, stride: usize) {
    let mut ws = [0i32; 64];
    for c in 0..8 {
        let mut i = [0i32; 8];
        for r in 0..8 {
            i[r] = coef[r * 8 + c] as i32 * q[r * 8 + c] as i32;
        }
        if i[1..].iter().all(|&v| v == 0) {
            let dc = i[0] << 2;
            for r in 0..8 {
                ws[r * 8 + c] = dc;
            }
            continue;
        }
        let o = idct_pass(i, 11);
        for r in 0..8 {
            ws[r * 8 + c] = o[r];
        }
    }
    for r in 0..8 {
        let mut i = [0i32; 8];
        i.copy_from_slice(&ws[r * 8..r * 8 + 8]);
        let o = idct_pass(i, 18);
        let b = o0 + r * stride;
        for c in 0..8 {
            out[b + c] = clamp8(o[c] + 128);
        }
    }
}

fn upsample(c: &Comp, hmax: usize, vmax: usize, w: usize, h: usize) -> Vec<u8> {
    let mut res = vec![0u8; w * h];
    upsample_rows(c, &c.plane, 0, hmax, vmax, w, 0, h, &mut res);
    res
}

/// The plane rows output rows `y` need: `lo .. hi` (the triangle filter reaches one row up and down).
fn plane_rows(c: &Comp, hmax: usize, vmax: usize, y: usize) -> (usize, usize) {
    let sh = c.sh;
    if c.h == hmax && c.v == vmax {
        return (y.min(sh - 1), y.min(sh - 1) + 1);
    }
    let exact = hmax % c.h == 0 && vmax % c.v == 0;
    if exact && vmax / c.v == 2 {
        let sy = (y >> 1).min(sh - 1);
        return (sy.saturating_sub(1), (sy + 1).min(sh - 1) + 1);
    }
    let sy = if exact && vmax / c.v == 1 { y.min(sh - 1) } else { (y * c.v / vmax).min(sh - 1) };
    (sy, sy + 1)
}

/// Output rows `ya .. yb` of a component at full size, into `res`; `src` holds the plane from row `y0` on.
#[allow(clippy::too_many_arguments)]
fn upsample_rows(c: &Comp, src: &[u8], y0: usize, hmax: usize, vmax: usize, w: usize, ya: usize, yb: usize, res: &mut [u8]) {
    let stride = c.bw * 8;
    let (fx, fy) = (hmax / c.h, vmax / c.v);
    let exact = hmax % c.h == 0 && vmax % c.v == 0;
    let (sw, sh) = (c.sw, c.sh);
    let row = |sy: usize| (sy - y0) * stride;
    if c.h == hmax && c.v == vmax {
        for y in ya..yb {
            let r = row(y);
            res[(y - ya) * w..(y - ya) * w + w].copy_from_slice(&src[r..r + w]);
        }
        return;
    }
    if exact && fx == 2 && (fy == 1 || fy == 2) {
        let mut cur = vec![0i32; sw];
        for y in ya..yb {
            let sy = (if fy == 2 { y >> 1 } else { y }).min(sh - 1);
            let o = (y - ya) * w;
            if fy == 1 {
                let rb = row(sy);
                for x in 0..w {
                    let sx = (x >> 1).min(sw - 1);
                    let v = src[rb + sx] as i32 * 3;
                    res[o + x] = if x & 1 == 0 {
                        if sx == 0 { src[rb] } else { ((v + src[rb + sx - 1] as i32 + 1) >> 2) as u8 }
                    } else if sx == sw - 1 {
                        src[rb + sx]
                    } else {
                        ((v + src[rb + sx + 1] as i32 + 2) >> 2) as u8
                    };
                }
            } else {
                let oy = (if y & 1 == 0 { sy as isize - 1 } else { sy as isize + 1 }).clamp(0, sh as isize - 1) as usize;
                let (rb, ro) = (row(sy), row(oy));
                for i in 0..sw {
                    cur[i] = src[rb + i] as i32 * 3 + src[ro + i] as i32;
                }
                for x in 0..w {
                    let sx = (x >> 1).min(sw - 1);
                    let t = cur[sx];
                    res[o + x] = if x & 1 == 0 {
                        if sx == 0 { ((t * 4 + 8) >> 4) as u8 } else { ((t * 3 + cur[sx - 1] + 8) >> 4) as u8 }
                    } else if sx == sw - 1 {
                        ((t * 4 + 7) >> 4) as u8
                    } else {
                        ((t * 3 + cur[sx + 1] + 7) >> 4) as u8
                    };
                }
            }
        }
        return;
    }
    if exact && fx == 1 && fy == 2 {
        for y in ya..yb {
            let sy = (y >> 1).min(sh - 1);
            let oy = (if y & 1 == 0 { sy as isize - 1 } else { sy as isize + 1 }).clamp(0, sh as isize - 1) as usize;
            let bias = if y & 1 == 0 { 1 } else { 2 };
            for x in 0..w {
                res[(y - ya) * w + x] = ((src[row(sy) + x] as i32 * 3 + src[row(oy) + x] as i32 + bias) >> 2) as u8;
            }
        }
        return;
    }
    for y in ya..yb {
        let sy = (y * c.v / vmax).min(sh - 1);
        for x in 0..w {
            res[(y - ya) * w + x] = src[row(sy) + (x * c.h / hmax).min(sw - 1)];
        }
    }
}

/// A baseline JPEG (one interleaved scan) as rows from the top, decoded a few MCU rows at a time (for
/// converting big pictures: neither the coefficients nor the planes are ever whole in memory).
pub struct Rows<'a> {
    d: &'a [u8],
    w: usize,
    h: usize,
    qt: [[u16; 64]; 4],
    dct: [Option<Huff>; 4],
    act: [Option<Huff>; 4],
    comps: Vec<Comp>,
    hmax: usize,
    vmax: usize,
    mcus_x: usize,
    mcus_y: usize,
    restart: usize,
    rgb: bool,
    adobe: i32,
    /// where the scan's data starts
    scan_at: usize,
    br: Bits<'a>,
    /// MCU rows decoded, MCUs counted (for restarts), output rows given
    my: usize,
    count: usize,
    y: usize,
    /// per component: the plane rows in hand, from row `p0[c]` on
    planes: Vec<Vec<u8>>,
    p0: Vec<usize>,
}

impl<'a> Rows<'a> {
    pub fn new(d: &'a [u8]) -> Option<Self> {
        let (w, h, _) = info(d)?;
        let (w, h) = (w as usize, h as usize);
        let mut qt: [[u16; 64]; 4] = [[1u16; 64]; 4];
        let mut dct: [Option<Huff>; 4] = [None, None, None, None];
        let mut act: [Option<Huff>; 4] = [None, None, None, None];
        let mut comps: Vec<Comp> = Vec::new();
        let (mut restart, mut adobe, mut jfif) = (0usize, -1i32, false);
        let mut p = 2usize;
        while p + 4 <= d.len() {
            if d[p] != 0xFF {
                p += 1;
                continue;
            }
            let m = d[p + 1];
            if m == 0xFF {
                p += 1;
                continue;
            }
            if m == 0 || m == 1 || (0xD0..=0xD8).contains(&m) {
                p += 2;
                continue;
            }
            if m == 0xD9 {
                return None;
            }
            let len = be16(d, p + 2) as usize;
            if len < 2 {
                return None;
            }
            let seg = p + 4;
            let end = d.len().min(p + 2 + len);
            match m {
                0xDB => {
                    let mut q = seg;
                    while q < end {
                        let (pq, tq) = (d[q] >> 4, (d[q] & 15) as usize);
                        q += 1;
                        if tq > 3 {
                            return None;
                        }
                        let mut t = [0u16; 64];
                        for &z in ZIG.iter().take(64) {
                            if pq == 0 {
                                if q >= end {
                                    break;
                                }
                                t[z] = d[q] as u16;
                                q += 1;
                            } else {
                                if q + 1 >= end {
                                    break;
                                }
                                t[z] = be16(d, q) as u16;
                                q += 2;
                            }
                        }
                        qt[tq] = t;
                    }
                }
                0xC4 => {
                    let mut q = seg;
                    while q + 17 <= end {
                        let (tc, th) = (d[q] >> 4, (d[q] & 15) as usize);
                        q += 1;
                        let counts = &d[q..q + 16];
                        let total: usize = counts.iter().map(|&c| c as usize).sum();
                        q += 16;
                        if total > 256 || q + total > end || th > 3 || tc > 1 {
                            return None;
                        }
                        let t = build(counts, d[q..q + total].to_vec());
                        q += total;
                        if tc == 0 {
                            dct[th] = Some(t);
                        } else {
                            act[th] = Some(t);
                        }
                    }
                }
                0xDD => {
                    if end - seg >= 2 {
                        restart = be16(d, seg) as usize;
                    }
                }
                0xEE => {
                    if end - seg >= 12 && &d[seg..seg + 5] == b"Adobe" {
                        adobe = d[seg + 11] as i32;
                    }
                }
                0xE0 => {
                    if end - seg >= 5 && &d[seg..seg + 4] == b"JFIF" {
                        jfif = true;
                    }
                }
                0xC0 | 0xC1 => {
                    if d[seg] != 8 || !comps.is_empty() {
                        return None;
                    }
                    let nc = d[seg + 5] as usize;
                    if (nc != 1 && nc != 3 && nc != 4) || seg + 6 + nc * 3 > end {
                        return None;
                    }
                    for i in 0..nc {
                        let b = seg + 6 + i * 3;
                        let c = Comp { id: d[b], h: (d[b + 1] >> 4) as usize, v: (d[b + 1] & 15) as usize, tq: d[b + 2] as usize, td: 0, ta: 0, bw: 0, bh: 0, cw: 0, ch: 0, sw: 0, sh: 0, coef: Vec::new(), pred: 0, plane: Vec::new() };
                        if !(1..=4).contains(&c.h) || !(1..=4).contains(&c.v) || c.tq > 3 {
                            return None;
                        }
                        comps.push(c);
                    }
                }
                // progressive, lossless, arithmetic: not as a stream
                _ if is_sof(m) => return None,
                0xDA => {
                    if comps.is_empty() {
                        return None;
                    }
                    let ns = d[seg] as usize;
                    // one scan with every component (interleaved) only
                    if ns != comps.len() || seg + 1 + ns * 2 + 3 > end {
                        return None;
                    }
                    for i in 0..ns {
                        let (id, tt) = (d[seg + 1 + i * 2], d[seg + 2 + i * 2]);
                        let ci = comps.iter().position(|c| c.id == id)?;
                        if ci != i {
                            return None;
                        }
                        comps[ci].td = (tt >> 4) as usize;
                        comps[ci].ta = (tt & 15) as usize;
                        if comps[ci].td > 3 || comps[ci].ta > 3 {
                            return None;
                        }
                    }
                    // one component: its blocks go row by row whatever its sampling says
                    if comps.len() == 1 {
                        comps[0].h = 1;
                        comps[0].v = 1;
                    }
                    let hmax = comps.iter().map(|c| c.h).max()?;
                    let vmax = comps.iter().map(|c| c.v).max()?;
                    let (mcus_x, mcus_y) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
                    for c in comps.iter_mut() {
                        c.bw = mcus_x * c.h;
                        c.bh = mcus_y * c.v;
                        c.sw = (w * c.h).div_ceil(hmax);
                        c.sh = (h * c.v).div_ceil(vmax);
                        c.cw = c.sw.div_ceil(8);
                        c.ch = c.sh.div_ceil(8);
                        // the coefficients of one MCU row
                        c.coef = vec![0i16; c.bw * c.v * 64];
                    }
                    let n = comps.len();
                    let rgb = n == 3 && !jfif && if adobe >= 0 { adobe == 0 } else { comps[0].id == b'R' && comps[1].id == b'G' && comps[2].id == b'B' };
                    let scan_at = end;
                    return Some(Rows {
                        d,
                        w,
                        h,
                        qt,
                        dct,
                        act,
                        comps,
                        hmax,
                        vmax,
                        mcus_x,
                        mcus_y,
                        restart,
                        rgb,
                        adobe,
                        scan_at,
                        br: Bits { d, pos: scan_at, buf: 0, cnt: 0, marker: false, zeros: 0 },
                        my: 0,
                        count: 0,
                        y: 0,
                        planes: vec![Vec::new(); n],
                        p0: vec![0; n],
                    });
                }
                _ => {}
            }
            p += 2 + len;
        }
        None
    }

    /// Decodes MCU rows `my .. my + k` and adds their plane rows.
    fn decode_mcu_rows(&mut self, k: usize) {
        let sp = ScanParams { prog: false, ss: 0, se: 63, ah: 0, al: 0, ri: self.restart, mcus_x: self.mcus_x, mcus_y: self.mcus_y };
        let mut eobrun = 0;
        let mut coefs: Vec<Vec<i16>> = self.comps.iter().map(|c| vec![0i16; k * c.bw * c.v * 64]).collect();
        for r in 0..k {
            for c in self.comps.iter_mut() {
                c.coef.iter_mut().for_each(|v| *v = 0);
            }
            for mx in 0..self.mcus_x {
                if sp.ri > 0 && self.count > 0 && self.count % sp.ri == 0 && !restart(&mut self.br, &mut self.comps) {
                    // the data ends early: the rest stays empty
                    self.br.zeros = 9;
                }
                self.count += 1;
                if self.br.zeros > 8 {
                    continue;
                }
                for c in self.comps.iter_mut() {
                    for v in 0..c.v {
                        for hh in 0..c.h {
                            let off = (v * c.bw + mx * c.h + hh) * 64;
                            block(&mut self.br, c, off, &self.dct, &self.act, &sp, &mut eobrun);
                        }
                    }
                }
            }
            for (ci, c) in self.comps.iter().enumerate() {
                let n = c.coef.len();
                coefs[ci][r * n..(r + 1) * n].copy_from_slice(&c.coef);
            }
        }
        self.my += k;
        // inverse DCT of those rows of blocks, on all cores
        let threads = super::threads_for(self.w * k * 8 * self.vmax, 16);
        for (ci, c) in self.comps.iter().enumerate() {
            let q = &self.qt[c.tq];
            let stride = c.bw * 8;
            let brows = k * c.v;
            let at = self.planes[ci].len();
            self.planes[ci].resize(at + brows * 8 * stride, 0);
            let rows_per = brows.div_ceil(threads).max(1);
            let (coef, cbw) = (&coefs[ci], c.bw);
            super::par_chunks(&mut self.planes[ci][at..], rows_per * 8 * stride, |ti, chunk| {
                for r in 0..chunk.len() / (8 * stride) {
                    let by = ti * rows_per + r;
                    for bx in 0..cbw {
                        idct(&coef[(by * cbw + bx) * 64..(by * cbw + bx + 1) * 64], q, chunk, r * 8 * stride + bx * 8, stride);
                    }
                }
            });
        }
    }
}

impl super::stream::RowSource for Rows<'_> {
    fn width(&self) -> usize {
        self.w
    }
    fn height(&self) -> usize {
        self.h
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let (w, h, hmax, vmax) = (self.w, self.h, self.hmax, self.vmax);
        if self.y >= h {
            return 0;
        }
        let want = max.min(h - self.y).min(256);
        let last = self.y + want - 1;
        // enough plane rows for the last of the rows asked for
        let k = 8.max(self.mcus_y / 64).min(self.mcus_y.saturating_sub(self.my));
        while self.my < self.mcus_y && self.comps.iter().enumerate().any(|(ci, c)| plane_rows(c, hmax, vmax, last).1 > self.p0[ci] + self.planes[ci].len() / (c.bw * 8)) {
            let k = k.max(1).min(self.mcus_y - self.my);
            self.decode_mcu_rows(k);
        }
        // the components at full size, then the pixels
        let n = self.comps.len();
        let mut full: Vec<Vec<u8>> = vec![vec![0u8; want * w]; n];
        for (ci, c) in self.comps.iter().enumerate() {
            upsample_rows(c, &self.planes[ci], self.p0[ci], hmax, vmax, w, self.y, self.y + want, &mut full[ci]);
        }
        let at = out.len();
        out.resize(at + want * w * 4, 0);
        let (rgb, adobe) = (self.rgb, self.adobe);
        let rows_per = want.div_ceil(super::threads_for(w * want, 16)).max(1);
        let full = &full;
        super::par_chunks(&mut out[at..], rows_per * w * 4, |ti, chunk| {
            let i0 = ti * rows_per * w;
            for (k, o) in chunk.chunks_exact_mut(4).enumerate() {
                let i = i0 + k;
                let v = |c: usize| if c < n { full[c][i] } else { 0 };
                o.copy_from_slice(&to_rgba(n, rgb, adobe, [v(0), v(1), v(2), v(3)]));
            }
        });
        self.y += want;
        // plane rows no later row needs
        if self.y < h {
            for (ci, c) in self.comps.iter().enumerate() {
                let lo = plane_rows(c, hmax, vmax, self.y).0;
                let drop = lo.saturating_sub(self.p0[ci]);
                if drop > 0 {
                    self.planes[ci].drain(..drop * c.bw * 8);
                    self.p0[ci] += drop;
                }
            }
        }
        want
    }
    fn restart(&mut self) {
        self.br = Bits { d: self.d, pos: self.scan_at, buf: 0, cnt: 0, marker: false, zeros: 0 };
        for c in self.comps.iter_mut() {
            c.pred = 0;
        }
        self.my = 0;
        self.count = 0;
        self.y = 0;
        for p in self.planes.iter_mut() {
            p.clear();
        }
        self.p0.iter_mut().for_each(|v| *v = 0);
    }
    fn alpha(&self) -> bool {
        false
    }
    fn grey(&self) -> bool {
        self.comps.len() == 1
    }
}

#[cfg(test)]
mod rows_tests {
    /// JPEG_FILES="a b": rows decoded a few MCU rows at a time are the picture decoded whole
    #[test]
    #[ignore]
    fn rows_match_whole() {
        for f in std::env::var("JPEG_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let Some(mut rows) = super::Rows::new(&d) else {
                println!("{}: not as rows", f);
                continue;
            };
            let whole = super::decode(&d).unwrap();
            let got = crate::decode::stream::collect(&mut rows);
            let first = got.rgba.iter().zip(&whole.rgba).position(|(a, b)| a != b).map(|i| (i / 4 % whole.w as usize, i / 4 / whole.w as usize));
            assert!(got.rgba == whole.rgba, "{} first diff {:?}", f, first);
            // and again after a restart
            use crate::decode::stream::RowSource;
            rows.restart();
            assert!(crate::decode::stream::collect(&mut rows).rgba == whole.rgba, "{} restart", f);
            println!("{}: {}x{} same", f, whole.w, whole.h);
        }
    }
}

/// Estimated quality (1–100) from the luma quantization table and the chroma subsampling, and a short note
/// ("JPEG ~q85 4:2:0").
pub fn quality_info(d: &[u8]) -> (u32, String) {
    // the standard luma table (Annex K), as scaled by the usual quality setting
    const STD: [u32; 64] = [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
        92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ];
    let (mut q, mut note) = (90u32, "JPEG".to_string());
    let (mut sum, mut cnt) = (0u64, 0);
    let (mut h0, mut v0, mut h1, mut v1) = (1u32, 1u32, 1u32, 1u32);
    let mut p = 2usize;
    while p + 4 <= d.len() {
        if d[p] != 0xFF {
            p += 1;
            continue;
        }
        let m = d[p + 1];
        if m == 0xFF {
            p += 1;
            continue;
        }
        if m == 0 || m == 1 || (0xD0..=0xD8).contains(&m) {
            p += 2;
            continue;
        }
        if m == 0xD9 || m == 0xDA {
            break;
        }
        let len = be16(d, p + 2) as usize;
        if len < 2 {
            break;
        }
        let (seg, end) = (p + 4, d.len().min(p + 2 + len));
        if m == 0xDB && cnt == 0 {
            let mut r = seg;
            while r < end && cnt == 0 {
                let (pq, tq) = (d[r] >> 4, d[r] & 15);
                r += 1;
                let bytes = if pq == 0 { 64 } else { 128 };
                if r + bytes > end {
                    break;
                }
                if tq == 0 {
                    for i in 0..64 {
                        sum += if pq == 0 { d[r + i] as u64 } else { be16(d, r + 2 * i) as u64 };
                    }
                    cnt = 64;
                }
                r += bytes;
            }
        } else if is_sof(m) && end >= seg + 12 && d[seg + 5] >= 3 {
            h0 = (d[seg + 7] >> 4) as u32;
            v0 = (d[seg + 7] & 15) as u32;
            h1 = (d[seg + 10] >> 4) as u32;
            v1 = (d[seg + 10] & 15) as u32;
        }
        p += 2 + len;
    }
    if cnt == 64 {
        let std: u32 = STD.iter().sum();
        let scale = sum as f64 * 100.0 / std as f64;
        let est = if scale <= 100.0 { (200.0 - scale) / 2.0 } else { 5000.0 / scale };
        q = est.round().clamp(1.0, 100.0) as u32;
        note = format!("JPEG ~q{}", q);
    }
    if h1 > 0 && v1 > 0 && (h0 != h1 || v0 != v1) {
        let (fx, fy) = (h0 / h1, v0 / v1);
        let sub = match (fx, fy) {
            (2, 2) => "4:2:0",
            (2, 1) => "4:2:2",
            (1, 2) => "4:4:0",
            (4, 1) => "4:1:1",
            _ => "subsampled",
        };
        q = q.saturating_sub(3).max(1);
        note += " ";
        note += sub;
    }
    (q, note)
}
