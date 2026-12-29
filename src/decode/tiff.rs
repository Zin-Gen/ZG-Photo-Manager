// TIFF decoder (first image): strips and tiles; none, LZW, Deflate, PackBits; predictor 2; grey (both polarities),
// palette, RGB, CMYK; 1–16 bits per sample; chunky and planar; extra samples as alpha.
use super::exif::{u16v, u32v};
use super::{inflate, Image, max_pixels};
use std::collections::HashMap;

struct SyncPtr(*mut u8);
unsafe impl Sync for SyncPtr {}
unsafe impl Send for SyncPtr {}

struct Ifd {
    tags: HashMap<u32, Vec<u64>>,
    /// where the ICC profile is (offset, length): kept as a place in the file, not copied
    icc: Option<(usize, usize)>,
}

/// The tags the decoder uses; others are skipped, so thousands of tags pointing at the same data cost nothing.
const USED_TAGS: [u32; 20] = [256, 257, 258, 259, 262, 266, 273, 274, 277, 278, 279, 284, 317, 320, 322, 323, 324, 325, 338, 339];
impl Ifd {
    fn get(&self, t: u32) -> Option<&Vec<u64>> {
        self.tags.get(&t)
    }
    fn one(&self, t: u32, def: u64) -> u64 {
        self.get(t).and_then(|v| v.first().copied()).unwrap_or(def)
    }
}

fn type_size(t: u32) -> usize {
    match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => 0,
    }
}

fn read_ifd(d: &[u8]) -> Option<(Ifd, bool)> {
    if d.len() < 16 {
        return None;
    }
    let le = match &d[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if u16v(d, 2, le) != 42 {
        return None;
    }
    let off = u32v(d, 4, le) as usize;
    if off < 8 || off + 2 > d.len() {
        return None;
    }
    let n = u16v(d, off, le) as usize;
    let mut tags = HashMap::new();
    let mut icc = None;
    for i in 0..n {
        let p = off + 2 + 12 * i;
        if p + 12 > d.len() {
            break;
        }
        let tag = u16v(d, p, le);
        let typ = u16v(d, p + 2, le);
        let cnt = u32v(d, p + 4, le) as usize;
        let ts = type_size(typ);
        if ts == 0 || cnt == 0 || cnt > 100_000_000 {
            continue;
        }
        let total = cnt * ts;
        let vp = if total <= 4 { p + 8 } else { u32v(d, p + 8, le) as usize };
        if vp + total > d.len() {
            continue;
        }
        if tag == 34675 && ts == 1 {
            icc = Some((vp, total));
            continue;
        }
        if !USED_TAGS.contains(&tag) || tags.contains_key(&tag) {
            continue;
        }
        let mut vals = Vec::with_capacity(cnt);
        for k in 0..cnt {
            let q = vp + k * ts;
            vals.push(match ts {
                1 => d[q] as u64,
                2 => u16v(d, q, le) as u64,
                _ => u32v(d, q, le) as u64,
            });
        }
        tags.insert(tag, vals);
    }
    Some((Ifd { tags, icc }, le))
}

pub fn orientation(d: &[u8]) -> u32 {
    match read_ifd(d) {
        Some((f, _)) => {
            let o = f.one(274, 1) as u32;
            if (1..=8).contains(&o) { o } else { 1 }
        }
        None => 1,
    }
}

use super::REDUCED_PIXELS;

/// A picture of about `pixels` at most (every n-th pixel), for thumbnails: big scans and maps are quick.
pub fn decode_small(d: &[u8], pixels: u64) -> Option<Image> {
    decode_reduced(d, pixels).map(|x| x.0)
}

/// The picture, and its full size when it was too large and is decoded smaller (every n-th pixel).
pub fn decode_pic(d: &[u8]) -> Option<super::Picture> {
    let (img, full) = decode_reduced(d, REDUCED_PIXELS)?;
    let mut p = super::Picture::still("TIFF", img);
    if let Some((w, h)) = full {
        p.real_size = Some((w, h));
        p.detail = "too large, shown reduced".into();
    }
    Some(p)
}

fn decode_reduced(d: &[u8], limit: u64) -> Option<(Image, Option<(u32, u32)>)> {
    let l = layout(d, limit)?;
    let mut px: Vec<u8> = super::zeroed(l.ow * l.oh * l.stride)?;
    l.band(0, l.down, &mut px);
    l.to_rgba(&mut px);
    let img = Image { w: l.ow as u32, h: l.oh as u32, rgba: px };
    Some((img, (l.n > 1).then_some((l.w as u32, l.h as u32))))
}

/// What the decoder needs to know of the first image: its size, samples and where its strips / tiles are.
struct Layout<'a> {
    d: &'a [u8],
    le: bool,
    w: usize,
    h: usize,
    /// every n-th pixel (1 = full size), and the size that gives
    n: usize,
    ow: usize,
    oh: usize,
    comp: u64,
    photo: u64,
    planar: u64,
    predictor: u64,
    bps: usize,
    color_samples: usize,
    has_alpha: bool,
    premult: bool,
    cmap: Option<Vec<u64>>,
    tiled: bool,
    offs: Vec<u64>,
    cnts: Option<Vec<u64>>,
    bw: usize,
    bh: usize,
    across: usize,
    down: usize,
    planes: usize,
    per_plane: usize,
    chunk: usize,
    /// bytes a decoded pixel takes (at least 4, so the samples turn into RGBA in the same buffer)
    stride: usize,
}

fn layout(d: &[u8], limit: u64) -> Option<Layout<'_>> {
    let (f, le) = read_ifd(d)?;
    let w = f.one(256, 0) as usize;
    let h = f.one(257, 0) as usize;
    if w == 0 || h == 0 || w as u64 * h as u64 > 1 << 36 {
        return None;
    }
    // pictures over the limit (maps, scans, panoramas) are decoded at 1/n, from every n-th pixel
    // shown: reduced only over max_pixels(); thumbnails (a small limit): reduced over the limit
    let threshold = if limit < REDUCED_PIXELS { limit } else { max_pixels() };
    // u64::MAX: never reduced (rows read a band at a time)
    let n = if limit != u64::MAX && (w as u64 * h as u64) > threshold { ((w as f64 * h as f64 / limit as f64).sqrt().ceil() as usize).max(2) } else { 1 };
    let (ow, oh) = (w.div_ceil(n), h.div_ceil(n));
    let spp = f.one(277, 1) as usize;
    let comp = f.one(259, 1);
    let photo = f.one(262, 1);
    let planar = f.one(284, 1);
    let predictor = f.one(317, 1);
    let fill = f.one(266, 1);
    let sfmt = f.one(339, 1);
    let bps = f.get(258).and_then(|v| v.first().copied()).unwrap_or(1) as usize;
    if let Some(v) = f.get(258) {
        if v.iter().any(|&b| b as usize != bps) {
            return None;
        }
    }
    if sfmt != 1 || ![1, 2, 4, 8, 16].contains(&bps) || !(1..=8).contains(&spp) || fill != 1 {
        return None;
    }
    if ![1, 5, 8, 32946, 32773].contains(&comp) || ![0, 1, 2, 3, 5].contains(&photo) || ![1, 2].contains(&predictor) {
        return None;
    }
    if predictor == 2 && bps != 8 && bps != 16 {
        return None;
    }
    let color_samples = match photo {
        2 => 3,
        5 => 4,
        _ => 1,
    };
    if spp < color_samples {
        return None;
    }
    let extra = spp - color_samples;
    let es = f.get(338);
    let has_alpha = extra > 0 && es.map(|e| !e.is_empty() && (e[0] == 1 || e[0] == 2)).unwrap_or(false);
    let premult = has_alpha && es.unwrap()[0] == 1;
    let cmap = f.get(320).cloned();
    if photo == 3 && (cmap.is_none() || bps > 8) {
        return None;
    }
    if planar != 1 && planar != 2 {
        return None;
    }
    let tiled = f.get(322).is_some();
    let offs = f.get(if tiled { 324 } else { 273 })?.clone();
    let cnts = f.get(if tiled { 325 } else { 279 }).cloned();
    let (bw, bh) = if tiled {
        (f.one(322, 0) as usize, f.one(323, 0) as usize)
    } else {
        let r = f.one(278, h as u64) as usize;
        (w, if r == 0 || r > h { h } else { r })
    };
    if bw == 0 || bh == 0 {
        return None;
    }
    let across = w.div_ceil(bw);
    let down = h.div_ceil(bh);
    let planes = if planar == 2 { spp } else { 1 };
    let per_plane = across * down;
    if offs.len() < per_plane * planes {
        return None;
    }
    let chunk = if planar == 2 { 1 } else { spp };
    // the data in the file must be able to hold that many samples
    let ratio = match comp {
        1 => super::RATIO_RAW,
        32773 => super::RATIO_RLE,
        5 => super::RATIO_LZW,
        _ => super::RATIO_DEFLATE,
    };
    if !super::plausible((w as u64 * h as u64 * spp as u64 * bps as u64).div_ceil(8), d.len() as u64, ratio) {
        return None;
    }
    Some(Layout { d, le, w, h, n, ow, oh, comp, photo, planar, predictor, bps, color_samples, has_alpha, premult, cmap, tiled, offs, cnts, bw, bh, across, down, planes, per_plane, chunk, stride: spp.max(4) })
}

impl Layout<'_> {
    /// The decoded rows of strip / tile rows `t0 .. t1` (8-bit samples, 16-bit ones reduced to the high byte,
    /// `stride` bytes a pixel): output rows from (t0 × bh) / n on, as many as `px` holds.
    fn band(&self, t0: usize, t1: usize, px: &mut [u8]) {
        let (d, w, h, n, ow, bw, bh, stride) = (self.d, self.w, self.h, self.n, self.ow, self.bw, self.bh, self.stride);
        let oy0 = (t0 * bh).div_ceil(n);
        // strips / tiles are independent: decode them on all cores
        let jobs: Vec<(usize, usize, usize)> = (0..self.planes).flat_map(|pl| (t0..t1).flat_map(move |ty| (0..self.across).map(move |tx| (pl, ty, tx)))).collect();
        let threads = super::threads_for(w * (t1 - t0) * bh, 16).min(jobs.len().max(1));
        let row_bytes = (bw * self.chunk * self.bps).div_ceil(8);
        let pxp = SyncPtr(px.as_mut_ptr());
        let pxlen = px.len();
        std::thread::scope(|s| {
            for t in 0..threads {
                let jobs = &jobs;
                let pxp = &pxp;
                s.spawn(move || {
                    let mut j = t;
                    while j < jobs.len() {
                        let (pl, ty, tx) = jobs[j];
                        j += threads;
                        let idx = pl * self.per_plane + ty * self.across + tx;
                        let o = self.offs[idx] as usize;
                        if o >= d.len() {
                            continue;
                        }
                        let mut c = self.cnts.as_ref().and_then(|c| c.get(idx)).map(|&c| c as usize).unwrap_or(d.len() - o);
                        if o + c > d.len() {
                            c = d.len() - o;
                        }
                        let rows = if self.tiled { bh } else { bh.min(h - ty * bh) };
                        let need = row_bytes * rows;
                        let Some(mut raw) = unpack(&d[o..o + c], self.comp, need) else { continue };
                        if self.predictor == 2 {
                            unpredict(&mut raw, rows, bw, self.chunk, self.bps, row_bytes, self.le);
                        }
                        for ry in 0..rows {
                            let y = ty * bh + ry;
                            if y >= h {
                                break;
                            }
                            if y % n != 0 {
                                continue;
                            }
                            let rb = ry * row_bytes;
                            for rx in 0..bw {
                                let x = tx * bw + rx;
                                if x >= w {
                                    break;
                                }
                                if x % n != 0 {
                                    continue;
                                }
                                for s in 0..self.chunk {
                                    let si = rx * self.chunk + s;
                                    let v = match self.bps {
                                        8 => raw[rb + si],
                                        16 => {
                                            if self.le { raw[rb + si * 2 + 1] } else { raw[rb + si * 2] }
                                        }
                                        bps => {
                                            let bit = si * bps;
                                            let bits = ((raw[rb + (bit >> 3)] >> (8 - bps - (bit & 7))) as usize) & ((1 << bps) - 1);
                                            if self.photo == 3 { bits as u8 } else { (bits * 255 / ((1 << bps) - 1)) as u8 }
                                        }
                                    };
                                    let ss = if self.planar == 2 { pl } else { s };
                                    let k = ((y / n - oy0) * ow + x / n) * stride + ss;
                                    // every strip / tile writes its own pixels only, so the threads never touch the same byte
                                    if k < pxlen {
                                        unsafe { *pxp.0.add(k) = v };
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
    }

    /// Samples to RGBA in the same buffer, which then holds 4 bytes a pixel.
    fn to_rgba(&self, px: &mut Vec<u8>) {
        let (stride, bps) = (self.stride, self.bps);
        let pixels = px.len() / stride;
        for i in 0..pixels {
            // pixel i is written at i*4, never past its own samples (i*stride): nothing unread is overwritten
            let b = i * stride;
            let (mut r, mut g, mut bl) = match self.photo {
                0 => (255 - px[b], 255 - px[b], 255 - px[b]),
                1 => (px[b], px[b], px[b]),
                2 => (px[b], px[b + 1], px[b + 2]),
                3 => {
                    let cm = self.cmap.as_ref().unwrap();
                    let ix = px[b] as usize;
                    let n = 1usize << bps;
                    if ix < n && 3 * n <= cm.len() {
                        ((cm[ix] >> 8) as u8, (cm[n + ix] >> 8) as u8, (cm[2 * n + ix] >> 8) as u8)
                    } else {
                        (0, 0, 0)
                    }
                }
                _ => {
                    let (c, m, y, k) = (px[b] as u32, px[b + 1] as u32, px[b + 2] as u32, px[b + 3] as u32);
                    (((255 - c) * (255 - k) / 255) as u8, ((255 - m) * (255 - k) / 255) as u8, ((255 - y) * (255 - k) / 255) as u8)
                }
            };
            let mut a = 255u8;
            if self.has_alpha {
                a = px[b + self.color_samples];
                if self.premult && a > 0 && a < 255 {
                    let un = |v: u8| ((v as u32 * 255 / a as u32).min(255)) as u8;
                    r = un(r);
                    g = un(g);
                    bl = un(bl);
                }
            }
            px[i * 4..i * 4 + 4].copy_from_slice(&[r, g, bl, a]);
        }
        px.truncate(pixels * 4);
    }
}

/// The picture as rows from the top, a band of strips / tiles at a time (for converting big pictures).
pub struct Rows<'a> {
    l: Layout<'a>,
    /// strip / tile rows decoded at once, the next of them
    group: usize,
    next: usize,
    buf: Vec<u8>,
    pos: usize,
}

impl<'a> Rows<'a> {
    pub fn new(d: &'a [u8]) -> Option<Self> {
        let l = layout(d, u64::MAX)?;
        if l.n != 1 {
            return None;
        }
        // about 256 rows, and at least one strip row for every core
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);
        let group = 256usize.div_ceil(l.bh).max(if l.tiled { 1 } else { cores }).min(l.down);
        Some(Rows { l, group, next: 0, buf: Vec::new(), pos: 0 })
    }
}

impl super::stream::RowSource for Rows<'_> {
    fn width(&self) -> usize {
        self.l.w
    }
    fn height(&self) -> usize {
        self.l.h
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let row = self.l.w * 4;
        if self.pos * row >= self.buf.len() {
            if self.next >= self.l.down {
                return 0;
            }
            let t1 = (self.next + self.group).min(self.l.down);
            let rows = (t1 * self.l.bh).min(self.l.h) - self.next * self.l.bh;
            self.buf.clear();
            self.buf.resize(rows * self.l.w * self.l.stride, 0);
            self.l.band(self.next, t1, &mut self.buf);
            self.l.to_rgba(&mut self.buf);
            self.next = t1;
            self.pos = 0;
        }
        let have = self.buf.len() / row - self.pos;
        let k = have.min(max);
        out.extend_from_slice(&self.buf[self.pos * row..(self.pos + k) * row]);
        self.pos += k;
        k
    }
    fn restart(&mut self) {
        self.next = 0;
        self.buf.clear();
        self.pos = 0;
    }
    fn alpha(&self) -> bool {
        self.l.has_alpha
    }
    fn grey(&self) -> bool {
        self.l.photo <= 1 && !self.l.has_alpha
    }
}

fn unpredict(raw: &mut [u8], rows: usize, bw: usize, spp: usize, bps: usize, row_bytes: usize, le: bool) {
    for y in 0..rows {
        let rb = y * row_bytes;
        if bps == 8 {
            for i in spp..bw * spp {
                if rb + i >= raw.len() {
                    break;
                }
                raw[rb + i] = raw[rb + i].wrapping_add(raw[rb + i - spp]);
            }
        } else {
            for i in spp..bw * spp {
                if rb + i * 2 + 1 >= raw.len() {
                    break;
                }
                let a = (u16v(raw, rb + i * 2, le) + u16v(raw, rb + (i - spp) * 2, le)) & 0xffff;
                if le {
                    raw[rb + i * 2] = a as u8;
                    raw[rb + i * 2 + 1] = (a >> 8) as u8;
                } else {
                    raw[rb + i * 2] = (a >> 8) as u8;
                    raw[rb + i * 2 + 1] = a as u8;
                }
            }
        }
    }
}

/// Decompresses one strip / tile to exactly `need` bytes (missing bytes stay 0).
fn unpack(s: &[u8], comp: u64, need: usize) -> Option<Vec<u8>> {
    if need == 0 {
        return None;
    }
    let mut res: Vec<u8> = super::zeroed(need)?;
    match comp {
        1 => {
            let n = s.len().min(need);
            res[..n].copy_from_slice(&s[..n]);
        }
        32773 => {
            let (mut ip, mut op) = (0usize, 0usize);
            while ip < s.len() && op < need {
                let n = s[ip] as i8 as i32;
                ip += 1;
                if n >= 0 {
                    for _ in 0..=n {
                        if ip >= s.len() || op >= need {
                            break;
                        }
                        res[op] = s[ip];
                        op += 1;
                        ip += 1;
                    }
                } else if n != -128 {
                    if ip >= s.len() {
                        break;
                    }
                    let v = s[ip];
                    ip += 1;
                    for _ in 0..(1 - n) {
                        if op >= need {
                            break;
                        }
                        res[op] = v;
                        op += 1;
                    }
                }
            }
        }
        8 | 32946 => {
            if s.len() < 3 {
                return None;
            }
            if inflate::inflate_into(&s[2..], &mut res) == 0 {
                return None;
            }
        }
        _ => {
            // LZW (MSB first, code width grows one code early)
            if s.len() >= 2 && s[0] == 0 && s[1] & 1 != 0 {
                return None; // obsolete LSB-first variant
            }
            let mut prefix = vec![0u16; 4096];
            let mut suffix = vec![0u8; 4096];
            let mut stack = vec![0u8; 4097];
            let (mut next, mut size, mut prev, mut op, mut ip) = (258u32, 9u32, -1i32, 0usize, 0usize);
            let (mut bits, mut nb) = (0u32, 0u32);
            let mut first = 0u8;
            while op < need {
                while nb < size {
                    if ip >= s.len() {
                        return Some(res);
                    }
                    bits = (bits << 8) | s[ip] as u32;
                    ip += 1;
                    nb += 8;
                }
                let code = (bits >> (nb - size)) & ((1 << size) - 1);
                nb -= size;
                if code == 257 {
                    break;
                }
                if code == 256 {
                    next = 258;
                    size = 9;
                    prev = -1;
                    continue;
                }
                if prev == -1 {
                    if code > 255 {
                        return Some(res);
                    }
                    res[op] = code as u8;
                    op += 1;
                    first = code as u8;
                    prev = code as i32;
                    continue;
                }
                let mut sp = 0usize;
                let mut cur = code;
                if code >= next {
                    if code > next {
                        return Some(res);
                    }
                    stack[sp] = first;
                    sp += 1;
                    cur = prev as u32;
                }
                while cur >= 258 {
                    if sp >= 4096 {
                        return Some(res);
                    }
                    stack[sp] = suffix[cur as usize];
                    sp += 1;
                    cur = prefix[cur as usize] as u32;
                }
                first = cur as u8;
                stack[sp] = first;
                sp += 1;
                while sp > 0 && op < need {
                    sp -= 1;
                    res[op] = stack[sp];
                    op += 1;
                }
                if next < 4096 {
                    prefix[next as usize] = prev as u16;
                    suffix[next as usize] = first;
                    next += 1;
                    match next {
                        511 => size = 10,
                        1023 => size = 11,
                        2047 => size = 12,
                        _ => {}
                    }
                }
                prev = code as i32;
            }
        }
    }
    Some(res)
}

/// Embedded ICC profile (tag 34675).
pub fn icc(d: &[u8]) -> Option<Vec<u8>> {
    let (f, _) = read_ifd(d)?;
    f.icc.map(|(o, n)| d[o..o + n].to_vec())
}

#[cfg(test)]
mod tests {
    /// TIFF_FILES="a b": the rows read a band at a time are the picture decoded whole
    #[test]
    #[ignore]
    fn rows_match_whole() {
        for f in std::env::var("TIFF_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let whole = super::decode_reduced(&d, u64::MAX).unwrap().0;
            let mut rows = super::Rows::new(&d).unwrap();
            let got = crate::decode::stream::collect(&mut rows);
            println!("{}: {}x{} group {}", f, whole.w, whole.h, rows.group);
            assert!(got.rgba == whole.rgba, "{}", f);
        }
    }
}
