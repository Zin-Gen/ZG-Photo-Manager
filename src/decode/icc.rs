// ICC colour management: matrix/TRC RGB profiles (Adobe RGB, Display P3, ProPhoto, camera profiles…) are converted
// to sRGB by own code. Other profile types (CMYK, LUT-based) are left alone.
use super::{be16, be32, inflate, le32};

fn s15(d: &[u8], p: usize) -> f64 {
    be32(d, p) as i32 as f64 / 65536.0
}

enum Curve {
    Gamma(f64),
    Table(Vec<f64>),
    Para(u16, [f64; 7]),
}

impl Curve {
    fn eval(&self, x: f64) -> f64 {
        match self {
            Curve::Gamma(g) => x.powf(*g),
            Curve::Table(t) => {
                let f = x * (t.len() - 1) as f64;
                let i = (f.floor() as usize).min(t.len() - 2);
                let fr = f - i as f64;
                t[i] * (1.0 - fr) + t[i + 1] * fr
            }
            Curve::Para(ty, p) => {
                let (g, a, b, c, dd, e, f) = (p[0], p[1], p[2], p[3], p[4], p[5], p[6]);
                match ty {
                    0 => x.powf(g),
                    1 => if x >= -b / a { (a * x + b).max(0.0).powf(g) } else { 0.0 },
                    2 => if x >= -b / a { (a * x + b).max(0.0).powf(g) + c } else { c },
                    3 => if x >= dd { (a * x + b).max(0.0).powf(g) } else { c * x },
                    _ => if x >= dd { (a * x + b).max(0.0).powf(g) + e } else { c * x + f },
                }
            }
        }
    }
}

pub struct Profile {
    mat: [[f64; 3]; 3], // columns: r, g, b in XYZ (D50)
    trc: [Curve; 3],
}

fn tag<'a>(d: &'a [u8], sig: &[u8]) -> Option<&'a [u8]> {
    if d.len() < 132 {
        return None;
    }
    let n = be32(d, 128) as usize;
    for i in 0..n.min(200) {
        let e = 132 + i * 12;
        if e + 12 > d.len() {
            break;
        }
        if &d[e..e + 4] == sig {
            let (o, s) = (be32(d, e + 4) as usize, be32(d, e + 8) as usize);
            if o + s <= d.len() {
                return Some(&d[o..o + s]);
            }
        }
    }
    None
}

fn curve(t: &[u8]) -> Option<Curve> {
    if t.len() < 12 {
        return None;
    }
    match &t[0..4] {
        b"curv" => {
            let n = be32(t, 8) as usize;
            match n {
                0 => Some(Curve::Gamma(1.0)),
                1 if t.len() >= 14 => Some(Curve::Gamma(be16(t, 12) as f64 / 256.0)),
                1 => None,
                _ => {
                    if t.len() < 12 + 2 * n {
                        return None;
                    }
                    Some(Curve::Table((0..n).map(|i| be16(t, 12 + 2 * i) as f64 / 65535.0).collect()))
                }
            }
        }
        b"para" => {
            let ty = be16(t, 8);
            let cnt = [1, 3, 4, 5, 7].get(ty as usize).copied()?;
            if t.len() < 12 + 4 * cnt {
                return None;
            }
            let mut p = [0f64; 7];
            for (i, v) in p.iter_mut().enumerate().take(cnt) {
                *v = s15(t, 12 + 4 * i);
            }
            Some(Curve::Para(ty as u16, p))
        }
        _ => None,
    }
}

/// Profile description (for the Info panel).
pub fn description(d: &[u8]) -> Option<String> {
    let t = tag(d, b"desc")?;
    if t.len() < 16 {
        return None;
    }
    match &t[0..4] {
        b"desc" => {
            let n = be32(t, 8) as usize;
            let s = &t[12..(12 + n).min(t.len())];
            Some(String::from_utf8_lossy(s).trim_end_matches('\0').trim().to_string())
        }
        b"mluc" => {
            let (cnt, size) = (be32(t, 8) as usize, be32(t, 12) as usize);
            if cnt == 0 || size < 12 || t.len() < 28 {
                return None;
            }
            let (len, off) = (be32(t, 20) as usize, be32(t, 24) as usize);
            let s = t.get(off..off + len)?;
            let u: Vec<u16> = s.chunks_exact(2).map(|c| (c[0] as u16) << 8 | c[1] as u16).collect();
            Some(String::from_utf16_lossy(&u).trim_end_matches('\0').trim().to_string())
        }
        _ => None,
    }
}

pub fn parse(d: &[u8]) -> Option<Profile> {
    if d.len() < 132 || &d[16..20] != b"RGB " || &d[36..40] != b"acsp" {
        return None;
    }
    let xyz = |s: &[u8]| -> Option<[f64; 3]> {
        let t = tag(d, s)?;
        if t.len() < 20 || &t[0..4] != b"XYZ " {
            return None;
        }
        Some([s15(t, 8), s15(t, 12), s15(t, 16)])
    };
    let (r, g, b) = (xyz(b"rXYZ")?, xyz(b"gXYZ")?, xyz(b"bXYZ")?);
    let tr = curve(tag(d, b"rTRC")?)?;
    let tg = curve(tag(d, b"gTRC")?)?;
    let tb = curve(tag(d, b"bTRC")?)?;
    let mat = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    Some(Profile { mat, trc: [tr, tg, tb] })
}

// XYZ (D50, Bradford-adapted) → linear sRGB
const XYZ_TO_SRGB: [[f64; 3]; 3] = [[3.1338561, -1.6168667, -0.4906146], [-0.9787684, 1.9161415, 0.0334540], [0.0719453, -0.2289914, 1.4052427]];

fn srgb_encode(v: f64) -> f64 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}
fn srgb_decode(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

impl Profile {
    /// true when the profile is (practically) sRGB, so nothing has to be done.
    pub fn is_srgb(&self) -> bool {
        let m = self.matrix();
        let id = (0..3).all(|i| (0..3).all(|j| (m[i][j] - if i == j { 1.0 } else { 0.0 }).abs() < 0.02));
        id && self.trc.iter().all(|c| [0.1, 0.3, 0.5, 0.8].iter().all(|&x| (c.eval(x) - srgb_decode(x)).abs() < 0.01))
    }

    fn matrix(&self) -> [[f64; 3]; 3] {
        let mut m = [[0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = (0..3).map(|k| XYZ_TO_SRGB[i][k] * self.mat[k][j]).sum();
            }
        }
        m
    }

    /// Converts straight-alpha RGBA in place to sRGB (all cores).
    pub fn to_srgb(&self, rgba: &mut [u8]) {
        let lin: Vec<[f32; 256]> = self.trc.iter().map(|c| std::array::from_fn(|i| c.eval(i as f64 / 255.0).clamp(0.0, 1.0) as f32)).collect();
        let m = self.matrix().map(|r| r.map(|v| v as f32));
        let enc: Vec<u8> = (0..4096).map(|i| (srgb_encode(i as f64 / 4095.0) * 255.0 + 0.5) as u8).collect();
        let threads = super::threads_for(rgba.len() / 4, 16);
        let per = (rgba.len() / 4).div_ceil(threads).max(1) * 4;
        let (lin, enc) = (&lin, &enc);
        super::par_chunks(rgba, per, |_, chunk| {
            for p in chunk.chunks_exact_mut(4) {
                let (r, g, b) = (lin[0][p[0] as usize], lin[1][p[1] as usize], lin[2][p[2] as usize]);
                for (k, row) in m.iter().enumerate() {
                    let v = (row[0] * r + row[1] * g + row[2] * b).clamp(0.0, 1.0);
                    p[k] = enc[(v * 4095.0 + 0.5) as usize];
                }
            }
        });
    }
}

// ---- finding the profile in the files ----

pub fn from_jpeg(d: &[u8]) -> Option<Vec<u8>> {
    let mut parts: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut p = 2;
    while p + 4 <= d.len() {
        if d[p] != 0xFF {
            p += 1;
            continue;
        }
        let m = d[p + 1];
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if m == 0xFF || m == 0 || (0xD0..=0xD8).contains(&m) {
            p += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = be16(d, p + 2) as usize;
        if len < 2 || p + 2 + len > d.len() {
            break;
        }
        if m == 0xE2 && len > 16 && &d[p + 4..p + 16] == b"ICC_PROFILE\0" {
            parts.push((d[p + 16], d[p + 18..p + 2 + len].to_vec()));
        }
        p += 2 + len;
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort_by_key(|x| x.0);
    Some(parts.into_iter().flat_map(|x| x.1).collect())
}

pub fn from_png(d: &[u8]) -> Option<Vec<u8>> {
    let mut p = 8;
    while p + 8 <= d.len() {
        let len = be32(d, p) as usize;
        let t = &d[p + 4..p + 8];
        if t == b"iCCP" && p + 8 + len <= d.len() {
            let b = &d[p + 8..p + 8 + len];
            let z = b.iter().position(|&c| c == 0)?;
            return Some(inflate::zlib_to_vec(b.get(z + 2..)?, 16 << 20));
        }
        if t == b"IDAT" {
            break;
        }
        p += 12 + len;
    }
    None
}

pub fn from_webp(d: &[u8]) -> Option<Vec<u8>> {
    let mut p = 12;
    while p + 8 <= d.len() {
        let sz = le32(d, p + 4) as usize;
        if &d[p..p + 4] == b"ICCP" {
            return d.get(p + 8..p + 8 + sz).map(|s| s.to_vec());
        }
        p += 8 + ((sz + 1) & !1);
    }
    None
}
