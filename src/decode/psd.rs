// PSD / PSB: the merged (composite) picture stored in the file — RGB, grey, CMYK, indexed; 8, 16 and 32 bits;
// raw or RLE. When it cannot be read, the embedded JPEG thumbnail is shown instead ("preview only").
use super::{be16, be32, jpeg, Image, Picture, max_pixels};

pub struct Psd<'a> {
    pub icc: Option<&'a [u8]>,
    pub exif: Option<&'a [u8]>,
}

fn be64(d: &[u8], p: usize) -> u64 {
    (be32(d, p) as u64) << 32 | be32(d, p + 4) as u64
}

/// ICC profile and EXIF from the image resources.
pub fn resources(d: &[u8]) -> Psd<'_> {
    let mut r = Psd { icc: None, exif: None };
    if let Some((rs, re)) = res_range(d) {
        let mut q = rs;
        while q + 12 <= re {
            if &d[q..q + 4] != b"8BIM" {
                break;
            }
            let id = be16(d, q + 4);
            let nl = d[q + 6] as usize;
            let mut q2 = q + 7 + nl;
            q2 += q2 & 1;
            if q2 + 4 > re {
                break;
            }
            let sz = be32(d, q2) as usize;
            let body = q2 + 4;
            if body + sz > re {
                break;
            }
            match id {
                1039 => r.icc = Some(&d[body..body + sz]),
                1058 => r.exif = Some(&d[body..body + sz]),
                _ => {}
            }
            q = body + sz + (sz & 1);
        }
    }
    r
}

fn res_range(d: &[u8]) -> Option<(usize, usize)> {
    if d.len() < 34 || &d[0..4] != b"8BPS" {
        return None;
    }
    let cm = be32(d, 26) as usize;
    let p = 30usize.checked_add(cm)?;
    if p + 4 > d.len() {
        return None;
    }
    let ir = be32(d, p) as usize;
    Some((p + 4, (p + 4 + ir).min(d.len())))
}

fn thumbnail(d: &[u8]) -> Option<Image> {
    let (rs, re) = res_range(d)?;
    let mut q = rs;
    while q + 12 <= re && [b"8BIM", b"MeSa", b"AgHg", b"PHUT", b"DCSR"].iter().any(|s| &d[q..q + 4] == *s) {
        let id = be16(d, q + 4);
        let nl = d[q + 6] as usize;
        let mut q2 = q + 7 + nl;
        q2 += q2 & 1;
        if q2 + 4 > re {
            break;
        }
        let sz = be32(d, q2) as usize;
        let body = q2 + 4;
        if body + sz > re {
            break;
        }
        if (id == 1036 || id == 1033) && sz > 28 {
            let mut img = jpeg::decode(&d[body + 28..body + sz])?;
            if id == 1033 {
                // very old thumbnails are stored as BGR
                for p in img.rgba.chunks_exact_mut(4) {
                    p.swap(0, 2);
                }
            }
            return Some(img);
        }
        q = body + sz + (sz & 1);
    }
    None
}

/// What the merged picture is and where its data is.
struct Hdr<'a> {
    w: usize,
    h: usize,
    psb: bool,
    /// bytes a sample, colour mode, channels in the file, colour channels, channels used (with alpha)
    bpc: usize,
    mode: u32,
    ch: usize,
    need_ch: usize,
    use_ch: usize,
    palette: &'a [u8],
    /// 0 raw, 1 RLE; where the data (RLE: the table of row lengths) starts
    comp: u32,
    p: usize,
}

fn hdr(d: &[u8]) -> Option<Hdr<'_>> {
    if d.len() < 30 || &d[0..4] != b"8BPS" {
        return None;
    }
    let psb = be16(d, 4) == 2;
    let ch = be16(d, 12) as usize;
    let h = be32(d, 14) as usize;
    let w = be32(d, 18) as usize;
    let depth = be16(d, 22) as usize;
    let mode = be16(d, 24);
    if w == 0 || h == 0 || ![8, 16, 32].contains(&depth) {
        return None;
    }
    let cm = be32(d, 26) as usize;
    let palette = &d[30..30 + cm.min(d.len() - 30)];
    let ls = if psb { 8 } else { 4 };
    let mut p = 30 + cm;
    if p + 4 > d.len() {
        return None;
    }
    p += 4 + be32(d, p) as usize; // image resources
    if p + ls > d.len() {
        return None;
    }
    let lm = if psb { be64(d, p) as usize } else { be32(d, p) as usize };
    // a negative layer count says the first extra channel is the transparency of the merged picture;
    // otherwise extra channels are saved selections and masks, not shown
    let merged_alpha = lm >= ls + 2 && p + 2 * ls + 2 <= d.len() && {
        let li = if psb { be64(d, p + ls) as usize } else { be32(d, p + ls) as usize };
        li >= 2 && (be16(d, p + 2 * ls) as i16) < 0
    };
    p += ls + lm; // layer and mask information
    if p + 2 > d.len() {
        return None;
    }
    let comp = be16(d, p);
    p += 2;
    let need_ch = match mode {
        1 | 2 | 8 => 1,
        3 => 3,
        4 => 4,
        _ => return None, // Lab, multichannel: use the thumbnail
    };
    if ch < need_ch || comp > 1 {
        return None;
    }
    let use_ch = if merged_alpha { (need_ch + 1).min(ch) } else { need_ch };
    Some(Hdr { w, h, psb, bpc: depth / 8, mode, ch, need_ch, use_ch, palette, comp, p })
}

impl Hdr<'_> {
    /// Where each row of each used channel starts (RLE: also its length); None when it does not fit.
    fn rows(&self, d: &[u8]) -> Option<Vec<(usize, usize)>> {
        let (w, h, bpc) = (self.w, self.h, self.bpc);
        let row_bytes = w * bpc;
        let plane = w * h * bpc;
        let mut v = Vec::with_capacity(self.use_ch * h);
        if self.comp == 0 {
            if self.p + self.use_ch * plane > d.len() {
                return None;
            }
            for c in 0..self.use_ch {
                for y in 0..h {
                    v.push((self.p + c * plane + y * row_bytes, row_bytes));
                }
            }
            return Some(v);
        }
        let cnt_size = if self.psb { 4 } else { 2 };
        let counts = self.p;
        // the table of row lengths must be in the file, and the rows it lists must fit the data
        let table = self.ch.checked_mul(h)?.checked_mul(cnt_size)?;
        if counts + table > d.len() {
            return None;
        }
        let data = (d.len() - counts - table) as u64;
        if !super::plausible(plane as u64 * self.use_ch as u64, data, super::RATIO_RLE) {
            return None;
        }
        let mut q = counts + table;
        for c in 0..self.use_ch {
            for y in 0..h {
                let ci = counts + (c * h + y) * cnt_size;
                let n = if self.psb { be32(d, ci) as usize } else { be16(d, ci) as usize };
                v.push((q.min(d.len()), n));
                q += n;
            }
        }
        Some(v)
    }

    /// One row of one channel, unpacked into `out` (`w × bpc` bytes).
    fn row(&self, d: &[u8], at: (usize, usize), out: &mut [u8]) {
        let (q, n) = at;
        if self.comp == 0 {
            out.copy_from_slice(&d[q..q + n]);
            return;
        }
        let end = (q + n).min(d.len());
        let (mut ip, mut op) = (q, 0usize);
        let oe = out.len();
        while ip < end && op < oe {
            let k = d[ip] as i8 as i32;
            ip += 1;
            if k >= 0 {
                for _ in 0..=k {
                    if ip >= end || op >= oe {
                        break;
                    }
                    out[op] = d[ip];
                    op += 1;
                    ip += 1;
                }
            } else if k != -128 {
                if ip >= end {
                    break;
                }
                let v = d[ip];
                ip += 1;
                for _ in 0..(1 - k) {
                    if op >= oe {
                        break;
                    }
                    out[op] = v;
                    op += 1;
                }
            }
        }
    }

    /// Pixel `i` of rows of the used channels as RGBA.
    fn pixel(&self, planes: &[&[u8]], i: usize) -> [u8; 4] {
        // one 8-bit value per sample
        let s8 = |pl: &[u8], i: usize| -> u8 {
            match self.bpc {
                1 => pl[i],
                2 => pl[i * 2],
                _ => {
                    let f = f32::from_bits(be32(pl, i * 4)).clamp(0.0, 1.0);
                    // 32-bit documents are linear
                    let v = if f <= 0.0031308 { f * 12.92 } else { 1.055 * f.powf(1.0 / 2.4) - 0.055 };
                    (v * 255.0 + 0.5) as u8
                }
            }
        };
        let (r, g, b) = match self.mode {
            3 => (s8(planes[0], i), s8(planes[1], i), s8(planes[2], i)),
            4 => {
                // PSD stores CMYK inverted (255 = no ink)
                let (c, m, y, k) = (s8(planes[0], i) as u32, s8(planes[1], i) as u32, s8(planes[2], i) as u32, s8(planes[3], i) as u32);
                ((c * k / 255) as u8, (m * k / 255) as u8, (y * k / 255) as u8)
            }
            2 => {
                let ix = s8(planes[0], i) as usize;
                let pal = self.palette;
                if pal.len() >= 768 { (pal[ix], pal[256 + ix], pal[512 + ix]) } else { (0, 0, 0) }
            }
            _ => {
                let v = s8(planes[0], i);
                (v, v, v)
            }
        };
        let a = if self.use_ch > self.need_ch { s8(planes[self.need_ch], i) } else { 255 };
        [r, g, b, a]
    }

    /// Rows `y0 .. y0 + n` as RGBA into `out`, on all cores.
    fn rgba_rows(&self, d: &[u8], at: &[(usize, usize)], y0: usize, n: usize, out: &mut [u8]) {
        let (w, h) = (self.w, self.h);
        let rows_per = n.div_ceil(super::threads_for(w * n, 16)).max(1);
        super::par_chunks(out, rows_per * w * 4, |k, chunk| {
            let mut bufs = vec![vec![0u8; w * self.bpc]; self.use_ch];
            for (r, o) in chunk.chunks_mut(w * 4).enumerate() {
                let y = y0 + k * rows_per + r;
                for (c, b) in bufs.iter_mut().enumerate() {
                    b.iter_mut().for_each(|v| *v = 0);
                    self.row(d, at[c * h + y], b);
                }
                let planes: Vec<&[u8]> = bufs.iter().map(|b| &b[..]).collect();
                for i in 0..w {
                    o[i * 4..i * 4 + 4].copy_from_slice(&self.pixel(&planes, i));
                }
            }
        });
    }
}

/// Photoshop and Affinity blend the merged picture with white, other writers (ImageMagick) do not;
/// blended data never has a colour darker than the white let through, so only then is the white taken out.
fn blended(p: &[u8]) -> bool {
    p[..3].iter().all(|&c| c as u16 + p[3] as u16 >= 255)
}

fn unblend(rgba: &mut [u8]) {
    for p in rgba.chunks_exact_mut(4) {
        let a = p[3] as i32;
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as i32 - (255 - a)) * 255 / a).min(255) as u8;
            }
        }
    }
}

/// The merged picture as rows from the top (for converting big pictures). With transparency the rows are
/// looked at once first, to know whether the white blended in is taken out.
pub struct Rows<'a> {
    d: &'a [u8],
    hd: Hdr<'a>,
    at: Vec<(usize, usize)>,
    y: usize,
    unblend: bool,
}

impl<'a> Rows<'a> {
    pub fn new(d: &'a [u8]) -> Option<Self> {
        let hd = hdr(d)?;
        let at = hd.rows(d)?;
        let mut r = Rows { d, hd, at, y: 0, unblend: false };
        if r.hd.use_ch > r.hd.need_ch {
            use super::stream::RowSource;
            let mut buf = Vec::new();
            let mut all = true;
            while all && r.read(&mut buf, 256) > 0 {
                all = buf.chunks_exact(4).all(blended);
                buf.clear();
            }
            r.unblend = all;
            r.y = 0;
        }
        Some(r)
    }
}

impl super::stream::RowSource for Rows<'_> {
    fn width(&self) -> usize {
        self.hd.w
    }
    fn height(&self) -> usize {
        self.hd.h
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let n = max.min(self.hd.h - self.y).min(256);
        if n == 0 {
            return 0;
        }
        let at = out.len();
        out.resize(at + n * self.hd.w * 4, 0);
        self.hd.rgba_rows(self.d, &self.at, self.y, n, &mut out[at..]);
        if self.unblend {
            unblend(&mut out[at..]);
        }
        self.y += n;
        n
    }
    fn restart(&mut self) {
        self.y = 0;
    }
    fn alpha(&self) -> bool {
        self.hd.use_ch > self.hd.need_ch
    }
    fn grey(&self) -> bool {
        self.hd.mode == 1 && self.hd.use_ch == 1
    }
}

pub fn decode(d: &[u8]) -> Option<Picture> {
    if d.len() < 30 || &d[0..4] != b"8BPS" {
        return None;
    }
    let psb = be16(d, 4) == 2;
    let (h, w) = (be32(d, 14) as usize, be32(d, 18) as usize);
    let (depth, mode) = (be16(d, 22) as usize, be16(d, 24));
    let fmt = if psb { "PSB" } else { "PSD" };
    // a damaged header must still let the embedded preview be tried (below)
    let composite = std::panic::catch_unwind(|| -> Option<Image> {
        let hd = hdr(d)?;
        if (w as u64 * h as u64) > max_pixels() {
            return None;
        }
        let at = hd.rows(d)?;
        let mut img = Image::try_new(w as u32, h as u32)?;
        hd.rgba_rows(d, &at, 0, h, &mut img.rgba);
        if hd.use_ch > hd.need_ch && img.rgba.chunks_exact(4).all(blended) {
            unblend(&mut img.rgba);
        }
        Some(img)
    })
    .ok()
    .flatten();
    match composite {
        Some(img) => {
            let mut p = Picture::still(fmt, img);
            p.detail = format!("{}-bit {}", depth, match mode { 1 => "gray", 2 => "indexed", 3 => "RGB", 4 => "CMYK", 8 => "duotone", _ => "" });
            Some(p)
        }
        None => {
            let t = thumbnail(d)?;
            let mut p = Picture::still(fmt, t);
            p.detail = format!("preview only (document {}×{})", w, h);
            p.real_size = Some((w as u32, h as u32));
            Some(p)
        }
    }
}
