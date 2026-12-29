// Image decoders. All formats are read by own code (ported from Picture Sorter and extended), no image libraries.
pub mod affinity;
pub mod anim;
mod av1;
pub mod avif;
mod bc7tab;
pub mod bmp;
pub mod dds;
pub mod dds_enc;
pub mod encode;
pub mod exif;
pub mod gif;
pub mod gif_enc;
pub mod inflate;
pub mod jpeg;
pub mod jpeg_enc;
pub mod png;
pub mod psd;
pub mod stream;
pub mod icc;
pub mod tga;
pub mod tiff;
pub mod webp;

/// Picture in straight (not premultiplied) RGBA, 8 bits per channel, rows top to bottom.
#[derive(Clone)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// Whether a file of `data_len` bytes can hold `decoded` bytes of picture data, given how much the format can
/// expand at most (`ratio`). Header numbers are checked with this before memory is taken for them: a 35-byte file
/// must not ask for gigabytes. Small results always pass, so cut-off files still show what they have.
pub fn plausible(decoded: u64, data_len: u64, ratio: u64) -> bool {
    decoded <= 64 << 20 || decoded <= data_len.saturating_mul(ratio)
}

/// Worker threads for a picture of this many pixels: one below half a megapixel (a thumbnail from the cache is
/// faster than starting threads, and thumbnails already run side by side), more for large pictures.
pub fn threads_for(pixels: usize, cap: usize) -> usize {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    (pixels / 500_000).clamp(1, cores.min(cap))
}

/// Runs `f(index, chunk)` for each `chunk`-sized piece of `data`, on worker threads when there is more than one
/// piece, in place otherwise (no thread is started for small pictures).
pub fn par_chunks<T: Send>(data: &mut [T], chunk: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let chunk = chunk.max(1);
    if data.len() <= chunk {
        f(0, data);
        return;
    }
    let f = &f;
    std::thread::scope(|s| {
        for (i, c) in data.chunks_mut(chunk).enumerate() {
            s.spawn(move || f(i, c));
        }
    });
}

/// Upper limits of expansion (decoded bytes per stored byte), generous on purpose.
pub const RATIO_RAW: u64 = 4;
pub const RATIO_RLE: u64 = 130;
pub const RATIO_DEFLATE: u64 = 1040;
pub const RATIO_LZW: u64 = 4096;

/// A zeroed buffer; a large one is reserved first, so a failed allocation gives None instead of ending the program
/// (Rust aborts on out-of-memory, which no catch_unwind stops).
pub fn zeroed<T: Clone + Default>(n: usize) -> Option<Vec<T>> {
    let bytes = n.checked_mul(std::mem::size_of::<T>())?;
    if bytes < 256 << 20 {
        return Some(vec![T::default(); n]);
    }
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, T::default());
    Some(v)
}

impl Image {
    pub fn new(w: u32, h: u32) -> Image {
        Image { w, h, rgba: vec![0u8; w as usize * h as usize * 4] }
    }

    /// Like `new`, for picture-sized buffers: None when the memory is not there.
    pub fn try_new(w: u32, h: u32) -> Option<Image> {
        Some(Image { w, h, rgba: zeroed((w as usize).checked_mul(h as usize)?.checked_mul(4)?)? })
    }
}

/// Result of decoding one file.
pub struct Picture {
    pub format: &'static str,
    pub image: Image,
    /// Extra levels stored in the file (DDS mipmaps), largest first, not including `image`.
    pub mips: Vec<Image>,
    /// Animation (GIF, WebP, APNG); `image` is then the first frame.
    pub anim: Option<anim::Anim>,
    /// Short format details for the status bar (e.g. "BC4 · 11 mips").
    pub detail: String,
    /// Size of the document when only a preview is shown (PSD without composite).
    pub real_size: Option<(u32, u32)>,
    /// Colour profile: name and whether it was converted to sRGB.
    pub icc: Option<(String, bool)>,
    /// EXIF details for the Info panel.
    pub exif: Vec<(String, String)>,
}

/// Convert pictures with a colour profile to sRGB (Options).
pub static COLOR_MANAGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

impl Picture {
    pub fn still(format: &'static str, image: Image) -> Picture {
        Picture { format, image, mips: Vec::new(), anim: None, detail: String::new(), real_size: None, icc: None, exif: Vec::new() }
    }
}

/// Largest picture we try to decode (pixels).
pub const MAX_PIXELS: u64 = 600_000_000;
thread_local! {
    static LIMIT: std::cell::Cell<u64> = const { std::cell::Cell::new(MAX_PIXELS) };
}

/// Largest picture decoded at full size on this thread: MAX_PIXELS, unless a conversion raised it.
pub fn max_pixels() -> u64 {
    LIMIT.with(|l| l.get())
}

/// Runs `f` with a higher limit on this thread (a conversion decodes a big picture whole when it fits in memory).
pub fn with_limit<R>(limit: u64, f: impl FnOnce() -> R) -> R {
    let old = LIMIT.with(|l| l.replace(limit.max(MAX_PIXELS)));
    struct Back(u64);
    impl Drop for Back {
        fn drop(&mut self) {
            LIMIT.with(|l| l.set(self.0));
        }
    }
    let _back = Back(old);
    f()
}

/// Largest result of reduced decoding: a picture over MAX_PIXELS is shown at 1/2, 1/3 … of its size.
pub const REDUCED_PIXELS: u64 = 1 << 28;

pub fn sniff(d: &[u8], ext: &str) -> Option<&'static str> {
    if d.len() >= 12 {
        if d[0] == 0xFF && d[1] == 0xD8 && d[2] == 0xFF { return Some("JPEG"); }
        if d[0] == 137 && &d[1..4] == b"PNG" { return Some("PNG"); }
        if &d[0..2] == b"BM" { return Some("BMP"); }
        if &d[0..4] == b"GIF8" { return Some("GIF"); }
        if &d[0..4] == b"II*\0" || &d[0..4] == b"MM\0*" { return Some("TIFF"); }
        if &d[0..4] == b"RIFF" && &d[8..12] == b"WEBP" { return Some("WEBP"); }
        if &d[0..4] == b"DDS " { return Some("DDS"); }
        if &d[0..4] == b"8BPS" { return Some("PSD"); }
        if avif::is_avif(d) { return Some("AVIF"); }
        if affinity::is_affinity(d) { return Some("AFFINITY"); }
    }
    // TGA has no signature: go by the extension (or the TGA 2.0 footer) and a sane header
    let footer = d.len() >= 26 && &d[d.len() - 18..d.len() - 2] == b"TRUEVISION-XFILE";
    if (ext == "tga" || ext == "targa" || ext == "icb" || ext == "vda" || ext == "vst" || footer) && tga::header_ok(d) {
        return Some("TGA");
    }
    None
}

/// Extensions the viewer lists in a folder (lower case).
pub const EXTENSIONS: &[&str] = &["jpg", "jpeg", "jpe", "jfif", "png", "bmp", "dib", "gif", "tif", "tiff", "webp", "avif", "tga", "targa", "dds", "psd", "psb", "afphoto", "afdesign", "afpub", "af", "apng"];

pub fn is_supported_ext(ext: &str) -> bool {
    EXTENSIONS.contains(&ext)
}

/// Decodes a whole file. EXIF orientation is applied, so the result is upright.
pub fn decode(d: &[u8], ext: &str) -> Result<Picture, String> {
    let fmt = sniff(d, ext).ok_or_else(|| "Unsupported or damaged file".to_string())?;
    let r = std::panic::catch_unwind(|| decode_fmt(d, fmt));
    match r {
        Ok(Some(mut p)) => {
            let o = match fmt {
                "JPEG" => jpeg::orientation(d),
                "PNG" => exif::from_png(d),
                "TIFF" => tiff::orientation(d),
                "WEBP" => exif::from_webp(d),
                _ => 1,
            };
            if o > 1 {
                p.image = orient(&p.image, o);
                if o >= 5 {
                    p.real_size = p.real_size.map(|(w, h)| (h, w));
                }
            }
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extras(d, fmt, &mut p)));
            Ok(p)
        }
        _ => Err(format!("Cannot decode this {} file", fmt)),
    }
}

/// A picture to convert: the pixels as stored (not turned, colours not converted) and what travels with them.
pub struct Source {
    pub image: Image,
    pub icc: Option<Vec<u8>>,
    /// EXIF as a TIFF structure (JPEG, PNG, WebP, PSD)
    pub exif: Option<Vec<u8>>,
    pub orientation: u32,
}

pub fn decode_source(d: &[u8], ext: &str) -> Result<Source, String> {
    let fmt = sniff(d, ext).ok_or_else(|| "unsupported or damaged file".to_string())?;
    let p = std::panic::catch_unwind(|| decode_fmt(d, fmt)).ok().flatten().ok_or_else(|| format!("cannot decode this {} file", fmt))?;
    if p.real_size.is_some() {
        // a PSD falls back to its thumbnail when its image data cannot be read
        return Err(if fmt == "PSD" { "cannot read the image data of this PSD file".into() } else { "too large (over 600 megapixels)".into() });
    }
    if p.detail == "preview only" {
        // only the preview of an Affinity document can be read, not the document itself
        return Err("cannot convert Affinity files".into());
    }
    let orientation = match fmt {
        "JPEG" => jpeg::orientation(d),
        "PNG" => exif::from_png(d),
        "TIFF" => tiff::orientation(d),
        "WEBP" => exif::from_webp(d),
        _ => 1,
    };
    let (icc, exif) = std::panic::catch_unwind(|| {
        let (_, icc) = metadata(d, fmt, true);
        let ex = match fmt {
            "JPEG" => exif::tiff_of_jpeg(d),
            "PNG" => exif::tiff_of_png(d),
            "WEBP" => exif::tiff_of_webp(d),
            "PSD" => psd::resources(d).exif,
            "AVIF" => return (icc, avif::exif(d)),
            _ => None,
        };
        (icc, ex.map(|e| e.to_vec()))
    })
    .unwrap_or((None, None));
    Ok(Source { image: p.image, icc, exif, orientation })
}

/// A picture whose rows can be read a band at a time, for converting big pictures without holding them
/// whole (TIFF, PNG that is not interlaced). Made once per file; `rows` gives the rows from the top.
pub struct Streamed<'a> {
    kind: StreamKind<'a>,
    pub icc: Option<Vec<u8>>,
    /// EXIF (a TIFF structure) to keep in outputs that carry it
    pub exif: Option<Vec<u8>>,
    /// EXIF orientation (1 = upright)
    pub orientation: u32,
}

enum StreamKind<'a> {
    Tiff(&'a [u8]),
    Png(png::Prepared),
    Jpeg(&'a [u8]),
    Psd(&'a [u8]),
}

impl<'a> Streamed<'a> {
    pub fn new(d: &'a [u8], ext: &str) -> Option<Self> {
        let fmt = sniff(d, ext)?;
        let (kind, orientation) = match fmt {
            "TIFF" => {
                tiff::Rows::new(d)?;
                (StreamKind::Tiff(d), tiff::orientation(d))
            }
            "PNG" => (StreamKind::Png(png::Prepared::new(d)?), exif::from_png(d)),
            "JPEG" => {
                jpeg::Rows::new(d)?;
                (StreamKind::Jpeg(d), jpeg::orientation(d))
            }
            "PSD" => {
                psd::Rows::new(d)?;
                (StreamKind::Psd(d), 1)
            }
            _ => return None,
        };
        let (_, icc) = metadata(d, fmt, true);
        let exif = match fmt {
            "PNG" => exif::tiff_of_png(d),
            "JPEG" => exif::tiff_of_jpeg(d),
            "PSD" => psd::resources(d).exif,
            _ => None,
        }
        .map(|e| e.to_vec());
        Some(Streamed { kind, icc, exif, orientation })
    }

    pub fn rows(&self) -> Option<Box<dyn stream::RowSource + '_>> {
        Some(match &self.kind {
            StreamKind::Tiff(d) => Box::new(tiff::Rows::new(d)?),
            StreamKind::Png(p) => Box::new(p.rows()),
            StreamKind::Jpeg(d) => Box::new(jpeg::Rows::new(d)?),
            StreamKind::Psd(d) => Box::new(psd::Rows::new(d)?),
        })
    }
}

fn decode_fmt(d: &[u8], fmt: &'static str) -> Option<Picture> {
    match fmt {
        "JPEG" => match jpeg::info(d) {
            // too large: 1/8 of the size, from the DC coefficients
            Some((w, h, _)) if w as u64 * h as u64 > max_pixels() => jpeg::decode_opts(d, true).map(|i| {
                let mut p = Picture::still("JPEG", i);
                p.real_size = Some((w, h));
                p.detail = "too large, shown at 1/8".into();
                p
            }),
            _ => jpeg::decode(d).map(|i| Picture::still("JPEG", i)),
        },
        "PNG" => png::decode_pic(d),
        "BMP" => bmp::decode(d).map(|i| Picture::still("BMP", i)),
        "GIF" => gif::decode(d),
        "TIFF" => tiff::decode_pic(d),
        "WEBP" => webp::decode_pic(d),
        "AVIF" => avif::decode(d),
        "PSD" => psd::decode(d),
        "AFFINITY" => affinity::decode(d),
        "TGA" => tga::decode(d).map(|i| Picture::still("TGA", i)),
        "DDS" => dds::decode(d),
        _ => None,
    }
}

/// Small picture for thumbnails: JPEG from the DC coefficients (1/8 size), other formats fully decoded.
/// The result is upright and its longer side is at most `max`.
pub fn thumbnail(d: &[u8], ext: &str, max: u32) -> Option<Image> {
    let fmt = sniff(d, ext)?;
    let img = std::panic::catch_unwind(|| {
        if fmt == "JPEG" {
            let (w, h, o) = jpeg::info(d)?;
            let small = if w.max(h) / 8 >= max { jpeg::decode_opts(d, true)? } else { jpeg::decode(d)? };
            Some(if o > 1 { orient(&small, o) } else { small })
        } else if fmt == "TIFF" {
            // only every n-th pixel of a big TIFF, about four times the thumbnail size, then the box filter
            let small = tiff::decode_small(d, (max as u64 * 4).pow(2))?;
            let o = tiff::orientation(d);
            Some(if o > 1 { orient(&small, o) } else { small })
        } else if fmt == "AFFINITY" {
            // the embedded preview (usually 512 px) instead of the large embedded pictures, when it is big enough
            affinity::preview(d).filter(|p| p.w.max(p.h) >= max).or_else(|| decode(d, ext).ok().map(|p| p.image))
        } else {
            decode(d, ext).ok().map(|p| p.image)
        }
    })
    .ok()??;
    let mut t = shrink(&img, max);
    // the other formats went through decode(), which converts the colours already
    if (fmt == "JPEG" || fmt == "TIFF") && COLOR_MANAGE.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let icc = if fmt == "JPEG" { icc::from_jpeg(d) } else { tiff::icc(d) };
            if let Some(prof) = icc.as_deref().and_then(icc::parse) {
                if !prof.is_srgb() {
                    prof.to_srgb(&mut t.rgba);
                }
            }
        }));
    }
    Some(t)
}

/// Box-filtered downscale so that the longer side is at most `max` (straight alpha, weighted).
pub fn shrink(img: &Image, max: u32) -> Image {
    let (w, h) = (img.w.max(1), img.h.max(1));
    if w.max(h) <= max {
        return img.clone();
    }
    let s = max as f64 / w.max(h) as f64;
    let (nw, nh) = (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1));
    let mut acc = vec![[0f64; 5]; (nw * nh) as usize];
    for y in 0..h {
        let ty = (y as u64 * nh as u64 / h as u64) as usize;
        for x in 0..w {
            let tx = (x as u64 * nw as u64 / w as u64) as usize;
            let o = (y as usize * w as usize + x as usize) * 4;
            let p = &img.rgba[o..o + 4];
            let a = p[3] as f64;
            let e = &mut acc[ty * nw as usize + tx];
            e[0] += p[0] as f64 * a;
            e[1] += p[1] as f64 * a;
            e[2] += p[2] as f64 * a;
            e[3] += a;
            e[4] += 1.0;
        }
    }
    let mut out = Image::new(nw, nh);
    for (i, e) in acc.iter().enumerate() {
        let a = e[3].max(1e-9);
        out.rgba[i * 4..i * 4 + 4].copy_from_slice(&[(e[0] / a) as u8, (e[1] / a) as u8, (e[2] / a) as u8, (e[3] / e[4].max(1.0)) as u8]);
    }
    out
}

/// EXIF details and the embedded colour profile, read from the headers only (no picture data is touched,
/// so it also works on a file mapped into memory). `psd_icc`: the profile of a PSD belongs to its merged picture.
pub fn metadata(d: &[u8], fmt: &str, psd_icc: bool) -> (Vec<(String, String)>, Option<Vec<u8>>) {
    let psd_res = if fmt == "PSD" { Some(psd::resources(d)) } else { None };
    let avif_exif = if fmt == "AVIF" { avif::exif(d) } else { None };
    let ex: Option<&[u8]> = match fmt {
        "JPEG" => exif::tiff_of_jpeg(d),
        "PNG" => exif::tiff_of_png(d),
        "WEBP" => exif::tiff_of_webp(d),
        "TIFF" => Some(d),
        "PSD" => psd_res.as_ref().and_then(|r| r.exif),
        "AVIF" => avif_exif.as_deref(),
        _ => None,
    };
    let exif = ex.map(exif::details).unwrap_or_default();
    let icc: Option<Vec<u8>> = match fmt {
        "JPEG" => icc::from_jpeg(d),
        "PNG" => icc::from_png(d),
        "WEBP" => icc::from_webp(d),
        "TIFF" => tiff::icc(d),
        "AVIF" => avif::icc(d),
        "PSD" if psd_icc => psd_res.as_ref().and_then(|r| r.icc.map(|x| x.to_vec())),
        _ => None,
    };
    (exif, icc)
}

/// Name of a colour profile and whether pictures with it are converted to sRGB (with colour management on).
pub fn icc_label(icc: &[u8]) -> (String, Option<icc::Profile>) {
    let name = icc::description(icc).unwrap_or_else(|| "embedded profile".into());
    let prof = icc::parse(icc).filter(|p| !p.is_srgb());
    (name, prof)
}

/// EXIF details and colour profile.
fn extras(d: &[u8], fmt: &str, p: &mut Picture) {
    let (exif, icc) = metadata(d, fmt, p.real_size.is_none());
    p.exif = exif;
    let Some(icc) = icc else { return };
    let (name, prof) = icc_label(&icc);
    let mut converted = false;
    if p.anim.is_none() && COLOR_MANAGE.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(prof) = prof {
            prof.to_srgb(&mut p.image.rgba);
            converted = true;
        }
    }
    p.icc = Some((name, converted));
}

/// Rotates / mirrors so that a picture with EXIF orientation `o` becomes upright.
pub fn orient(src: &Image, o: u32) -> Image {
    let (w, h) = (src.w as usize, src.h as usize);
    let (nw, nh) = if o >= 5 { (h, w) } else { (w, h) };
    let mut dst = vec![0u8; src.rgba.len()];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match o {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                _ => (y, w - 1 - x),
            };
            let s = (y * w + x) * 4;
            let t = (dy * nw + dx) * 4;
            dst[t..t + 4].copy_from_slice(&src.rgba[s..s + 4]);
        }
    }
    Image { w: nw as u32, h: nh as u32, rgba: dst }
}

#[inline]
pub fn clamp8(v: i32) -> u8 {
    if v < 0 { 0 } else if v > 255 { 255 } else { v as u8 }
}
#[inline]
pub fn be16(d: &[u8], p: usize) -> u32 {
    ((d[p] as u32) << 8) | d[p + 1] as u32
}
#[inline]
pub fn be32(d: &[u8], p: usize) -> u32 {
    ((d[p] as u32) << 24) | ((d[p + 1] as u32) << 16) | ((d[p + 2] as u32) << 8) | d[p + 3] as u32
}
#[inline]
pub fn le16(d: &[u8], p: usize) -> u32 {
    d[p] as u32 | ((d[p + 1] as u32) << 8)
}
#[inline]
pub fn le32(d: &[u8], p: usize) -> u32 {
    d[p] as u32 | ((d[p + 1] as u32) << 8) | ((d[p + 2] as u32) << 16) | ((d[p + 3] as u32) << 24)
}

#[cfg(test)]
mod dump {
    /// DUMP_OUT=dir DUMP_FILES="a b" cargo test --release dump -- --ignored --nocapture
    #[test]
    #[ignore]
    fn dump() {
        let out = std::env::var("DUMP_OUT").unwrap();
        for f in std::env::var("DUMP_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let ext = std::path::Path::new(f).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let t = std::time::Instant::now();
            let name = std::path::Path::new(f).file_name().unwrap().to_string_lossy().to_string();
            match super::decode(&d, &ext) {
                Ok(mut p) => {
                    println!("{} {} {}x{} [{}] anim={} icc={:?} exif={:?} {:?}", name, p.format, p.image.w, p.image.h, p.detail, p.anim.as_ref().map(|a| a.len()).unwrap_or(0), p.icc, p.exif, t.elapsed());
                    std::fs::write(format!("{}/{}.rgba", out, name), &p.image.rgba).unwrap();
                    std::fs::write(format!("{}/{}.size", out, name), format!("{} {}", p.image.w, p.image.h)).unwrap();
                    if let Some(a) = p.anim.as_mut() {
                        for i in 0..a.len() {
                            let im = a.goto(i).clone();
                            std::fs::write(format!("{}/{}.f{}.rgba", out, name, i), &im.rgba).unwrap();
                        }
                    }
                }
                Err(e) => println!("{} ERROR {}", name, e),
            }
        }
    }
}

/// Picture size from the file header only (for the Details and Tiles views); upright for JPEG with EXIF
/// rotation. None for formats where the size is not in the header (Affinity) or for damaged files.
pub fn probe(path: &std::path::Path) -> Option<(u32, u32)> {
    use std::io::{Read, Seek, SeekFrom};
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut f = std::fs::File::open(path).ok()?;
    let mut d = Vec::new();
    (&mut f).take(65536).read_to_end(&mut d).ok()?;
    let fmt = sniff(&d, &ext)?;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Option<(u32, u32)> {
        match fmt {
            "JPEG" => {
                // the size is behind EXIF / ICC blocks that can be large
                let mut info = jpeg::info(&d);
                for limit in [1u64 << 20, u64::MAX] {
                    if info.is_some() {
                        break;
                    }
                    f.seek(SeekFrom::Start(d.len() as u64)).ok()?;
                    (&mut f).take(limit).read_to_end(&mut d).ok()?;
                    info = jpeg::info(&d);
                }
                let (w, h, o) = info?;
                Some(if (5..=8).contains(&o) { (h, w) } else { (w, h) })
            }
            "AVIF" => avif::size(&d),
            "PNG" => Some((be32(&d, 16), be32(&d, 20))),
            "GIF" => Some((le16(&d, 6), le16(&d, 8))),
            // the old OS/2 header (12 bytes) has 16-bit sizes
            "BMP" if le32(&d, 14) == 12 => Some((le16(&d, 18), le16(&d, 20))),
            "BMP" => Some((le32(&d, 18), (le32(&d, 22) as i32).unsigned_abs())),
            "DDS" => Some((le32(&d, 16), le32(&d, 12))),
            "PSD" => Some((be32(&d, 18), be32(&d, 14))),
            "TGA" => Some((le16(&d, 12), le16(&d, 14))),
            "WEBP" => {
                let le24 = |p: usize| le16(&d, p) | (d[p + 2] as u32) << 16;
                match &d[12..16] {
                    b"VP8X" => Some((1 + le24(24), 1 + le24(27))),
                    b"VP8L" => {
                        let b = le32(&d, 21);
                        Some(((b & 0x3fff) + 1, ((b >> 14) & 0x3fff) + 1))
                    }
                    b"VP8 " => Some((le16(&d, 26) & 0x3fff, le16(&d, 28) & 0x3fff)),
                    _ => None,
                }
            }
            "TIFF" => {
                let le = d[0] == b'I';
                let u16_ = |b: &[u8], p: usize| if le { le16(b, p) } else { be16(b, p) };
                let u32_ = |b: &[u8], p: usize| if le { le32(b, p) } else { be32(b, p) };
                let off = u32_(&d, 4) as u64;
                // the first IFD can be at the end of the file
                f.seek(SeekFrom::Start(off)).ok()?;
                let mut n = [0u8; 2];
                f.read_exact(&mut n).ok()?;
                let cnt = u16_(&n, 0) as usize;
                let mut e = vec![0u8; cnt * 12];
                f.read_exact(&mut e).ok()?;
                let (mut w, mut h) = (0, 0);
                for i in 0..cnt {
                    let p = i * 12;
                    let v = if u16_(&e, p + 2) == 3 { u16_(&e, p + 8) } else { u32_(&e, p + 8) };
                    match u16_(&e, p) {
                        256 => w = v,
                        257 => h = v,
                        _ => {}
                    }
                }
                Some((w, h))
            }
            _ => None,
        }
    }));
    r.ok().flatten().filter(|&(w, h)| w > 0 && h > 0)
}

#[cfg(test)]
mod fuzz {
    /// FUZZ_FILES="a b" cargo test --release fuzz -- --ignored --nocapture
    /// Damaged copies of each file (cut short, random bytes changed) must decode or fail quickly, never hang.
    #[test]
    #[ignore]
    fn fuzz() {
        let mut seed: u64 = 0x9E3779B97F4A7C15;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let rounds: usize = std::env::var("FUZZ_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
        let mut slow = 0;
        for f in std::env::var("FUZZ_FILES").unwrap().split_whitespace() {
            let orig = std::fs::read(f).unwrap();
            let ext = std::path::Path::new(f).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let mut worst = std::time::Duration::ZERO;
            for r in 0..rounds {
                let mut d = orig.clone();
                if r < 10 {
                    d.truncate(orig.len() * (r + 1) / 11);
                } else {
                    let n = 1 + (rnd() % 24) as usize;
                    for _ in 0..n {
                        // keep the signature most of the time, so the decoder is reached
                        let lo = if rnd() % 4 == 0 { 0 } else { 16.min(d.len()) };
                        if d.len() > lo {
                            let p = lo + (rnd() as usize) % (d.len() - lo);
                            d[p] = match rnd() % 3 {
                                0 => 0xFF,
                                1 => 0,
                                _ => rnd() as u8,
                            };
                        }
                    }
                }
                let (tx, rx) = std::sync::mpsc::channel();
                let e2 = ext.clone();
                let dd = d.clone();
                std::thread::spawn(move || {
                    let t = std::time::Instant::now();
                    let _ = super::decode(&dd, &e2).map(|mut p| {
                        if let Some(a) = p.anim.as_mut() {
                            for i in 0..a.len().min(50) {
                                a.goto(i);
                            }
                        }
                    });
                    let _ = super::thumbnail(&dd, &e2, 256);
                    let _ = tx.send(t.elapsed());
                });
                match rx.recv_timeout(std::time::Duration::from_secs(20)) {
                    Ok(el) => {
                        if el.as_secs_f32() > 1.0 {
                            let out = format!("/tmp/claude-0/fuzz_slow_{}_{}.{}", std::path::Path::new(f).file_name().unwrap().to_string_lossy(), r, ext);
                            std::fs::write(&out, &d).unwrap();
                            println!("SLOW {} round {} {:?} -> {}", f, r, el, out);
                        }
                        worst = worst.max(el)
                    }
                    Err(_) => {
                        slow += 1;
                        let out = format!("/tmp/claude-0/fuzz_hang_{}_{}.{}", std::path::Path::new(f).file_name().unwrap().to_string_lossy(), r, ext);
                        std::fs::write(&out, &d).unwrap();
                        println!("HANG {} round {} -> {}", f, r, out);
                    }
                }
            }
            println!("{} worst {:?}", f, worst);
        }
        assert_eq!(slow, 0);
    }
}

#[cfg(test)]
mod measure {
    /// MEASURE_FILE=a cargo test --release measure -- --ignored --nocapture : decode + thumbnail, sizes and times only
    #[test]
    #[ignore]
    fn measure() {
        let f = std::env::var("MEASURE_FILE").unwrap();
        let d = std::fs::read(&f).unwrap();
        let ext = std::path::Path::new(&f).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let t = std::time::Instant::now();
        let r = super::decode(&d, &ext);
        println!("MEASURE decode {} -> {:?} {:?}", f, r.as_ref().map(|p| (p.image.w, p.image.h, p.anim.as_ref().map(|a| a.len()))).map_err(|e| e.clone()), t.elapsed());
        if let Ok(mut p) = r {
            if let Some(a) = p.anim.as_mut() {
                let t = std::time::Instant::now();
                for i in 0..a.len() {
                    a.goto(i);
                }
                println!("MEASURE anim frames {:?}", t.elapsed());
            }
        }
        let t = std::time::Instant::now();
        let th = super::thumbnail(&d, &ext, 256);
        println!("MEASURE thumb -> {:?} {:?}", th.map(|i| (i.w, i.h)), t.elapsed());
    }
}

#[cfg(test)]
mod attack {
    /// Files with lying headers (testdata/attack, made by make.py there): each must be refused or decoded
    /// quickly, never take the program down. cargo test --release attack
    #[test]
    fn attack_files() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/attack");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()) {
            let p = e.path();
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if ext == "py" {
                continue;
            }
            let d = std::fs::read(&p).unwrap();
            let t = std::time::Instant::now();
            let r = super::decode(&d, &ext).map(|mut pic| pic.anim.as_mut().map(|a| (0..a.len()).for_each(|i| { a.goto(i); })));
            let _ = super::thumbnail(&d, &ext, 256);
            let el = t.elapsed();
            assert!(el.as_secs_f32() < 2.0, "{:?} took {:?} ({:?})", p, el, r.is_ok());
            n += 1;
        }
        assert!(n >= 15);
    }
}

#[cfg(test)]
mod dc_check {
    /// The 1/8 picture from DC coefficients only (AC scans skipped for progressive files) must match the full
    /// picture averaged over 8×8 blocks.
    #[test]
    fn dc_only_matches_block_average() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        for name in ["j_prog420.jpg", "j_prog444.jpg", "j_base420.jpg"] {
            let Ok(d) = std::fs::read(base.join(name)) else { continue };
            let full = super::jpeg::decode(&d).unwrap();
            let small = super::jpeg::decode_opts(&d, true).unwrap();
            let mut worst = 0i32;
            for by in 0..(full.h as usize / 8) {
                for bx in 0..(full.w as usize / 8) {
                    for c in 0..3 {
                        let mut sum = 0i32;
                        for y in 0..8 {
                            for x in 0..8 {
                                sum += full.rgba[((by * 8 + y) * full.w as usize + bx * 8 + x) * 4 + c] as i32;
                            }
                        }
                        let s = small.rgba[(by * small.w as usize + bx) * 4 + c] as i32;
                        worst = worst.max((sum / 64 - s).abs());
                    }
                }
            }
            println!("{} worst {}", name, worst);
            assert!(worst <= 8, "{} differs by {}", name, worst);
        }
    }
}

#[cfg(test)]
mod thumb_icc {
    /// THUMB_FILE=x.jpg: the thumbnail must match the shrunk full decode (colours converted in both)
    #[test]
    #[ignore]
    fn thumb_matches_view() {
        let f = std::env::var("THUMB_FILE").unwrap();
        let d = std::fs::read(&f).unwrap();
        let t = super::thumbnail(&d, "jpg", 256).unwrap();
        let full = super::shrink(&super::decode(&d, "jpg").ok().unwrap().image, 256);
        let worst = t.rgba.iter().zip(&full.rgba).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
        let mean = t.rgba.iter().zip(&full.rgba).map(|(a, b)| (*a as i32 - *b as i32).abs()).sum::<i32>() as f64 / t.rgba.len() as f64;
        println!("{}x{} worst {} mean {:.2}", t.w, t.h, worst, mean);
        assert!(mean < 3.0);
    }
}
