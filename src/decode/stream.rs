// Pictures as a stream of rows, so big ones are converted without ever being whole in memory: a source gives
// RGBA rows from the top, filters (colour, grey, mirror, size) pass them on, and the encoders take them.
use super::encode::Resample;
use super::Image;

/// RGBA rows from the top of a picture.
pub trait RowSource {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    /// Appends up to `max` next rows (width × 4 bytes each) to `out`; returns how many (0 at the end).
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize;
    /// Back to the first row (an encoder that looks at the picture twice).
    fn restart(&mut self);
    /// Whether some pixels may be transparent (true when it is not known).
    fn alpha(&self) -> bool;
    /// Whether all pixels are grey (false when it is not known).
    fn grey(&self) -> bool;
}

impl<T: RowSource + ?Sized> RowSource for &mut T {
    fn width(&self) -> usize {
        (**self).width()
    }
    fn height(&self) -> usize {
        (**self).height()
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        (**self).read(out, max)
    }
    fn restart(&mut self) {
        (**self).restart()
    }
    fn alpha(&self) -> bool {
        (**self).alpha()
    }
    fn grey(&self) -> bool {
        (**self).grey()
    }
}

/// Rows of a picture in memory.
pub struct ImageRows<'a> {
    img: &'a Image,
    y: usize,
    alpha: bool,
    grey: bool,
}

impl<'a> ImageRows<'a> {
    pub fn new(img: &'a Image) -> Self {
        let px = img.rgba.chunks_exact(4);
        let alpha = px.clone().any(|p| p[3] != 255);
        let grey = px.clone().all(|p| p[0] == p[1] && p[1] == p[2]);
        ImageRows { img, y: 0, alpha, grey }
    }

    /// Without looking at the pixels first (for an encoder that does not ask about alpha or grey).
    pub fn raw(img: &'a Image) -> Self {
        ImageRows { img, y: 0, alpha: true, grey: false }
    }
}

impl RowSource for ImageRows<'_> {
    fn width(&self) -> usize {
        self.img.w as usize
    }
    fn height(&self) -> usize {
        self.img.h as usize
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let w = self.img.w as usize;
        let n = max.min(self.img.h as usize - self.y);
        out.extend_from_slice(&self.img.rgba[self.y * w * 4..(self.y + n) * w * 4]);
        self.y += n;
        n
    }
    fn restart(&mut self) {
        self.y = 0;
    }
    fn alpha(&self) -> bool {
        self.alpha
    }
    fn grey(&self) -> bool {
        self.grey
    }
}

/// Appends exactly `rows` rows to `out` (a source that ends early gives empty rows).
pub fn read_rows(src: &mut dyn RowSource, out: &mut Vec<u8>, rows: usize) {
    let row = src.width() * 4;
    let end = out.len() + rows * row;
    while out.len() < end {
        let left = (end - out.len()) / row;
        if src.read(out, left) == 0 {
            break;
        }
    }
    out.resize(end, 0);
}

/// Reads the whole source into a picture.
#[cfg(test)]
pub fn collect(src: &mut dyn RowSource) -> Image {
    let (w, h) = (src.width(), src.height());
    let mut rgba = Vec::with_capacity(w * h * 4);
    while src.read(&mut rgba, 256) > 0 {}
    rgba.resize(w * h * 4, 0);
    Image { w: w as u32, h: h as u32, rgba }
}

/// Changes done to each row on its own: colours to sRGB, grey, mirrored.
pub struct RowOps<'a> {
    inner: Box<dyn RowSource + 'a>,
    pub srgb: Option<super::icc::Profile>,
    pub gray: bool,
    pub mirror: bool,
}

impl<'a> RowOps<'a> {
    pub fn new(inner: Box<dyn RowSource + 'a>) -> Self {
        RowOps { inner, srgb: None, gray: false, mirror: false }
    }
}

impl RowSource for RowOps<'_> {
    fn width(&self) -> usize {
        self.inner.width()
    }
    fn height(&self) -> usize {
        self.inner.height()
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let at = out.len();
        let n = self.inner.read(out, max);
        let w = self.inner.width();
        let new = &mut out[at..];
        if let Some(p) = &self.srgb {
            // in parts on all cores: the profile maths is the slow part
            let rows_per = n.div_ceil(super::threads_for(w * n, 16)).max(1);
            super::par_chunks(new, rows_per * w * 4, |_, c| p.to_srgb(c));
        }
        if self.gray {
            for p in new.chunks_exact_mut(4) {
                let y = ((p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19 + 128) >> 8) as u8;
                p[0] = y;
                p[1] = y;
                p[2] = y;
            }
        }
        if self.mirror {
            for row in new.chunks_exact_mut(w * 4) {
                for x in 0..w / 2 {
                    let (a, b) = (x * 4, (w - 1 - x) * 4);
                    for c in 0..4 {
                        row.swap(a + c, b + c);
                    }
                }
            }
        }
        n
    }
    fn restart(&mut self) {
        self.inner.restart();
    }
    fn alpha(&self) -> bool {
        self.inner.alpha()
    }
    fn grey(&self) -> bool {
        self.gray || self.inner.grey()
    }
}

/// The weights of one axis: for each new pixel the first source pixel and the weights from there.
pub fn weights(src: usize, dst: usize, filter: Resample) -> Vec<(usize, Vec<f32>)> {
    let radius = match filter {
        Resample::Bilinear => 1.0,
        Resample::Bicubic => 2.0,
        _ => 3.0,
    };
    let scale = src as f64 / dst as f64;
    let filt = scale.max(1.0);
    let support = radius * filt;
    (0..dst)
        .map(|i| {
            let c = (i as f64 + 0.5) * scale;
            let lo = ((c - support).floor().max(0.0)) as usize;
            let hi = ((c + support).ceil() as usize).min(src);
            let mut ws: Vec<f32> = (lo..hi)
                .map(|j| {
                    let x = (j as f64 + 0.5 - c) / filt;
                    let ax = x.abs();
                    let l = if radius == 1.0 {
                        (1.0 - ax).max(0.0)
                    } else if radius == 2.0 {
                        // Catmull-Rom (a = -0.5)
                        if ax < 1.0 {
                            1.5 * ax * ax * ax - 2.5 * ax * ax + 1.0
                        } else if ax < 2.0 {
                            -0.5 * ax * ax * ax + 2.5 * ax * ax - 4.0 * ax + 2.0
                        } else {
                            0.0
                        }
                    } else if x.abs() < 1e-9 {
                        1.0
                    } else if x.abs() >= 3.0 {
                        0.0
                    } else {
                        let px = std::f64::consts::PI * x;
                        3.0 * px.sin() * (px / 3.0).sin() / (px * px)
                    };
                    l as f32
                })
                .collect();
            let s: f32 = ws.iter().sum();
            if s != 0.0 {
                ws.iter_mut().for_each(|v| *v /= s);
            }
            (lo, ws)
        })
        .collect()
}

/// How a size change maps rows and columns.
struct Plan {
    w: usize,
    h: usize,
    nw: usize,
    nh: usize,
    filter: Resample,
    tx: Vec<(usize, Vec<f32>)>,
    ty: Vec<(usize, Vec<f32>)>,
}

impl Plan {
    /// The source rows new row `y` needs: `lo .. hi`.
    fn need(&self, y: usize) -> (usize, usize) {
        if self.filter == Resample::Nearest {
            let s = (((y as f64 + 0.5) * self.h as f64 / self.nh as f64) as usize).min(self.h - 1);
            (s, s + 1)
        } else {
            let (lo, ws) = &self.ty[y];
            (*lo, (lo + ws.len()).max(lo + 1).min(self.h))
        }
    }

    /// One source row at the new width (premultiplied; Nearest: the pixels as they are).
    fn across(&self, row: &[u8], out: &mut [[f32; 4]]) {
        if self.filter == Resample::Nearest {
            for (x, o) in out.iter_mut().enumerate() {
                let sx = (((x as f64 + 0.5) * self.w as f64 / self.nw as f64) as usize).min(self.w - 1);
                let p = &row[sx * 4..sx * 4 + 4];
                *o = [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32];
            }
            return;
        }
        let pre = |p: &[u8]| -> [f32; 4] {
            let a = p[3] as f32 / 255.0;
            [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, p[3] as f32]
        };
        for (x, o) in out.iter_mut().enumerate() {
            let (l, ws) = &self.tx[x];
            let mut acc = [0f32; 4];
            for (j, wt) in ws.iter().enumerate() {
                let s = pre(&row[(l + j) * 4..(l + j) * 4 + 4]);
                for c in 0..4 {
                    acc[c] += s[c] * wt;
                }
            }
            *o = acc;
        }
    }

    /// New row `y` from the rows across in `ring` (which starts at source row `from`).
    fn down(&self, y: usize, ring: &std::collections::VecDeque<Vec<[f32; 4]>>, from: usize, orow: &mut [u8]) {
        if self.filter == Resample::Nearest {
            for (o, s) in orow.chunks_exact_mut(4).zip(&ring[self.need(y).0 - from]) {
                for c in 0..4 {
                    o[c] = s[c] as u8;
                }
            }
            return;
        }
        let (l, ws) = &self.ty[y];
        for x in 0..self.nw {
            let mut acc = [0f32; 4];
            for (j, wt) in ws.iter().enumerate() {
                let s = ring[l + j - from][x];
                for c in 0..4 {
                    acc[c] += s[c] * wt;
                }
            }
            let a = acc[3].clamp(0.0, 255.0);
            let o = &mut orow[x * 4..x * 4 + 4];
            if a > 0.0 {
                let k = 255.0 / a;
                for c in 0..3 {
                    o[c] = (acc[c] * k).round().clamp(0.0, 255.0) as u8;
                }
            }
            o[3] = a.round() as u8;
        }
    }
}

/// A source at another size: only the few source rows the next new rows need are kept (resampled across,
/// premultiplied by alpha so transparent pixels do not darken the edges).
pub struct Resized<'a> {
    inner: Box<dyn RowSource + 'a>,
    plan: Plan,
    /// source rows resampled across: rows `ring_from ..`
    ring: std::collections::VecDeque<Vec<[f32; 4]>>,
    ring_from: usize,
    /// source rows read so far, new rows given so far
    sy: usize,
    oy: usize,
    raw: Vec<u8>,
}

impl<'a> Resized<'a> {
    pub fn new(inner: Box<dyn RowSource + 'a>, nw: usize, nh: usize, filter: Resample) -> Self {
        let (w, h) = (inner.width(), inner.height());
        let (nw, nh) = (nw.max(1), nh.max(1));
        let (tx, ty) = if filter == Resample::Nearest { (Vec::new(), Vec::new()) } else { (weights(w, nw, filter), weights(h, nh, filter)) };
        Resized { inner, plan: Plan { w, h, nw, nh, filter, tx, ty }, ring: Default::default(), ring_from: 0, sy: 0, oy: 0, raw: Vec::new() }
    }
}

impl RowSource for Resized<'_> {
    fn width(&self) -> usize {
        self.plan.nw
    }
    fn height(&self) -> usize {
        self.plan.nh
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let (w, h, nw, nh) = (self.plan.w, self.plan.h, self.plan.nw, self.plan.nh);
        let mut given = 0;
        if self.oy >= nh && self.sy < h {
            // all new rows are made: the source rows left are read anyway (a level of a DDS before this
            // one writes the rows that pass through it)
            while self.sy < h {
                self.raw.clear();
                let got = self.inner.read(&mut self.raw, (h - self.sy).min(256));
                if got == 0 {
                    break;
                }
                self.sy += got;
            }
        }
        while given < max && self.oy < nh {
            // new rows that can be made from the rows in hand
            let mut ready = 0;
            while self.oy + ready < nh && ready < max - given && self.plan.need(self.oy + ready).1 <= self.sy {
                ready += 1;
            }
            if ready > 0 {
                let at = out.len();
                out.resize(at + ready * nw * 4, 0);
                let oy = self.oy;
                let rows_per = ready.div_ceil(super::threads_for(nw * ready * 8, 16)).max(1);
                let (plan, ring, from) = (&self.plan, &self.ring, self.ring_from);
                super::par_chunks(&mut out[at..], rows_per * nw * 4, |k, chunk| {
                    for (r, orow) in chunk.chunks_mut(nw * 4).enumerate() {
                        plan.down(oy + k * rows_per + r, ring, from, orow);
                    }
                });
                self.oy += ready;
                given += ready;
                // rows no new row needs any more
                if self.oy < nh {
                    let lo = self.plan.need(self.oy).0;
                    while self.ring_from < lo && !self.ring.is_empty() {
                        self.ring.pop_front();
                        self.ring_from += 1;
                    }
                }
                continue;
            }
            if self.sy >= h {
                break;
            }
            // more source rows: as many as the next new rows need (at least a few, for the cores)
            let want = (self.plan.need((self.oy + 15).min(nh - 1)).1.saturating_sub(self.sy)).max(8).min(h - self.sy);
            self.raw.clear();
            let mut got = self.inner.read(&mut self.raw, want);
            if got == 0 {
                // a source that ends early: the missing rows are empty
                got = want;
                self.raw.resize(got * w * 4, 0);
            }
            let mut rows = vec![vec![[0f32; 4]; nw]; got];
            let (plan, raw) = (&self.plan, &self.raw);
            let rows_per = got.div_ceil(super::threads_for(w * got, 16)).max(1);
            super::par_chunks(&mut rows, rows_per, |k, chunk| {
                for (r, o) in chunk.iter_mut().enumerate() {
                    let i = k * rows_per + r;
                    plan.across(&raw[i * w * 4..(i + 1) * w * 4], o);
                }
            });
            self.ring.extend(rows);
            self.sy += got;
        }
        given
    }
    fn restart(&mut self) {
        self.inner.restart();
        self.ring.clear();
        self.ring_from = 0;
        self.sy = 0;
        self.oy = 0;
    }
    fn alpha(&self) -> bool {
        self.inner.alpha()
    }
    fn grey(&self) -> bool {
        self.inner.grey()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        for (i, p) in img.rgba.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            p.copy_from_slice(&[(x * 7 % 256) as u8, (y * 3 % 256) as u8, ((x ^ y) % 256) as u8, ((x + y) % 256) as u8]);
        }
        img
    }

    #[test]
    fn resized_rows_match_the_whole_resize() {
        let img = sample(301, 203);
        for f in [Resample::Lanczos, Resample::Bicubic, Resample::Bilinear, Resample::Nearest] {
            for (nw, nh) in [(97, 61), (640, 410), (301, 50), (12, 400)] {
                let whole = super::super::encode::resize_with(&img, nw, nh, f);
                let mut s = Resized::new(Box::new(ImageRows::new(&img)), nw as usize, nh as usize, f);
                let rows = collect(&mut s);
                assert!(rows.rgba == whole.rgba, "{:?} {}x{}", f as u8, nw, nh);
            }
        }
    }
}
