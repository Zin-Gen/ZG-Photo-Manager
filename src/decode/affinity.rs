// Affinity documents (.afphoto, .afdesign, .afpub, .af). The format is not documented, so only the pictures the
// file carries as plain PNG data are used: the document preview (the last PNG in the file) and, when one of the
// embedded full-size pictures shows the same thing, that one instead.
use super::{be32, png, Image, Picture};

pub fn is_affinity(d: &[u8]) -> bool {
    d.len() > 16 && d[0] == 0x00 && d[1] == 0xFF && &d[2..4] == b"KA"
}

/// Start and size (w, h) of every PNG stream in the file.
fn pngs(d: &[u8]) -> Vec<(usize, u32, u32)> {
    let sig: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    let mut v = Vec::new();
    let mut i = 0;
    while i + 33 <= d.len() {
        if d[i] == 137 && d[i..i + 8] == sig && &d[i + 12..i + 16] == b"IHDR" {
            let (w, h) = (be32(d, i + 16), be32(d, i + 20));
            if w > 0 && h > 0 && w < 65536 && h < 65536 {
                v.push((i, w, h));
                i += 33;
                continue;
            }
        }
        i += 1;
    }
    v
}

/// Byte length of the PNG starting at `s` (up to and including IEND).
fn png_len(d: &[u8], s: usize) -> usize {
    let mut p = s + 8;
    while p + 12 <= d.len() {
        let len = be32(d, p) as usize;
        if &d[p + 4..p + 8] == b"IEND" {
            return p + 12 - s;
        }
        p = p.saturating_add(12 + len);
    }
    d.len() - s
}

fn small(img: &Image, w: u32, h: u32) -> Vec<f32> {
    // box-filtered grey version, for comparing two pictures
    let mut out = vec![0f32; (w * h) as usize];
    let mut cnt = vec![0f32; (w * h) as usize];
    for y in 0..img.h {
        let ty = (y as u64 * h as u64 / img.h as u64) as u32;
        for x in 0..img.w {
            let tx = (x as u64 * w as u64 / img.w as u64) as u32;
            let o = ((y * img.w + x) * 4) as usize;
            let p = &img.rgba[o..o + 4];
            let a = p[3] as f32 / 255.0;
            let g = (p[0] as f32 * 0.3 + p[1] as f32 * 0.59 + p[2] as f32 * 0.11) * a + 128.0 * (1.0 - a);
            let k = (ty * w + tx) as usize;
            out[k] += g;
            cnt[k] += 1.0;
        }
    }
    for (o, c) in out.iter_mut().zip(cnt) {
        *o /= c.max(1.0);
    }
    out
}

/// The embedded preview only (enough for a thumbnail).
pub fn preview(d: &[u8]) -> Option<super::Image> {
    let &(ps, _, _) = pngs(d).last()?;
    png::decode(&d[ps..ps + png_len(d, ps)])
}

pub fn decode(d: &[u8]) -> Option<Picture> {
    let list = pngs(d);
    let &(ps, pw, ph) = list.last()?;
    let preview = png::decode(&d[ps..ps + png_len(d, ps)])?;
    // a larger embedded picture with the same proportions that looks like the preview?
    let ratio = pw as f32 / ph as f32;
    let mut cands: Vec<&(usize, u32, u32)> = list.iter().filter(|c| c.1 > pw && ((c.1 as f32 / c.2 as f32) / ratio - 1.0).abs() < 0.01).collect();
    cands.sort_by_key(|c| std::cmp::Reverse(c.1 as u64 * c.2 as u64));
    // a very tall picture must not make a huge comparison picture
    let (sw, sh) = (64u32, ((64.0 / ratio).round() as u32).clamp(1, 1024));
    let pv = small(&preview, sw, sh);
    for c in cands.into_iter().take(3) {
        if let Some(big) = png::decode(&d[c.0..c.0 + png_len(d, c.0)]) {
            let bv = small(&big, sw, sh);
            let diff: f32 = pv.iter().zip(&bv).map(|(a, b)| (a - b).abs()).sum::<f32>() / pv.len() as f32;
            if diff < 4.0 {
                let mut p = Picture::still("Affinity", big);
                p.detail = "embedded picture".into();
                return Some(p);
            }
        }
    }
    let mut p = Picture::still("Affinity", preview);
    p.detail = "preview only".into();
    Some(p)
}

#[cfg(test)]
mod preview_test {
    /// AFF_FILES="a b": size of the embedded preview
    #[test]
    #[ignore]
    fn preview_sizes() {
        for f in std::env::var("AFF_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let p = super::preview(&d).map(|i| (i.w, i.h));
            println!("{} preview {:?} pngs {:?}", f, p, super::pngs(&d).iter().map(|x| (x.1, x.2)).collect::<Vec<_>>());
        }
    }
}
