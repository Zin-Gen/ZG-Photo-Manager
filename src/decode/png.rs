// PNG decoder: all bit depths and colour types, palette and tRNS, Adam7 interlacing.
use super::{be32, inflate, Image, max_pixels};

pub const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

pub fn info(d: &[u8]) -> Option<(u32, u32)> {
    if d.len() < 33 || d[..8] != SIG || &d[12..16] != b"IHDR" {
        return None;
    }
    let (w, h) = (be32(d, 16), be32(d, 20));
    if w > 0 && h > 0 && w < 1 << 30 && h < 1 << 30 { Some((w, h)) } else { None }
}

fn paeth(a: i32, b: i32, c: i32) -> i32 {
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
}

pub fn decode(d: &[u8]) -> Option<Image> {
    decode_reduced(d).map(|x| x.0)
}

/// The header, palette, transparency and compressed data of a PNG.
struct Head {
    w: u32,
    h: u32,
    bd: u32,
    ct: u8,
    interlace: u8,
    bits_pp: u32,
    pal: Vec<u8>,
    pal_a: Vec<u8>,
    key: Option<(u32, u32, u32)>,
    idat: Vec<u8>,
}

fn head(d: &[u8]) -> Option<Head> {
    let (w, h) = info(d)?;
    let (bd, ct, interlace) = (d[24] as u32, d[25], d[28]);
    if d[26] != 0 || d[27] != 0 || interlace > 1 {
        return None;
    }
    let channels: u32 = match ct { 0 => 1, 2 => 3, 3 => 1, 4 => 2, 6 => 4, _ => return None };
    if ![1, 2, 4, 8, 16].contains(&bd) || (ct == 3 && bd > 8) || ((ct == 2 || ct == 4 || ct == 6) && bd < 8) {
        return None;
    }
    let mut pal: Vec<u8> = Vec::new();
    let mut pal_a: Vec<u8> = Vec::new();
    let mut key: Option<(u32, u32, u32)> = None;
    let mut idat: Vec<u8> = Vec::new();
    let mut pos = 8usize;
    while pos + 8 <= d.len() {
        let len = be32(d, pos) as usize;
        let t = &d[pos + 4..pos + 8];
        let dp = pos + 8;
        if dp + len > d.len() {
            if t == b"IDAT" {
                idat.extend_from_slice(&d[dp..]);
            }
            break;
        }
        let body = &d[dp..dp + len];
        match t {
            b"IDAT" => idat.extend_from_slice(body),
            b"PLTE" => pal = body.to_vec(),
            b"tRNS" => {
                if ct == 3 {
                    pal_a = body.to_vec();
                } else if ct == 0 && len >= 2 {
                    let k = (body[0] as u32) << 8 | body[1] as u32;
                    key = Some((k, k, k));
                } else if ct == 2 && len >= 6 {
                    key = Some(((body[0] as u32) << 8 | body[1] as u32, (body[2] as u32) << 8 | body[3] as u32, (body[4] as u32) << 8 | body[5] as u32));
                }
            }
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    if (ct == 3 && pal.is_empty()) || idat.len() < 3 {
        return None;
    }
    Some(Head { w, h, bd, ct, interlace, bits_pp: channels * bd, pal, pal_a, key, idat })
}

impl Head {
    fn bpp(&self) -> usize {
        (self.bits_pp / 8).max(1) as usize
    }

    /// Undoes the filter of one row (`prev`: the row above, unfiltered); false for an unknown filter.
    fn unfilter(&self, f: u8, row: &mut [u8], prev: &[u8]) -> bool {
        let (bpp, stride) = (self.bpp(), row.len());
        match f {
            0 => {}
            1 => {
                for i in bpp..stride {
                    row[i] = row[i].wrapping_add(row[i - bpp]);
                }
            }
            2 => {
                for i in 0..stride {
                    row[i] = row[i].wrapping_add(prev[i]);
                }
            }
            3 => {
                for i in 0..stride {
                    let a = if i >= bpp { row[i - bpp] as u32 } else { 0 };
                    row[i] = row[i].wrapping_add(((a + prev[i] as u32) >> 1) as u8);
                }
            }
            4 => {
                for i in 0..stride {
                    let a = if i >= bpp { row[i - bpp] as i32 } else { 0 };
                    let c = if i >= bpp { prev[i - bpp] as i32 } else { 0 };
                    row[i] = row[i].wrapping_add(paeth(a, prev[i] as i32, c) as u8);
                }
            }
            _ => return false,
        }
        true
    }

    /// Pixel `i` of an unfiltered row as RGBA.
    fn pixel(&self, r: &[u8], i: usize) -> [u8; 4] {
        let (bd, key, pal, pal_a) = (self.bd, self.key, &self.pal, &self.pal_a);
        match self.ct {
            0 => {
                let (v, raw16);
                if bd == 16 {
                    raw16 = (r[2 * i] as u32) << 8 | r[2 * i + 1] as u32;
                    v = r[2 * i];
                } else if bd == 8 {
                    raw16 = r[i] as u32;
                    v = r[i];
                } else {
                    let bit = i * bd as usize;
                    raw16 = ((r[bit >> 3] >> (8 - bd as usize - (bit & 7))) as u32) & ((1 << bd) - 1);
                    v = (raw16 * 255 / ((1 << bd) - 1)) as u8;
                }
                [v, v, v, if matches!(key, Some((k, _, _)) if k == raw16) { 0 } else { 255 }]
            }
            2 => {
                if bd == 8 {
                    let (rr, gg, bb) = (r[3 * i], r[3 * i + 1], r[3 * i + 2]);
                    [rr, gg, bb, if key == Some((rr as u32, gg as u32, bb as u32)) { 0 } else { 255 }]
                } else {
                    let k = ((r[6 * i] as u32) << 8 | r[6 * i + 1] as u32, (r[6 * i + 2] as u32) << 8 | r[6 * i + 3] as u32, (r[6 * i + 4] as u32) << 8 | r[6 * i + 5] as u32);
                    [r[6 * i], r[6 * i + 2], r[6 * i + 4], if key == Some(k) { 0 } else { 255 }]
                }
            }
            3 => {
                let idx = if bd == 8 {
                    r[i] as usize
                } else {
                    let bit = i * bd as usize;
                    ((r[bit >> 3] >> (8 - bd as usize - (bit & 7))) as usize) & ((1 << bd) - 1)
                };
                let a = if idx < pal_a.len() { pal_a[idx] } else { 255 };
                if idx * 3 + 2 < pal.len() { [pal[idx * 3], pal[idx * 3 + 1], pal[idx * 3 + 2], a] } else { [0, 0, 0, a] }
            }
            4 => {
                let (v, a) = if bd == 8 { (r[2 * i], r[2 * i + 1]) } else { (r[4 * i], r[4 * i + 2]) };
                [v, v, v, a]
            }
            _ => {
                if bd == 8 {
                    [r[4 * i], r[4 * i + 1], r[4 * i + 2], r[4 * i + 3]]
                } else {
                    [r[8 * i], r[8 * i + 2], r[8 * i + 4], r[8 * i + 6]]
                }
            }
        }
    }
}

/// The picture, and its full size when it was over the limit and is decoded at 1/n (every n-th pixel).
fn decode_reduced(d: &[u8]) -> Option<(Image, Option<(u32, u32)>)> {
    let hd = head(d)?;
    let (w, h, interlace, bits_pp) = (hd.w, hd.h, hd.interlace, hd.bits_pp);
    let px = w as u64 * h as u64;
    // over the limit: every n-th pixel (not interlaced pictures; the whole inflated data is still needed)
    if px > max_pixels() && (interlace != 0 || px > 4 * max_pixels()) {
        return None;
    }
    let n = if px > max_pixels() { ((px as f64 / super::REDUCED_PIXELS as f64).sqrt().ceil() as u32).max(2) } else { 1 };
    let (ow, oh) = (w.div_ceil(n), h.div_ceil(n));
    let passes: &[(u32, u32, u32, u32)] = if interlace == 0 {
        &[(0, 0, 1, 1)]
    } else {
        &[(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
    };
    let mut total = 0usize;
    for &(xs, ys, dx, dy) in passes {
        if w > xs && h > ys {
            let pw = (w - xs + dx - 1) / dx;
            let ph = (h - ys + dy - 1) / dy;
            total += ph as usize * (1 + (pw as usize * bits_pp as usize + 7) / 8);
        }
    }
    // the inflated data must be something this much compressed data can hold
    if !super::plausible(total as u64, hd.idat.len() as u64, super::RATIO_DEFLATE) {
        return None;
    }
    let mut raw: Vec<u8> = super::zeroed(total)?;
    let got = inflate::inflate_into(&hd.idat[2..], &mut raw);
    if got == 0 {
        // damaged / truncated data keeps what there is (the rest stays black), none at all is nothing
        return None;
    }
    let mut img = Image::try_new(ow, oh)?;
    let out = &mut img.rgba;
    let mut rp = 0usize;
    for &(xs, ys, dx, dy) in passes {
        if w <= xs || h <= ys {
            continue;
        }
        let pw = ((w - xs) + dx - 1) / dx;
        let ph = ((h - ys) + dy - 1) / dy;
        let stride = (pw as usize * bits_pp as usize + 7) / 8;
        let mut prev = vec![0u8; stride];
        for y in 0..ph {
            if rp + 1 + stride > raw.len() {
                break;
            }
            let f = raw[rp];
            rp += 1;
            let row = rp;
            if !hd.unfilter(f, &mut raw[row..row + stride], &prev) {
                return Some((img, (n > 1).then_some((w, h))));
            }
            let r = &raw[row..row + stride];
            let oy = ys + y * dy;
            if oy % n == 0 {
                for i in (0..pw as usize).step_by(n as usize) {
                    let o = (((oy / n) as usize * ow as usize) + (xs as usize + i * dx as usize) / n as usize) * 4;
                    out[o..o + 4].copy_from_slice(&hd.pixel(r, i));
                }
            }
            prev.copy_from_slice(&raw[row..row + stride]);
            rp += stride;
        }
    }
    Some((img, (n > 1).then_some((w, h))))
}

/// A PNG read for rows: its header and compressed data (the rows borrow it).
pub struct Prepared(Head);

impl Prepared {
    /// None for interlaced pictures (their rows do not come from the top).
    pub fn new(d: &[u8]) -> Option<Self> {
        head(d).filter(|h| h.interlace == 0).map(Prepared)
    }
    pub fn rows(&self) -> Rows<'_> {
        let stride = (self.0.w as usize * self.0.bits_pp as usize).div_ceil(8);
        Rows { hd: &self.0, inf: Some(super::inflate::Inflater::new(&self.0.idat[2..])), y: 0, prev: vec![0u8; stride], raw: Vec::new() }
    }
}

/// A PNG (not interlaced) as rows from the top, inflated a band at a time (for converting big pictures).
pub struct Rows<'a> {
    hd: &'a Head,
    inf: Option<super::inflate::Inflater<'a>>,
    y: usize,
    prev: Vec<u8>,
    raw: Vec<u8>,
}

impl super::stream::RowSource for Rows<'_> {
    fn width(&self) -> usize {
        self.hd.w as usize
    }
    fn height(&self) -> usize {
        self.hd.h as usize
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let (w, h) = (self.hd.w as usize, self.hd.h as usize);
        let stride = self.prev.len();
        let n = max.min(h - self.y).min(((16usize << 20) / (stride + 1)).max(1));
        if n == 0 {
            return 0;
        }
        self.raw.clear();
        let got = self.inf.as_mut().map(|i| i.read(&mut self.raw, n * (stride + 1))).unwrap_or(0);
        // damaged / truncated data: the rest stays black
        self.raw.resize(n * (stride + 1), 0);
        let _ = got;
        let at = out.len();
        out.resize(at + n * w * 4, 0);
        let mut ok = true;
        for r in 0..n {
            let row = &mut self.raw[r * (stride + 1)..(r + 1) * (stride + 1)];
            let (f, data) = row.split_first_mut().unwrap();
            if ok && !self.hd.unfilter(*f, data, &self.prev) {
                ok = false;
            }
            if ok {
                let o = &mut out[at + r * w * 4..at + (r + 1) * w * 4];
                for i in 0..w {
                    o[i * 4..i * 4 + 4].copy_from_slice(&self.hd.pixel(data, i));
                }
            }
            self.prev.copy_from_slice(data);
        }
        if !ok {
            // as the whole decode: a bad filter ends the picture
            self.inf = None;
        }
        self.y += n;
        n
    }
    fn restart(&mut self) {
        self.inf = Some(super::inflate::Inflater::new(&self.hd.idat[2..]));
        self.y = 0;
        self.prev.iter_mut().for_each(|v| *v = 0);
    }
    fn alpha(&self) -> bool {
        self.hd.ct == 4 || self.hd.ct == 6 || self.hd.key.is_some() || !self.hd.pal_a.is_empty()
    }
    fn grey(&self) -> bool {
        (self.hd.ct == 0 || self.hd.ct == 4) && self.hd.key.is_none()
    }
}

fn chunk(out: &mut Vec<u8>, t: &[u8], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(t);
    out.extend_from_slice(body);
    out.extend_from_slice(&[0, 0, 0, 0]); // CRC is not checked by our decoder
}

/// PNG or APNG. Animated files become an `anim::Anim`; the first frame is the still picture.
pub fn decode_pic(d: &[u8]) -> Option<super::Picture> {
    use super::anim::{Anim, Dispose, Frame, Src};
    let (first, full) = decode_reduced(d)?;
    let (w, h) = (first.w as usize, first.h as usize);
    let mut pic = super::Picture::still("PNG", first);
    if let Some(f) = full {
        pic.real_size = Some(f);
        pic.detail = "too large, shown reduced".into();
        return Some(pic);
    }
    let mut ihdr: Vec<u8> = Vec::new();
    let (mut plte, mut trns): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut animated = false;
    struct Fc {
        x: usize,
        y: usize,
        w: u32,
        h: u32,
        delay: u32,
        dispose: u8,
        blend: u8,
        data: Vec<u8>,
    }
    let mut fcs: Vec<Fc> = Vec::new();
    let mut pos = 8usize;
    while pos + 8 <= d.len() {
        let len = be32(d, pos) as usize;
        let t = &d[pos + 4..pos + 8];
        if pos + 8 + len > d.len() {
            break;
        }
        let b = &d[pos + 8..pos + 8 + len];
        match t {
            b"IHDR" => ihdr = b.to_vec(),
            b"PLTE" => plte = b.to_vec(),
            b"tRNS" => trns = b.to_vec(),
            b"acTL" => animated = true,
            b"fcTL" if len >= 26 => {
                let num = (b[20] as u32) << 8 | b[21] as u32;
                let den = (b[22] as u32) << 8 | b[23] as u32;
                let den = if den == 0 { 100 } else { den };
                fcs.push(Fc { w: be32(b, 4), h: be32(b, 8), x: be32(b, 12) as usize, y: be32(b, 16) as usize, delay: num * 1000 / den, dispose: b[24], blend: b[25], data: Vec::new() });
            }
            b"IDAT" => {
                if let Some(f) = fcs.last_mut() {
                    f.data.extend_from_slice(b);
                }
            }
            b"fdAT" if len > 4 => {
                if let Some(f) = fcs.last_mut() {
                    f.data.extend_from_slice(&b[4..]);
                }
            }
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    // frames must lie inside the picture (the APNG specification requires it)
    fcs.retain(|f| !f.data.is_empty() && f.w > 0 && f.h > 0 && f.x as u64 + f.w as u64 <= w as u64 && f.y as u64 + f.h as u64 <= h as u64);
    if !animated || fcs.len() < 2 || ihdr.len() < 13 || !super::anim::playable(w, h) {
        return Some(pic);
    }
    let mut frames = Vec::new();
    for (i, f) in fcs.into_iter().enumerate() {
        let mut png = SIG.to_vec();
        let mut hd = ihdr.clone();
        hd[0..4].copy_from_slice(&f.w.to_be_bytes());
        hd[4..8].copy_from_slice(&f.h.to_be_bytes());
        chunk(&mut png, b"IHDR", &hd);
        if !plte.is_empty() {
            chunk(&mut png, b"PLTE", &plte);
        }
        if !trns.is_empty() {
            chunk(&mut png, b"tRNS", &trns);
        }
        chunk(&mut png, b"IDAT", &f.data);
        chunk(&mut png, b"IEND", &[]);
        let dispose = match f.dispose {
            1 => Dispose::Clear,
            2 if i > 0 => Dispose::Previous,
            2 => Dispose::Clear,
            _ => Dispose::None,
        };
        frames.push(Frame { x: f.x, y: f.y, w: f.w as usize, h: f.h as usize, delay_ms: f.delay.max(20), dispose, blend: f.blend == 1, src: Src::Png(png) });
    }
    let n = frames.len();
    let Some(mut a) = Anim::new(w, h, frames) else { return Some(pic) };
    pic.image = a.goto(0).clone();
    pic.format = "APNG";
    pic.detail = format!("{} frames", n);
    pic.anim = Some(a);
    Some(pic)
}

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
};

pub fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(0xFFFF_FFFFu32, |c, &b| CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// Uncompressed ("stored" deflate) PNG — quick to make, used for the clipboard; written straight into one buffer.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn encode_stored(img: &Image) -> Vec<u8> {
    let (w, h) = (img.w as usize, img.h as usize);
    let row = w * 4 + 1;
    let raw_len = row * h;
    let blocks = raw_len.div_ceil(65535).max(1);
    let z_len = 2 + raw_len + 5 * blocks + 4;
    let mut out = Vec::with_capacity(8 + 25 + 12 + z_len + 12);
    out.extend_from_slice(&SIG);
    let chunk = |out: &mut Vec<u8>, t: &[u8], body: &dyn Fn(&mut Vec<u8>)| {
        let at = out.len();
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(t);
        body(out);
        let len = (out.len() - at - 8) as u32;
        out[at..at + 4].copy_from_slice(&len.to_be_bytes());
        let c = crc(&out[at + 4..]);
        out.extend_from_slice(&c.to_be_bytes());
    };
    chunk(&mut out, b"IHDR", &|o| {
        o.extend_from_slice(&(w as u32).to_be_bytes());
        o.extend_from_slice(&(h as u32).to_be_bytes());
        o.extend_from_slice(&[8, 6, 0, 0, 0]);
    });
    chunk(&mut out, b"IDAT", &|o| {
        o.extend_from_slice(&[0x78, 0x01]);
        // the filter byte of each row, then the row: as one stream cut into stored blocks of up to 65535 bytes
        let (mut a, mut b) = (1u32, 0u32);
        let mut pos = 0;
        while pos < raw_len {
            let n = (raw_len - pos).min(65535);
            o.push(if pos + n == raw_len { 1 } else { 0 });
            o.extend_from_slice(&(n as u16).to_le_bytes());
            o.extend_from_slice(&(!(n as u16)).to_le_bytes());
            let start = o.len();
            let mut i = pos;
            while i < pos + n {
                if i % row == 0 {
                    o.push(0);
                    i += 1;
                } else {
                    let take = (row - i % row).min(pos + n - i);
                    let s = (i / row) * w * 4 + i % row - 1;
                    o.extend_from_slice(&img.rgba[s..s + take]);
                    i += take;
                }
            }
            // Adler-32: the sums are reduced every 5552 bytes, the most that cannot overflow
            for part in o[start..].chunks(5552) {
                for &x in part {
                    a += x as u32;
                    b += a;
                }
                a %= 65521;
                b %= 65521;
            }
            pos += n;
        }
        o.extend_from_slice(&((b << 16) | a).to_be_bytes());
    });
    chunk(&mut out, b"IEND", &|_| {});
    out
}

#[cfg(test)]
mod encode_test {
    #[test]
    fn stored_png_round_trip() {
        for (w, h) in [(1u32, 1u32), (37, 21), (200, 300), (16384, 2)] {
            let mut img = crate::decode::Image::new(w, h);
            for (i, b) in img.rgba.iter_mut().enumerate() {
                *b = (i * 31 % 251) as u8;
            }
            let d = super::encode_stored(&img);
            if let Ok(dir) = std::env::var("PNG_OUT") {
                std::fs::write(format!("{}/st_{}x{}.png", dir, w, h), &d).unwrap();
            }
            let p = crate::decode::decode(&d, "png").ok().unwrap();
            assert_eq!(p.image.rgba, img.rgba, "{}x{}", w, h);
        }
        // known value: CRC-32 of "123456789"
        assert_eq!(super::crc(b"123456789"), 0xCBF4_3926);
    }
}
