// EXIF orientation from TIFF structures (JPEG APP1, PNG eXIf, WebP EXIF, TIFF itself).
use super::{be32, le32};

pub fn u16v(d: &[u8], p: usize, le: bool) -> u32 {
    if le { d[p] as u32 | (d[p + 1] as u32) << 8 } else { (d[p] as u32) << 8 | d[p + 1] as u32 }
}
pub fn u32v(d: &[u8], p: usize, le: bool) -> u32 {
    if le { le32(d, p) } else { be32(d, p) }
}

/// Orientation (1–8) from a TIFF structure in `d` (byte order mark at 0); 1 if absent.
pub fn orientation(d: &[u8]) -> u32 {
    let r = std::panic::catch_unwind(|| {
        if d.len() < 8 {
            return 1;
        }
        let le = match &d[0..2] {
            b"II" => true,
            b"MM" => false,
            _ => return 1,
        };
        if u16v(d, 2, le) != 42 {
            return 1;
        }
        let ifd = u32v(d, 4, le) as usize;
        if ifd < 8 || ifd + 2 > d.len() {
            return 1;
        }
        let n = u16v(d, ifd, le) as usize;
        for i in 0..n {
            let p = ifd + 2 + 12 * i;
            if p + 12 > d.len() {
                break;
            }
            if u16v(d, p, le) == 0x0112 && u16v(d, p + 2, le) == 3 {
                let o = u16v(d, p + 8, le);
                return if (1..=8).contains(&o) { o } else { 1 };
            }
        }
        1
    });
    r.unwrap_or(1)
}

/// Sets the orientation in a TIFF structure to 1, for a picture that is already turned.
pub fn set_upright(d: &mut [u8]) {
    if d.len() < 8 {
        return;
    }
    let le = d[0] == b'I';
    let ifd = u32v(d, 4, le) as usize;
    if ifd < 8 || ifd + 2 > d.len() {
        return;
    }
    for i in 0..u16v(d, ifd, le) as usize {
        let p = ifd + 2 + 12 * i;
        if p + 12 > d.len() {
            break;
        }
        if u16v(d, p, le) == 0x0112 && u16v(d, p + 2, le) == 3 {
            let one = if le { [1, 0] } else { [0, 1] };
            d[p + 8..p + 10].copy_from_slice(&one);
        }
    }
}

pub fn from_webp(d: &[u8]) -> u32 {
    let mut p = 12usize;
    while p + 8 <= d.len() {
        let sz = le32(d, p + 4) as usize;
        if &d[p..p + 4] == b"EXIF" {
            let mut s = p + 8;
            let e = (s + sz).min(d.len());
            if e > s + 6 && &d[s..s + 4] == b"Exif" {
                s += 6;
            }
            return orientation(&d[s..e]);
        }
        p += 8 + ((sz + 1) & !1);
    }
    1
}

pub fn from_png(d: &[u8]) -> u32 {
    let mut p = 8usize;
    while p + 8 <= d.len() {
        let len = be32(d, p) as usize;
        let t = &d[p + 4..p + 8];
        if t == b"eXIf" {
            let e = (p + 8 + len).min(d.len());
            return orientation(&d[p + 8..e]);
        }
        if t == b"IDAT" {
            break;
        }
        p += 12 + len;
    }
    1
}

// ---- EXIF details for the Info panel ----

fn ifd_entries(d: &[u8], off: usize, le: bool) -> Vec<(u32, u32, u32, usize)> {
    // (tag, type, count, value offset)
    let mut v = Vec::new();
    if off + 2 > d.len() {
        return v;
    }
    let n = u16v(d, off, le) as usize;
    for i in 0..n.min(500) {
        let p = off + 2 + 12 * i;
        if p + 12 > d.len() {
            break;
        }
        let (tag, typ, cnt) = (u16v(d, p, le), u16v(d, p + 2, le), u32v(d, p + 4, le));
        let size = match typ {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 => 4,
            5 | 10 => 8,
            _ => continue,
        } * cnt as usize;
        let vo = if size <= 4 { p + 8 } else { u32v(d, p + 8, le) as usize };
        // empty entries are skipped: their value would be read from outside the entry
        if cnt > 0 && vo + size <= d.len() {
            v.push((tag, typ, cnt, vo));
        }
    }
    v
}

fn ascii(d: &[u8], vo: usize, cnt: u32) -> String {
    String::from_utf8_lossy(&d[vo..vo + cnt as usize]).trim_end_matches('\0').trim().to_string()
}
fn rational(d: &[u8], vo: usize, le: bool, signed: bool) -> f64 {
    let (a, b) = (u32v(d, vo, le), u32v(d, vo + 4, le));
    if signed {
        if b == 0 { 0.0 } else { a as i32 as f64 / b as i32 as f64 }
    } else if b == 0 {
        0.0
    } else {
        a as f64 / b as f64
    }
}
/// A number stored as rational, or (by some writers) as a pair or a single integer.
fn num(d: &[u8], typ: u32, cnt: u32, vo: usize, le: bool) -> f64 {
    match typ {
        5 => rational(d, vo, le, false),
        10 => rational(d, vo, le, true),
        3 | 4 if cnt == 2 => {
            let w = if typ == 3 { 2 } else { 4 };
            let (a, b) = (int(d, typ, vo, le), int(d, typ, vo + w, le));
            if b == 0 { 0.0 } else { a as f64 / b as f64 }
        }
        3 | 4 => int(d, typ, vo, le) as f64,
        _ => 0.0,
    }
}
fn int(d: &[u8], typ: u32, vo: usize, le: bool) -> u32 {
    match typ {
        1 | 7 => d[vo] as u32,
        3 => u16v(d, vo, le),
        _ => u32v(d, vo, le),
    }
}
fn date(s: &str) -> String {
    // "2023:02:02 17:31:45" → "02.02.2023 17:31:45"
    let b = s.as_bytes();
    if b.len() >= 19 && b[..19].is_ascii() && b[4] == b':' && b[7] == b':' {
        format!("{}.{}.{} {}", &s[8..10], &s[5..7], &s[0..4], &s[11..19])
    } else {
        s.to_string()
    }
}

/// Readable EXIF fields from a TIFF structure (byte order mark at 0).
pub fn details(d: &[u8]) -> Vec<(String, String)> {
    let r = std::panic::catch_unwind(|| details_core(d));
    r.unwrap_or_default()
}

fn details_core(d: &[u8]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if d.len() < 8 {
        return out;
    }
    let le = match &d[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return out,
    };
    let ifd0 = u32v(d, 4, le) as usize;
    let (mut make, mut model, mut software, mut dt) = (String::new(), String::new(), String::new(), String::new());
    let (mut exif_off, mut gps_off) = (0usize, 0usize);
    for (tag, typ, cnt, vo) in ifd_entries(d, ifd0, le) {
        match tag {
            0x010F if typ == 2 => make = ascii(d, vo, cnt),
            0x0110 if typ == 2 => model = ascii(d, vo, cnt),
            0x0131 if typ == 2 => software = ascii(d, vo, cnt),
            0x0132 if typ == 2 => dt = ascii(d, vo, cnt),
            0x8769 => exif_off = int(d, typ, vo, le) as usize,
            0x8825 => gps_off = int(d, typ, vo, le) as usize,
            _ => {}
        }
    }
    let cam = if model.is_empty() {
        make.clone()
    } else if !make.is_empty() && !model.to_lowercase().starts_with(&make.to_lowercase().split_whitespace().next().unwrap_or("").to_string()) {
        format!("{} {}", make, model)
    } else {
        model.clone()
    };
    if !cam.is_empty() {
        out.push(("Camera".into(), cam));
    }
    let mut taken = String::new();
    let mut exp = Vec::new();
    if exif_off > 0 {
        let (mut lens, mut t, mut f, mut iso, mut fl, mut fl35, mut bias, mut flash) = (String::new(), 0.0, 0.0, 0u32, 0.0, 0u32, None, None);
        for (tag, typ, cnt, vo) in ifd_entries(d, exif_off, le) {
            match tag {
                0xA434 if typ == 2 => lens = ascii(d, vo, cnt),
                0x829A => t = num(d, typ, cnt, vo, le),
                0x829D => f = num(d, typ, cnt, vo, le),
                0x8827 => iso = int(d, typ, vo, le),
                0x9003 if typ == 2 => taken = ascii(d, vo, cnt),
                0x920A => fl = num(d, typ, cnt, vo, le),
                0xA405 => fl35 = int(d, typ, vo, le),
                0x9204 => bias = Some(num(d, typ, cnt, vo, le)),
                0x9209 => flash = Some(int(d, typ, vo, le)),
                _ => {}
            }
        }
        if !lens.is_empty() {
            out.push(("Lens".into(), lens));
        }
        if t > 0.0 {
            exp.push(("Exposure".into(), if t < 0.5 { format!("1/{} s", (1.0 / t).round()) } else { format!("{} s", (t * 10.0).round() / 10.0) }));
        }
        if f > 0.0 {
            exp.push(("Aperture".into(), format!("f/{}", (f * 10.0).round() / 10.0)));
        }
        if iso > 0 {
            exp.push(("ISO".into(), iso.to_string()));
        }
        if fl > 0.0 {
            let s = format!("{} mm", (fl * 10.0).round() / 10.0);
            exp.push(("Focal length".into(), if fl35 > 0 { format!("{} ({} mm full frame)", s, fl35) } else { s }));
        }
        if let Some(b) = bias {
            if b.abs() > 0.001 {
                exp.push(("Exposure bias".into(), format!("{:+.1} EV", b)));
            }
        }
        if let Some(fv) = flash {
            exp.push(("Flash".into(), if fv & 1 != 0 { "Fired".into() } else { "Off".into() }));
        }
    }
    if taken.is_empty() {
        taken = dt.clone();
    }
    if !taken.is_empty() {
        out.push(("Taken".into(), date(&taken)));
    }
    out.extend(exp);
    if !software.is_empty() {
        out.push(("Software".into(), software));
    }
    if gps_off > 0 {
        let (mut lat, mut lon, mut lat_ref, mut lon_ref, mut alt) = (None, None, 'N', 'E', None);
        for (tag, typ, cnt, vo) in ifd_entries(d, gps_off, le) {
            let deg = |vo: usize| rational(d, vo, le, false) + rational(d, vo + 8, le, false) / 60.0 + rational(d, vo + 16, le, false) / 3600.0;
            match tag {
                1 if typ == 2 => lat_ref = d[vo] as char,
                2 if typ == 5 && cnt >= 3 => lat = Some(deg(vo)),
                3 if typ == 2 => lon_ref = d[vo] as char,
                4 if typ == 5 && cnt >= 3 => lon = Some(deg(vo)),
                6 if typ == 5 => alt = Some(rational(d, vo, le, false)),
                _ => {}
            }
        }
        if let (Some(a), Some(o)) = (lat, lon) {
            out.push(("GPS".into(), format!("{:.5}° {}, {:.5}° {}", a, lat_ref, o, lon_ref)));
            if let Some(h) = alt {
                out.push(("Altitude".into(), format!("{:.0} m", h)));
            }
        }
    }
    out
}

/// EXIF TIFF structure of a JPEG (APP1 "Exif").
pub fn tiff_of_jpeg(d: &[u8]) -> Option<&[u8]> {
    let mut p = 2;
    while p + 4 <= d.len() {
        if d[p] != 0xFF {
            p += 1;
            continue;
        }
        let m = d[p + 1];
        if m == 0xDA || m == 0xD9 {
            return None;
        }
        if m == 0xFF || m == 0 || (0xD0..=0xD8).contains(&m) {
            p += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = super::be16(d, p + 2) as usize;
        if len < 2 || p + 2 + len > d.len() {
            return None;
        }
        if m == 0xE1 && len > 10 && &d[p + 4..p + 10] == b"Exif\0\0" {
            return Some(&d[p + 10..p + 2 + len]);
        }
        p += 2 + len;
    }
    None
}

pub fn tiff_of_png(d: &[u8]) -> Option<&[u8]> {
    let mut p = 8usize;
    while p + 8 <= d.len() {
        let len = be32(d, p) as usize;
        if &d[p + 4..p + 8] == b"eXIf" {
            return d.get(p + 8..p + 8 + len);
        }
        if &d[p + 4..p + 8] == b"IDAT" {
            return None;
        }
        p += 12 + len;
    }
    None
}

pub fn tiff_of_webp(d: &[u8]) -> Option<&[u8]> {
    let mut p = 12usize;
    while p + 8 <= d.len() {
        let sz = le32(d, p + 4) as usize;
        if &d[p..p + 4] == b"EXIF" {
            let mut s = p + 8;
            let e = (s + sz).min(d.len());
            if e > s + 6 && &d[s..s + 4] == b"Exif" {
                s += 6;
            }
            return Some(&d[s..e]);
        }
        p += 8 + ((sz + 1) & !1);
    }
    None
}
