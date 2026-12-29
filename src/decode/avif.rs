// AVIF: the container (ISO BMFF boxes), tiles, alpha, colours and rotation; the pictures inside are AV1, see av1/.
// Still pictures; of an AVIF animation the still picture stored with it is shown.
use super::{be16, be32, Image, Picture};

thread_local! {
    /// Quantizer (0 = lossless … 255) of the picture decoded last on this thread, for the quality estimate.
    pub static LAST_Q: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// AVIF by its "ftyp" box, whatever the extension says (HEIC has other brands).
pub fn is_avif(d: &[u8]) -> bool {
    if d.len() < 16 || &d[4..8] != b"ftyp" {
        return false;
    }
    let end = (be32(d, 0) as usize).min(d.len());
    let brand = |b: &[u8]| b == b"avif" || b == b"avis";
    brand(&d[8..12]) || (end > 16 && d[16..end].chunks_exact(4).any(brand))
}

// ---- container ----

/// The boxes in `d`: type and contents.
fn boxes(d: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut v = Vec::new();
    let mut p = 0usize;
    while p + 8 <= d.len() {
        let mut size = be32(d, p) as u64;
        let mut head = 8;
        if size == 1 && p + 16 <= d.len() {
            size = (be32(d, p + 8) as u64) << 32 | be32(d, p + 12) as u64;
            head = 16;
        } else if size == 0 {
            size = (d.len() - p) as u64;
        }
        if size < head as u64 {
            break;
        }
        // a cut-off file: what is there
        let end = (p as u64).saturating_add(size).min(d.len() as u64) as usize;
        if p + head > end {
            break;
        }
        v.push((&d[p + 4..p + 8], &d[p + head..end]));
        p = end;
    }
    v
}

fn child<'a>(d: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    boxes(d).into_iter().find(|b| b.0 == name).map(|b| b.1)
}

/// Reads big-endian numbers one after the other; None at the end of the data.
struct Rd<'a>(&'a [u8], usize);

impl Rd<'_> {
    fn n(&mut self, bytes: usize) -> Option<u64> {
        let s = self.0.get(self.1..self.1 + bytes)?;
        self.1 += bytes;
        Some(s.iter().fold(0, |a, &b| a << 8 | b as u64))
    }
}

struct Item {
    id: u32,
    kind: [u8; 4],
    in_idat: bool,
    /// offset, length (0 = to the end)
    extents: Vec<(u64, u64)>,
    /// indices into `Meta::props`
    props: Vec<usize>,
}

struct Meta<'a> {
    file: &'a [u8],
    idat: &'a [u8],
    primary: u32,
    items: Vec<Item>,
    props: Vec<(&'a [u8], &'a [u8])>,
    /// type, from, to
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
}

impl<'a> Meta<'a> {
    fn new(d: &'a [u8]) -> Option<Self> {
        let m = child(d, b"meta")?.get(4..)?;
        let mut s = Meta { file: d, idat: child(m, b"idat").unwrap_or(&[]), primary: 0, items: Vec::new(), props: Vec::new(), refs: Vec::new() };

        let b = child(m, b"pitm")?;
        s.primary = Rd(b, 4).n(if *b.first()? == 0 { 2 } else { 4 })? as u32;

        let b = child(m, b"iinf")?;
        for (t, e) in boxes(b.get(if *b.first()? == 0 { 6 } else { 8 }..)?) {
            if t != b"infe" || e.len() < 12 || e[0] < 2 {
                continue;
            }
            let mut r = Rd(e, 4);
            let id = r.n(if e[0] == 2 { 2 } else { 4 })? as u32;
            r.n(2)?;
            let kind = (r.n(4)? as u32).to_be_bytes();
            s.items.push(Item { id, kind, in_idat: false, extents: Vec::new(), props: Vec::new() });
        }

        let b = child(m, b"iloc")?;
        let ver = *b.first()?;
        let mut r = Rd(b, 4);
        let sizes = r.n(2)? as usize;
        let (so, sl, sb, si) = (sizes >> 12, sizes >> 8 & 15, sizes >> 4 & 15, if ver > 0 { sizes & 15 } else { 0 });
        if so > 8 || sl > 8 || sb > 8 || si > 8 {
            return None;
        }
        for _ in 0..r.n(if ver < 2 { 2 } else { 4 })? {
            let id = r.n(if ver < 2 { 2 } else { 4 })? as u32;
            let method = if ver > 0 { r.n(2)? & 15 } else { 0 };
            r.n(2)?;
            let base = r.n(sb)?;
            let mut ext = Vec::new();
            for _ in 0..r.n(2)? {
                r.n(si)?;
                let (o, l) = (r.n(so)?, r.n(sl)?);
                ext.push((base.checked_add(o)?, l));
            }
            if let Some(i) = s.items.iter_mut().find(|i| i.id == id && method < 2) {
                i.in_idat = method == 1;
                i.extents = ext;
            }
        }

        if let Some(b) = child(m, b"iprp") {
            s.props = child(b, b"ipco").map(boxes).unwrap_or_default();
            for (t, b) in boxes(b) {
                if t != b"ipma" || b.len() < 8 {
                    continue;
                }
                let (long_id, long_ix) = (b[0] > 0, b[3] & 1 != 0);
                let mut r = Rd(b, 4);
                for _ in 0..r.n(4)? {
                    let id = r.n(if long_id { 4 } else { 2 })? as u32;
                    let mut list = Vec::new();
                    for _ in 0..r.n(1)? {
                        let ix = if long_ix { r.n(2)? & 0x7fff } else { r.n(1)? & 0x7f } as usize;
                        if ix > 0 && ix <= s.props.len() {
                            list.push(ix - 1);
                        }
                    }
                    if let Some(i) = s.items.iter_mut().find(|i| i.id == id) {
                        i.props.extend(list);
                    }
                }
            }
        }

        if let Some(b) = child(m, b"iref") {
            let w = if *b.first()? == 0 { 2 } else { 4 };
            for (t, e) in boxes(b.get(4..)?) {
                let mut r = Rd(e, 0);
                let from = r.n(w)? as u32;
                let mut to = Vec::new();
                for _ in 0..r.n(2)? {
                    to.push(r.n(w)? as u32);
                }
                s.refs.push((t.try_into().ok()?, from, to));
            }
        }
        Some(s)
    }

    fn item(&self, id: u32) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    fn data(&self, it: &Item) -> Option<Vec<u8>> {
        let src = if it.in_idat { self.idat } else { self.file };
        let mut v = Vec::new();
        for &(o, l) in &it.extents {
            let o = usize::try_from(o).ok().filter(|&o| o < src.len())?;
            let e = if l == 0 { src.len() } else { o.saturating_add(usize::try_from(l).ok()?).min(src.len()) };
            // extents that overlap must not add up to more than the file
            if v.len() + (e - o) > src.len() {
                return None;
            }
            v.extend_from_slice(&src[o..e]);
        }
        Some(v)
    }

    fn props<'s>(&'s self, it: &'s Item, name: &'s [u8]) -> impl Iterator<Item = &'a [u8]> + 's {
        it.props.iter().map(|&i| self.props[i]).filter(move |p| p.0 == name).map(|p| p.1)
    }

    fn size(&self, it: &Item) -> Option<(u32, u32)> {
        let b = self.props(it, b"ispe").next().filter(|b| b.len() >= 12)?;
        Some((be32(b, 4), be32(b, 8)))
    }

    /// The items `from` refers to with references of this type.
    fn refs(&self, kind: &[u8], from: u32) -> Vec<u32> {
        self.refs.iter().filter(|r| r.0 == kind && r.1 == from).flat_map(|r| r.2.iter().copied()).collect()
    }

    /// The item with the transparency of the picture.
    fn alpha(&self) -> Option<&Item> {
        self.refs.iter().filter(|r| &r.0 == b"auxl" && r.2.contains(&self.primary)).filter_map(|r| self.item(r.1)).find(|i| {
            self.props(i, b"auxC").any(|b| b.get(4..).is_some_and(|s| s.starts_with(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0") || s.starts_with(b"urn:mpeg:hevc:2015:auxid:1\0")))
        })
    }

    /// Rotation and mirroring as one EXIF orientation.
    fn orientation(&self) -> u32 {
        let Some(it) = self.item(self.primary) else { return 1 };
        let mut o = 1usize;
        // quarter turns anticlockwise, then the mirror, in the order they are listed
        for &i in &it.props {
            let (t, b) = self.props[i];
            let Some(&v) = b.first() else { continue };
            if t == b"irot" {
                for _ in 0..v & 3 {
                    o = [0, 8, 5, 6, 7, 4, 1, 2, 3][o];
                }
            } else if t == b"imir" {
                // 0: top and bottom change places, 1: left and right
                o = if v & 1 == 0 { [0, 4, 3, 2, 1, 8, 7, 6, 5][o] } else { [0, 2, 1, 4, 3, 6, 5, 8, 7][o] };
            }
        }
        o as u32
    }
}

pub fn size(d: &[u8]) -> Option<(u32, u32)> {
    let m = Meta::new(d)?;
    let (w, h) = m.size(m.item(m.primary)?)?;
    Some(if m.orientation() >= 5 { (h, w) } else { (w, h) })
}

pub fn icc(d: &[u8]) -> Option<Vec<u8>> {
    let m = Meta::new(d)?;
    let it = m.item(m.primary)?;
    let r = m.props(it, b"colr").find(|b| b.starts_with(b"prof") || b.starts_with(b"rICC")).map(|b| b[4..].to_vec());
    r
}

/// EXIF as a TIFF structure. The picture is already turned (AVIF has its own rotation, the one in EXIF does not
/// count), so the orientation in it is set to upright.
pub fn exif(d: &[u8]) -> Option<Vec<u8>> {
    let m = Meta::new(d)?;
    let it = m.items.iter().find(|i| &i.kind == b"Exif")?;
    let b = m.data(it)?;
    let mut t = b.get(4 + be32(b.get(..4)?, 0) as usize..)?.to_vec();
    super::exif::set_upright(&mut t);
    Some(t)
}

// ---- AV1 ----

/// One decoded AV1 picture: planes with 16 bits per sample.
struct Planes {
    w: usize,
    h: usize,
    /// width and height of the colour planes; 0 without colours
    cw: usize,
    ch: usize,
    max: f32,
    y: Vec<u16>,
    u: Vec<u16>,
    v: Vec<u16>,
    matrix: u32,
    full: bool,
    q: u32,
}

fn decode_av1(data: &[u8]) -> Option<Planes> {
    let mut f = super::av1::decode(data)?;
    let (cw, ch) = if f.mono { (0, 0) } else { ((f.w + f.ssx) >> f.ssx, (f.h + f.ssy) >> f.ssy) };
    Some(Planes {
        w: f.w,
        h: f.h,
        cw,
        ch,
        max: ((1u32 << f.depth) - 1) as f32,
        y: f.take(0),
        u: f.take(1),
        v: f.take(2),
        matrix: f.matrix,
        full: f.full,
        q: f.q,
    })
}

/// The one or more AV1 pictures of an item: columns, output size and the tiles (one column without a grid).
struct Tiles {
    cols: usize,
    w: u32,
    h: u32,
    list: Vec<Planes>,
}

fn tiles(m: &Meta, it: &Item) -> Option<Tiles> {
    if &it.kind == b"av01" {
        let p = decode_av1(&m.data(it)?)?;
        return Some(Tiles { cols: 1, w: p.w as u32, h: p.h as u32, list: vec![p] });
    }
    if &it.kind != b"grid" {
        return None;
    }
    let g = m.data(it)?;
    let n = if *g.get(1)? & 1 == 0 { 2 } else { 4 };
    let mut r = Rd(&g, 2);
    let (rows, cols) = (r.n(1)? as usize + 1, r.n(1)? as usize + 1);
    let (w, h) = (r.n(n)? as u32, r.n(n)? as u32);
    let ids = m.refs(b"dimg", it.id);
    if ids.len() != rows * cols || w == 0 || h == 0 || w as u64 * h as u64 > super::max_pixels() {
        return None;
    }
    let mut list: Vec<Planes> = Vec::new();
    for id in ids {
        let t = m.item(id).filter(|t| &t.kind == b"av01")?;
        let p = decode_av1(&m.data(t)?)?;
        // all tiles have the same size and together cover the picture
        if p.w * cols < w as usize || p.h * rows < h as usize || list.first().is_some_and(|f| (f.w, f.h) != (p.w, p.h)) {
            return None;
        }
        list.push(p);
    }
    Some(Tiles { cols, w, h, list })
}

impl Tiles {
    /// Runs `f(tile, row in the tile, output pixels)` for each piece of a row, on all cores.
    fn each_row(&self, img: &mut Image, f: impl Fn(&Planes, usize, &mut [u8]) + Sync) {
        let (tw, th) = (self.list[0].w, self.list[0].h);
        let line = self.w as usize * 4;
        let rows = (self.h as usize).div_ceil(super::threads_for(self.w as usize * self.h as usize, 16)).max(1);
        super::par_chunks(&mut img.rgba, rows * line, |i, part| {
            for (k, row) in part.chunks_exact_mut(line).enumerate() {
                let y = i * rows + k;
                for (x, out) in row.chunks_mut(tw * 4).enumerate() {
                    f(&self.list[y / th * self.cols + x], y % th, out);
                }
            }
        });
    }
}

/// Weights of red and blue in the brightness for a matrix number (ITU-T H.273).
fn weights(matrix: u32) -> (f32, f32) {
    match matrix {
        1 | 12 => (0.2126, 0.0722),
        4 => (0.30, 0.11),
        7 => (0.212, 0.087),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    }
}

/// One row of a tile to RGB. Smaller colour planes are enlarged smoothly: each pixel mixes its nearest
/// colour samples 3:1 in each direction, like in JPEG and WebP.
fn to_rgb(p: &Planes, matrix: u32, full: bool, y: usize, out: &mut [u8]) {
    let unit = (p.max + 1.0) / 256.0;
    let (y0, ys, cs) = if full { (0.0, 1.0 / p.max, 1.0 / p.max) } else { (16.0 * unit, 1.0 / (219.0 * unit), 1.0 / (224.0 * unit)) };
    let mid = 128.0 * unit;
    let luma = &p.y[y * p.w..(y + 1) * p.w];
    let put = |o: &mut [u8], r: f32, g: f32, b: f32| {
        // "as" limits to 0–255
        o[0] = (r * 255.0 + 0.5) as u8;
        o[1] = (g * 255.0 + 0.5) as u8;
        o[2] = (b * 255.0 + 0.5) as u8;
        o[3] = 255;
    };
    if p.cw == 0 {
        for (o, &l) in out.chunks_exact_mut(4).zip(luma) {
            let l = (l as f32 - y0) * ys;
            put(o, l, l, l);
        }
        return;
    }
    // the nearest sample and the second nearest one on the other side, at the edge the same again
    let near = |i: usize, n: usize, half: bool| {
        if !half {
            return (i, i);
        }
        let a = i / 2;
        (a, if i % 2 == 0 { a.saturating_sub(1) } else { (a + 1).min(n - 1) })
    };
    let (hx, hy) = (p.cw != p.w, p.ch != p.h);
    let (r0, r1) = near(y, p.ch, hy);
    let (kr, kb) = weights(matrix);
    let kg = 1.0 - kr - kb;
    for (x, (o, &l)) in out.chunks_exact_mut(4).zip(luma).enumerate() {
        let (c0, c1) = near(x, p.cw, hx);
        let at = |c: &[u16]| {
            let a = c[r0 * p.cw + c0] as f32 * 3.0 + c[r0 * p.cw + c1] as f32;
            let b = c[r1 * p.cw + c0] as f32 * 3.0 + c[r1 * p.cw + c1] as f32;
            (a * 3.0 + b) / 16.0
        };
        let (u, v) = (at(&p.u), at(&p.v));
        if matrix == 0 {
            // the planes are green, blue and red
            put(o, (v - y0) * ys, (l as f32 - y0) * ys, (u - y0) * ys);
            continue;
        }
        let l = (l as f32 - y0) * ys;
        let (cb, cr) = ((u - mid) * cs, (v - mid) * cs);
        if matrix == 8 {
            // YCgCo
            put(o, l - cb + cr, l + cb, l - cb - cr);
            continue;
        }
        let r = l + 2.0 * (1.0 - kr) * cr;
        let b = l + 2.0 * (1.0 - kb) * cb;
        put(o, r, (l - kr * r - kb * b) / kg, b);
    }
}

pub fn decode(d: &[u8]) -> Option<Picture> {
    let m = Meta::new(d)?;
    let it = m.item(m.primary)?;
    let t = tiles(&m, it)?;
    // the colour description of the file goes before the one in the AV1 data
    let nclx = m.props(it, b"colr").find(|b| b.starts_with(b"nclx") && b.len() >= 11);
    let first = &t.list[0];
    let (matrix, full) = nclx.map_or((first.matrix, first.full), |b| (be16(b, 8), b[10] & 0x80 != 0));
    let q = t.list.iter().map(|p| p.q).max().unwrap_or(0);
    let bits = (first.max + 1.0).log2() as u32;
    let mut img = Image::try_new(t.w, t.h)?;
    t.each_row(&mut img, |p, y, out| to_rgb(p, matrix, full, y, out));
    drop(t);
    if let Some(a) = m.alpha() {
        // a damaged alpha picture: the colours are still shown
        if let Some(t) = tiles(&m, a).filter(|t| (t.w, t.h) == (img.w, img.h)) {
            t.each_row(&mut img, |p, y, out| {
                let unit = (p.max + 1.0) / 256.0;
                let (lo, range) = if p.full { (0.0, p.max) } else { (16.0 * unit, 219.0 * unit) };
                for (o, &v) in out.chunks_exact_mut(4).zip(&p.y[y * p.w..]) {
                    o[3] = ((v as f32 - lo) * 255.0 / range + 0.5) as u8;
                }
            });
            if m.refs(b"prem", m.primary).contains(&a.id) {
                for p in img.rgba.chunks_exact_mut(4) {
                    let a = p[3] as u32;
                    if a > 0 && a < 255 {
                        for c in &mut p[..3] {
                            *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                        }
                    }
                }
            }
        }
    }
    LAST_Q.with(|c| c.set(q));
    let o = m.orientation();
    let mut pic = Picture::still("AVIF", if o > 1 { super::orient(&img, o) } else { img });
    if bits > 8 {
        pic.detail = format!("{} bit", bits);
    }
    Some(pic)
}

#[cfg(test)]
mod tests {
    /// 16 × 8, left half red, right half blue, to be turned right by 90°.
    #[rustfmt::skip]
    const TURNED: &[u8] = &[
        0, 0, 0, 32, 102, 116, 121, 112, 97, 118, 105, 102, 0, 0, 0, 0, 97, 118, 105, 102, 109, 105, 102, 49,
        109, 105, 97, 102, 77, 65, 49, 65, 0, 0, 0, 245, 109, 101, 116, 97, 0, 0, 0, 0, 0, 0, 0, 33,
        104, 100, 108, 114, 0, 0, 0, 0, 0, 0, 0, 0, 112, 105, 99, 116, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 14, 112, 105, 116, 109, 0, 0, 0, 0, 0, 1, 0, 0, 0, 30, 105,
        108, 111, 99, 0, 0, 0, 0, 68, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 1, 29, 0, 0, 0,
        56, 0, 0, 0, 40, 105, 105, 110, 102, 0, 0, 0, 0, 0, 1, 0, 0, 0, 26, 105, 110, 102, 101, 2,
        0, 0, 0, 0, 1, 0, 0, 97, 118, 48, 49, 67, 111, 108, 111, 114, 0, 0, 0, 0, 116, 105, 112, 114,
        112, 0, 0, 0, 84, 105, 112, 99, 111, 0, 0, 0, 20, 105, 115, 112, 101, 0, 0, 0, 0, 0, 0, 0,
        16, 0, 0, 0, 8, 0, 0, 0, 16, 112, 105, 120, 105, 0, 0, 0, 0, 3, 8, 8, 8, 0, 0, 0,
        12, 97, 118, 49, 67, 129, 32, 0, 0, 0, 0, 0, 19, 99, 111, 108, 114, 110, 99, 108, 120, 0, 1, 0,
        13, 0, 6, 128, 0, 0, 0, 9, 105, 114, 111, 116, 3, 0, 0, 0, 24, 105, 112, 109, 97, 0, 0, 0,
        0, 0, 0, 0, 1, 0, 1, 5, 1, 2, 131, 4, 133, 0, 0, 0, 64, 109, 100, 97, 116, 18, 0, 10,
        8, 56, 12, 191, 180, 128, 134, 131, 72, 50, 42, 18, 2, 67, 74, 128, 65, 4, 31, 32, 0, 0, 255, 209,
        61, 4, 130, 153, 133, 253, 236, 206, 102, 250, 91, 210, 75, 157, 151, 139, 41, 88, 227, 85, 133, 238, 27, 23,
        36, 82, 34, 239, 57,
    ];

    #[test]
    fn avif_named_jpg() {
        let p = crate::decode::decode(TURNED, "jpg").unwrap();
        assert_eq!((p.format, p.image.w, p.image.h), ("AVIF", 8, 16));
        assert_eq!(super::size(TURNED), Some((8, 16)));
        let near = |x: usize, y: usize, c: [i32; 3]| {
            let o = (y * 8 + x) * 4;
            (0..3).all(|i| (p.image.rgba[o + i] as i32 - c[i]).abs() < 12)
        };
        assert!(near(4, 2, [200, 40, 40]) && near(4, 13, [30, 60, 200]));
        // the pixels are turned already, so a converted copy must not be turned again
        let s = crate::decode::decode_source(TURNED, "jpg").unwrap();
        assert_eq!((s.orientation, s.image.w, s.image.h), (1, 8, 16));
        for t in [&b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0"[..], b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0"] {
            let mut t = t.to_vec();
            assert_eq!(crate::decode::exif::orientation(&t), 6);
            crate::decode::exif::set_upright(&mut t);
            assert_eq!(crate::decode::exif::orientation(&t), 1);
        }
    }

    #[test]
    fn damaged_avif_is_refused() {
        for n in 0..TURNED.len() {
            let _ = crate::decode::decode(&TURNED[..n], "avif");
        }
        assert!(crate::decode::decode(&TURNED[..TURNED.len() / 2], "avif").is_err());
    }
}
