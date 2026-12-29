// Batch conversion: every picture of the queue is decoded, the operations run in their order, and it is saved
// in each chosen format (with its own size). Worker threads take the pictures one after another.
use crate::decode::{self, encode, Image};
use crate::rename::{self, Meta};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use crate::decode::stream::RowSource;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

pub const FORMATS: [&str; 6] = ["JPG", "PNG", "GIF", "BMP", "TGA", "DDS"];
const EXTS: [&str; 6] = ["jpg", "png", "gif", "bmp", "tga", "dds"];
/// DDS variants offered (Auto: BC1, or BC3 when the picture has transparency)
pub const DDS_KINDS: [&str; 5] = ["Auto (BC1 / BC3)", "BC1 (DXT1)", "BC3 (DXT5)", "BC7", "Uncompressed"];

#[derive(Clone, Copy, PartialEq)]
pub enum Op {
    Srgb,
    Strip,
    RotExif,
    Rot90,
    Rot180,
    Rot270,
    FlipH,
    FlipV,
    Gray,
}

pub const OPS: [Op; 9] = [Op::Srgb, Op::Strip, Op::RotExif, Op::Rot90, Op::Rot180, Op::Rot270, Op::FlipH, Op::FlipV, Op::Gray];

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::Srgb => "Convert to sRGB",
            Op::Strip => "Strip metadata",
            Op::RotExif => "Rotate by EXIF",
            Op::Rot90 => "Rotate 90°",
            Op::Rot180 => "Rotate 180°",
            Op::Rot270 => "Rotate 270°",
            Op::FlipH => "Flip horizontal",
            Op::FlipV => "Flip vertical",
            Op::Gray => "Grayscale",
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct FormatSet {
    pub on: bool,
    pub w: String,
    pub h: String,
    pub keep_aspect: bool,
    /// index into RESAMPLE
    pub resample: u8,
}

pub const RESAMPLE: [&str; 4] = ["Nearest neighbour", "Bilinear", "Bicubic", "Lanczos"];
pub const GIF_PALETTES: [&str; 4] = ["Automatic", "Black & White", "Grayscale", "Web colours"];
pub const GIF_COLOURS: [usize; 8] = [2, 4, 8, 16, 32, 64, 128, 256];
pub const GIF_DITHER: [&str; 3] = ["None", "Floyd–Steinberg", "Ordered"];

#[derive(Clone, PartialEq)]
pub struct ConvertSet {
    pub into_original: bool,
    pub into_dir: String,
    pub subfolder_on: bool,
    pub subfolder: String,
    pub name_tpl: String,
    /// 0 ask, 1 skip, 2 add a number, 3 overwrite
    pub existing: u8,
    pub keep_date: bool,
    pub delete_originals: bool,
    pub formats: [FormatSet; 6],
    pub jpeg_quality: u32,
    /// JPEG has no transparency: transparent parts become white (or black)
    pub jpeg_matte_black: bool,
    pub jpeg_444: bool,
    pub jpeg_optimize: bool,
    pub tga_bottom_up: bool,
    /// GIF: index into GIF_PALETTES, GIF_COLOURS, GIF_DITHER; matte for half transparent pixels
    pub gif_palette: u8,
    pub gif_colours: u8,
    pub gif_dither: u8,
    pub gif_matte_black: bool,
    /// 0 fast, 1 normal, 2 best
    pub png_level: u8,
    pub tga_rle: bool,
    /// index into DDS_KINDS, and whether the smaller levels are made
    pub dds_kind: u8,
    pub dds_mips: bool,
    /// a size set in W / H only makes pictures smaller
    pub shrink_only: bool,
    pub ops: Vec<Op>,
    pub parallel: bool,
}

impl Default for ConvertSet {
    fn default() -> Self {
        let f = |on: bool| FormatSet { on, w: String::new(), h: String::new(), keep_aspect: true, resample: 3 };
        ConvertSet {
            into_original: true,
            into_dir: String::new(),
            subfolder_on: true,
            subfolder: "converted".into(),
            name_tpl: "*".into(),
            existing: 0,
            keep_date: true,
            delete_originals: false,
            formats: [f(true), f(false), f(false), f(false), f(false), f(false)],
            jpeg_quality: 90,
            jpeg_matte_black: false,
            jpeg_444: false,
            jpeg_optimize: true,
            tga_bottom_up: false,
            gif_palette: 0,
            gif_colours: 7,
            gif_dither: 1,
            gif_matte_black: false,
            png_level: 1,
            tga_rle: true,
            dds_kind: 0,
            dds_mips: true,
            shrink_only: true,
            ops: Vec::new(),
            parallel: true,
        }
    }
}

/// Target size for a picture of w × h (empty fields keep the size; with the aspect kept the picture fits the box).
pub fn target_size(w: u32, h: u32, f: &FormatSet) -> (u32, u32) {
    let pw = f.w.trim().parse::<u32>().ok().filter(|&v| v > 0 && v <= 65535);
    let ph = f.h.trim().parse::<u32>().ok().filter(|&v| v > 0 && v <= 65535);
    let (w64, h64) = (w as f64, h as f64);
    let r = |v: f64| (v.round() as u32).max(1);
    match (pw, ph, f.keep_aspect) {
        (None, None, _) => (w, h),
        (Some(a), None, true) => (a, r(h64 * a as f64 / w64)),
        (None, Some(b), true) => (r(w64 * b as f64 / h64), b),
        (Some(a), Some(b), true) => {
            let k = (a as f64 / w64).min(b as f64 / h64);
            (r(w64 * k), r(h64 * k))
        }
        (a, b, false) => (a.unwrap_or(w), b.unwrap_or(h)),
    }
}

/// Where each picture goes, for each chosen format: (format index, path). `existing` 1/2/3 as in ConvertSet.
/// Two pictures of the batch never get the same name (the second one gets a number).
pub fn plan(items: &[PathBuf], set: &ConvertSet, existing: u8, meta: &dyn Fn(&Path) -> Option<Meta>) -> (Vec<Vec<(usize, PathBuf)>>, usize) {
    let mut taken: HashSet<String> = HashSet::new();
    let key = |p: &Path| if cfg!(windows) { p.to_string_lossy().to_lowercase() } else { p.to_string_lossy().to_string() };
    let mut exists = 0;
    let mut out = Vec::new();
    for (i, src) in items.iter().enumerate() {
        let typed = clean_path(&set.into_dir);
        let mut dir = if set.into_original || typed.is_empty() { src.parent().map(|d| d.to_path_buf()).unwrap_or_default() } else { PathBuf::from(typed) };
        if set.subfolder_on && !set.subfolder.trim().is_empty() {
            dir = dir.join(set.subfolder.trim());
        }
        let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext0 = src.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        let folder = src.parent().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let tpl = if set.name_tpl.trim().is_empty() { "*" } else { set.name_tpl.trim() };
        let m = meta(src);
        let name = rename::fill(tpl, &stem, &ext0, &folder, i as i64 + 1, false, m.as_ref());
        let mut v = Vec::new();
        for (f, fs) in set.formats.iter().enumerate() {
            if !fs.on {
                continue;
            }
            let mut to = dir.join(format!("{}.{}", name, EXTS[f]));
            // the picture itself counts too: it would be overwritten like any other file
            let on_disk = to.exists();
            if on_disk {
                exists += 1;
            }
            if taken.contains(&key(&to)) || (on_disk && existing == 2) {
                let base = to.clone();
                to = (2..).map(|n| base.with_file_name(format!("{} ({}).{}", name, n, EXTS[f]))).find(|q| !q.exists() && !taken.contains(&key(q))).unwrap();
            }
            taken.insert(key(&to));
            v.push((f, to));
        }
        out.push(v);
    }
    (out, exists)
}

fn gray(img: &mut Image) {
    for p in img.rgba.chunks_exact_mut(4) {
        let y = (p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19 + 128) >> 8;
        p[0] = y as u8;
        p[1] = y as u8;
        p[2] = y as u8;
    }
}

fn to_srgb(img: &mut Image, icc: &mut Option<Vec<u8>>) {
    if let Some(prof) = icc.as_deref().and_then(decode::icc::parse) {
        if !prof.is_srgb() {
            prof.to_srgb(&mut img.rgba);
        }
    }
    *icc = None;
}

/// A typed or pasted folder path without the spaces and quotes around it (Explorer's "Copy as path" adds quotes).
pub fn clean_path(s: &str) -> &str {
    let t = s.trim();
    t.strip_prefix('"').and_then(|x| x.strip_suffix('"')).map(|x| x.trim()).unwrap_or(t)
}

/// Pictures over this many pixels are converted one at a time, when they fit in the free memory.
const BIG: u64 = decode::MAX_PIXELS;

/// Memory a conversion of a `px` picture in memory needs at most (bytes): the file, the decoded picture,
/// a turned copy when the pixels are turned (the outputs are written as their rows are made).
fn memory_needed(px: u64, file: u64, targets: &[(usize, PathBuf)], set: &ConvertSet) -> u64 {
    let turned = set.ops.iter().any(|o| !matches!(o, Op::Srgb | Op::Strip | Op::Gray | Op::FlipH));
    // TGA from the bottom with RLE keeps its packed rows until the end
    let tga = targets.iter().any(|t| t.0 == 4) && set.tga_rle && set.tga_bottom_up;
    file + px * 4 + if turned { px * 4 } else { 0 } + if tga { px * 3 } else { 0 }
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1e9)
}

/// Operations that change each row on its own (a big picture is then converted as a stream of rows).
fn row_ops_only(set: &ConvertSet) -> bool {
    set.ops.iter().all(|o| matches!(o, Op::Srgb | Op::Strip | Op::Gray | Op::FlipH | Op::RotExif))
}

/// Writes one output from the rows of `src` (upright, at its new size, sRGB already where the format has
/// no profile).
fn encode_to(src: &mut dyn RowSource, f: usize, set: &ConvertSet, icc: Option<&[u8]>, exif: Option<&[u8]>, filter: encode::Resample, wr: &mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()> {
    match f {
        0 => {
            let bg = if set.jpeg_matte_black { [0, 0, 0] } else { [255, 255, 255] };
            let opts = decode::jpeg_enc::Opts { quality: set.jpeg_quality.clamp(1, 100), bg, sub444: set.jpeg_444, optimize: set.jpeg_optimize };
            // the encoder lays transparent pixels on the matte itself
            decode::jpeg_enc::encode_stream(src, &opts, None, &encode::jpeg_meta(exif, icc), wr)
        }
        1 => {
            let lv = [encode::Level::Fast, encode::Level::Normal, encode::Level::Best][set.png_level.min(2) as usize];
            encode::png_stream(src, lv, icc, exif, wr)
        }
        2 => {
            use decode::gif_enc::{Dither, PaletteKind};
            let kind = [PaletteKind::Automatic, PaletteKind::BlackWhite, PaletteKind::Grayscale, PaletteKind::Web][set.gif_palette.min(3) as usize];
            let dither = [Dither::None, Dither::FloydSteinberg, Dither::Ordered][set.gif_dither.min(2) as usize];
            let n = GIF_COLOURS[set.gif_colours.min(7) as usize];
            decode::gif_enc::gif_stream(src, n, kind, dither, if set.gif_matte_black { [0, 0, 0] } else { [255, 255, 255] }, wr)
        }
        3 => encode::bmp_stream(src, wr),
        4 => encode::tga_stream(src, set.tga_rle, set.tga_bottom_up, wr),
        _ => {
            use decode::dds_enc::DdsFormat as D;
            let kind = match set.dds_kind {
                1 => D::Bc1,
                2 => D::Bc3,
                3 => D::Bc7,
                4 => D::Bgra,
                _ if src.alpha() => D::Bc3,
                _ => D::Bc1,
            };
            decode::dds_enc::dds_stream(src, kind, set.dds_mips, filter, wr)
        }
    }
}

/// Writes `to` under a temporary name first (several workers can write into the same folder); keeps the date.
fn write_file(to: &Path, mtime: Option<std::time::SystemTime>, keep_date: bool, f: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>) -> Result<(), String> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot make the folder ({})", e.kind()))?;
    }
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let tmp = to.with_file_name(format!(".vvconv-{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let res = std::fs::File::create(&tmp).and_then(|file| {
        let mut b = std::io::BufWriter::with_capacity(1 << 20, file);
        f(&mut b)?;
        std::io::Write::flush(&mut b)
    });
    res.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write ({})", e.kind())
    })?;
    if let Err(e) = std::fs::rename(&tmp, to) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write ({})", e.kind()));
    }
    if keep_date {
        if let (Some(t), Ok(file)) = (mtime, std::fs::File::options().write(true).open(to)) {
            let _ = file.set_modified(t);
        }
    }
    Ok(())
}

fn filter_of(fs: &FormatSet) -> encode::Resample {
    [encode::Resample::Nearest, encode::Resample::Bilinear, encode::Resample::Bicubic, encode::Resample::Lanczos][fs.resample.min(3) as usize]
}

/// The size of an output (only shrinking when asked).
fn out_size(w: u32, h: u32, fs: &FormatSet, set: &ConvertSet) -> (u32, u32) {
    let (nw, nh) = target_size(w, h, fs);
    if set.shrink_only && (nw > w || nh > h) { (w, h) } else { (nw, nh) }
}

/// The profile to convert the colours with, when a format without profiles gets them (or Convert to sRGB).
fn srgb_profile(icc: Option<&[u8]>) -> Option<decode::icc::Profile> {
    icc.and_then(decode::icc::parse).filter(|p| !p.is_srgb())
}

/// A big picture converted as a stream of rows (only some formats and row-by-row operations): never whole
/// in memory. None when it cannot be done this way.
fn convert_stream(src: &Path, targets: &[(usize, PathBuf)], set: &ConvertSet, overwrite: bool) -> Option<Result<usize, String>> {
    let ext = src.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !row_ops_only(set) {
        return None;
    }
    let mtime = std::fs::metadata(src).and_then(|m| m.modified()).ok();
    crate::platform::with_whole_file(src, |d| {
        let st = decode::Streamed::new(d, &ext)?;
        let icc = st.icc.clone();
        // a turned picture needs all of it (the outputs keep no EXIF from here for the orientation to stay in)
        if st.orientation > 1 {
            return None;
        }
        let srgb_op = set.ops.contains(&Op::Srgb);
        let gray = set.ops.contains(&Op::Gray);
        let mirror = set.ops.iter().filter(|o| **o == Op::FlipH).count() % 2 == 1;
        let mut written = 0;
        for (f, to) in targets {
            if to.exists() && !overwrite {
                continue; // skipped
            }
            let rows = st.rows()?;
            let mut ops = decode::stream::RowOps::new(rows);
            // the profile stays with JPEG and PNG unless the colours go to sRGB (grey is made in sRGB)
            let to_srgb = srgb_op || gray || *f >= 2;
            if to_srgb {
                ops.srgb = srgb_profile(icc.as_deref());
            }
            ops.gray = gray;
            ops.mirror = mirror;
            let (w, h) = (ops.width() as u32, ops.height() as u32);
            let fs = &set.formats[*f];
            let (nw, nh) = out_size(w, h, fs, set);
            let filter = filter_of(fs);
            let mut chain: Box<dyn RowSource + '_> = Box::new(ops);
            if (nw, nh) != (w, h) {
                chain = Box::new(decode::stream::Resized::new(chain, nw as usize, nh as usize, filter));
            }
            let keep_icc = if to_srgb { None } else { icc.as_deref() };
            let keep_exif = if *f <= 1 && !set.ops.contains(&Op::Strip) { st.exif.as_deref() } else { None };
            if let Err(e) = write_file(to, mtime, set.keep_date, |wr| encode_to(&mut *chain, *f, set, keep_icc, keep_exif, filter, wr)) {
                return Some(Err(e));
            }
            written += 1;
        }
        Some(Ok(written))
    })
    .flatten()
}

/// Converts one picture to all its targets; writes under a temporary name first.
pub fn convert_one(src: &Path, targets: &[(usize, PathBuf)], set: &ConvertSet, overwrite: bool) -> Result<usize, String> {
    // a big picture: as a stream of rows when it can be, else whole when it fits in the free memory, and
    // alone (the others wait)
    static ONE_BIG: std::sync::RwLock<()> = std::sync::RwLock::new(());
    let px = decode::probe(src).map(|(w, h)| w as u64 * h as u64).unwrap_or(0);
    let big = px > BIG;
    if big {
        if let Some(r) = convert_stream(src, targets, set, overwrite) {
            return r;
        }
    }
    let _turn = if big {
        let file = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        let need = memory_needed(px, file, targets, set);
        let lock = ONE_BIG.write().unwrap_or_else(|e| e.into_inner());
        // asked after the other conversions have finished: their memory is free again
        if let Some(free) = crate::platform::free_memory() {
            if need > free {
                return Err(format!("not enough memory (needs about {}, {} free)", gb(need), gb(free)));
            }
        }
        (Some(lock), None)
    } else {
        (None, Some(ONE_BIG.read().unwrap_or_else(|e| e.into_inner())))
    };
    let d = std::fs::read(src).map_err(|e| format!("cannot read ({})", e.kind()))?;
    let ext = src.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let s = if big { decode::with_limit(px, || decode::decode_source(&d, &ext)) } else { decode::decode_source(&d, &ext) }?;
    drop(d);
    let (mut img, mut icc, mut exif, mut orient) = (s.image, s.icc, s.exif, s.orientation);
    for op in &set.ops {
        match op {
            Op::Srgb => to_srgb(&mut img, &mut icc),
            Op::Strip => exif = None,
            Op::RotExif => {
                if orient > 1 {
                    img = decode::orient(&img, orient);
                }
                orient = 1;
            }
            Op::Rot90 => img = decode::orient(&img, 6),
            Op::Rot180 => img = decode::orient(&img, 3),
            Op::Rot270 => img = decode::orient(&img, 8),
            Op::FlipH => img = decode::orient(&img, 2),
            Op::FlipV => img = decode::orient(&img, 4),
            Op::Gray => {
                // grey from the colours as they are seen: in sRGB first
                to_srgb(&mut img, &mut icc);
                gray(&mut img)
            }
        }
    }
    if orient == 1 {
        if let Some(e) = exif.as_mut() {
            encode::exif_upright(e);
        }
    }
    let mtime = std::fs::metadata(src).and_then(|m| m.modified()).ok();
    // an output that will not carry the EXIF orientation (metadata stripped, or a format without EXIF) gets
    // its pixels turned instead, so it shows the same way as the original
    let upright = std::cell::OnceCell::new();
    let mut written = 0;
    for (f, to) in targets {
        if to.exists() && !overwrite {
            continue; // skipped
        }
        let img = if orient > 1 && (exif.is_none() || *f >= 2) { upright.get_or_init(|| decode::orient(&img, orient)) } else { &img };
        let fs = &set.formats[*f];
        let (nw, nh) = out_size(img.w, img.h, fs, set);
        let filter = filter_of(fs);
        // rows from the picture itself (no copy: a big one would need its memory twice); GIF, BMP, TGA and
        // DDS cannot carry a colour profile: their colours are converted as the rows pass
        let mut ops = decode::stream::RowOps::new(Box::new(decode::stream::ImageRows::new(img)));
        if *f >= 2 {
            ops.srgb = srgb_profile(icc.as_deref());
        }
        let mut chain: Box<dyn RowSource + '_> = Box::new(ops);
        if (nw, nh) != (img.w, img.h) {
            chain = Box::new(decode::stream::Resized::new(chain, nw as usize, nh as usize, filter));
        }
        let (keep_icc, keep_exif) = if *f <= 1 { (icc.as_deref(), exif.as_deref()) } else { (None, None) };
        write_file(to, mtime, set.keep_date, |wr| encode_to(&mut *chain, *f, set, keep_icc, keep_exif, filter, wr))?;
        written += 1;
    }
    Ok(written)
}

/// What happened to one picture of the queue.
#[derive(Clone, PartialEq)]
pub enum Status {
    Waiting,
    Working,
    Done(usize),
    Skipped,
    Failed(String),
}

pub struct Job {
    pub stop: Arc<AtomicBool>,
    pub rx: mpsc::Receiver<(usize, Status)>,
    pub total: usize,
    pub finished: usize,
    pub running: usize,
}

/// Starts the conversion of `items` (queue index, path, targets) on worker threads.
pub fn start(items: Vec<(usize, PathBuf, Vec<(usize, PathBuf)>)>, set: ConvertSet, overwrite: bool, ctx: eframe::egui::Context) -> Job {
    let total = items.len();
    let threads = if set.parallel {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).saturating_sub(1).clamp(1, 4)
    } else {
        1
    };
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let next = Arc::new(AtomicUsize::new(0));
    let items = Arc::new(items);
    let set = Arc::new(set);
    for _ in 0..threads.min(total.max(1)) {
        let (tx, stop, next, items, set, ctx) = (tx.clone(), stop.clone(), next.clone(), items.clone(), set.clone(), ctx.clone());
        std::thread::spawn(move || loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let k = next.fetch_add(1, Ordering::Relaxed);
            let Some((qi, src, targets)) = items.get(k) else { break };
            let _ = tx.send((*qi, Status::Working));
            ctx.request_repaint();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| convert_one(src, targets, &set, overwrite))).unwrap_or_else(|_| Err("cannot decode this file".into()));
            let st = match r {
                Ok(0) => Status::Skipped,
                Ok(n) => {
                    if set.delete_originals && targets.iter().all(|t| t.1 != *src) {
                        crate::platform::move_to_trash(src);
                    }
                    Status::Done(n)
                }
                Err(e) => Status::Failed(e),
            };
            let _ = tx.send((*qi, st));
            ctx.request_repaint();
        });
    }
    Job { stop, rx, total, finished: 0, running: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_paths() {
        assert_eq!(clean_path("  \"C:\\Users\\x\\test\"  "), "C:\\Users\\x\\test");
        assert_eq!(clean_path("C:\\a b"), "C:\\a b");
        assert_eq!(clean_path("\""), "\"");
        assert_eq!(clean_path(""), "");
    }

    /// JPG to JPG in its own folder: the original is a file that exists, like any other
    #[test]
    fn the_original_is_not_overwritten_unasked() {
        let d = std::env::temp_dir().join(format!("vv_conv_self_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.jpg");
        let bytes = decode::jpeg_enc::encode(&Image::new(40, 30), 95, [0; 3]);
        std::fs::write(&p, &bytes).unwrap();
        let mut set = ConvertSet { subfolder_on: false, jpeg_quality: 10, ..Default::default() };
        for (k, f) in set.formats.iter_mut().enumerate() {
            f.on = k == 0;
        }
        // skip
        let (t, exists) = plan(&[p.clone()], &set, 1, &|_| None);
        assert_eq!(exists, 1);
        assert_eq!(convert_one(&p, &t[0], &set, false), Ok(0));
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
        assert_eq!(convert_stream(&p, &t[0], &set, false), Some(Ok(0)));
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
        // add a number
        let (t, _) = plan(&[p.clone()], &set, 2, &|_| None);
        assert_eq!(t[0][0].1, d.join("a (2).jpg"));
        assert_eq!(convert_one(&p, &t[0], &set, false), Ok(1));
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
        // overwrite, when that is what was chosen
        let (t, _) = plan(&[p.clone()], &set, 3, &|_| None);
        assert_eq!(convert_one(&p, &t[0], &set, true), Ok(1));
        assert_ne!(std::fs::read(&p).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// CONV_FILES="a.tif b.tif" CONV_OUT=dir: converted as a stream of rows and whole in memory, the same files
    #[test]
    #[ignore]
    fn stream_equals_memory() {
        let out = PathBuf::from(std::env::var("CONV_OUT").unwrap());
        for f in std::env::var("CONV_FILES").unwrap().split_whitespace() {
            let src = PathBuf::from(f);
            for ops in [vec![], vec![Op::Gray, Op::FlipH], vec![Op::Srgb]] {
                for fmt in 0..6 {
                    let mut set = ConvertSet { ops: ops.clone(), ..Default::default() };
                    set.formats[fmt].w = "700".into();
                    set.dds_mips = true;
                    let a = out.join(format!("s.{}", EXTS[fmt]));
                    let b = out.join(format!("m.{}", EXTS[fmt]));
                    convert_stream(&src, &[(fmt, a.clone())], &set, true).unwrap().unwrap();
                    convert_one(&src, &[(fmt, b.clone())], &set, true).unwrap();
                    assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap(), "{} {} {}", f, ops.iter().map(|o| o.name()).collect::<Vec<_>>().join("+"), EXTS[fmt]);
                }
            }
            println!("{}: same", f);
        }
    }

    /// A big picture from $VV_BIG converted to $VV_FMT (index into FORMATS); prints the peak memory.
    #[test]
    #[ignore]
    fn big_file() {
        let src = PathBuf::from(std::env::var("VV_BIG").unwrap());
        let f: usize = std::env::var("VV_FMT").map(|v| v.parse().unwrap()).unwrap_or(0);
        // next to the source, never over it
        let to = src.with_extension(format!("out.{}", EXTS[f]));
        let mut set = ConvertSet::default();
        if let Ok(w) = std::env::var("VV_W") {
            set.formats[f].w = w;
        }
        set.dds_mips = std::env::var("VV_MIPS").is_ok();
        let t = std::time::Instant::now();
        let r = convert_one(&src, &[(f, to.clone())], &set, true);
        let hwm = std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).unwrap().to_string();
        eprintln!("{:?} in {:.1} s, {}, out {} bytes", r, t.elapsed().as_secs_f32(), hwm, std::fs::metadata(&to).map(|m| m.len()).unwrap_or(0));
    }

    #[test]
    fn sizes() {
        let f = |w: &str, h: &str, a: bool| FormatSet { on: true, w: w.into(), h: h.into(), keep_aspect: a, resample: 3 };
        assert_eq!(target_size(4000, 3000, &f("", "", true)), (4000, 3000));
        assert_eq!(target_size(4000, 3000, &f("1920", "", true)), (1920, 1440));
        assert_eq!(target_size(4000, 3000, &f("", "600", true)), (800, 600));
        assert_eq!(target_size(4000, 3000, &f("1000", "1000", true)), (1000, 750));
        assert_eq!(target_size(4000, 3000, &f("100", "", false)), (100, 3000));
    }

    #[test]
    fn convert_files() {
        let d = std::env::temp_dir().join(format!("vv_conv_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut img = Image::new(64, 48);
        for (i, p) in img.rgba.chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(&[(i % 64 * 4) as u8, (i / 64 * 5) as u8, 90, if i % 7 == 0 { 0 } else { 255 }]);
        }
        let src = d.join("a.png");
        std::fs::write(&src, encode::png(&img, encode::Level::Fast, None, None)).unwrap();
        std::fs::write(d.join("b.png"), encode::png(&img, encode::Level::Fast, None, None)).unwrap();
        let mut set = ConvertSet::default();
        for f in set.formats.iter_mut() {
            f.on = true;
        }
        set.formats[0].w = "32".into();
        set.ops = vec![Op::Rot90, Op::Gray];
        set.name_tpl = "x".into();
        let items = vec![src.clone(), d.join("b.png")];
        let (pl, ex) = plan(&items, &set, 2, &|_| None);
        assert_eq!(ex, 0);
        // the second picture gets numbered names, not the same ones
        assert_eq!(pl[1][0].1.file_name().unwrap(), "x (2).jpg");
        for (k, s) in items.iter().enumerate() {
            assert_eq!(convert_one(s, &pl[k], &set, false).unwrap(), 6);
        }
        let out = d.join("converted");
        let j = decode::decode(&std::fs::read(out.join("x.jpg")).unwrap(), "jpg").ok().unwrap();
        assert_eq!((j.image.w, j.image.h), (32, 43));
        let p = decode::decode(&std::fs::read(out.join("x.png")).unwrap(), "png").ok().unwrap();
        assert_eq!((p.image.w, p.image.h), (48, 64));
        assert!(p.image.rgba.chunks_exact(4).all(|q| q[0] == q[1] && q[1] == q[2]));
        assert!(p.image.rgba.chunks_exact(4).any(|q| q[3] == 0));
        for e in ["gif", "bmp", "tga", "dds"] {
            assert!(decode::decode(&std::fs::read(out.join(format!("x.{}", e))).unwrap(), e).is_ok());
        }
        // existing files: counted; with "add a number" new names
        let (pl2, ex2) = plan(&items[..1], &set, 2, &|_| None);
        assert_eq!(ex2, 6);
        assert_eq!(pl2[0][1].1.file_name().unwrap(), "x (3).png");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// CONV_FILES="a b" CONV_OUT=dir: real photos to JPEG 1920 (time, size)
    #[test]
    #[ignore]
    fn photos() {
        let out = std::env::var("CONV_OUT").unwrap();
        let mut set = ConvertSet::default();
        set.into_original = false;
        set.into_dir = out.clone();
        set.subfolder_on = false;
        set.formats[0].w = "1920".into();
        set.formats[1].on = true;
        let items: Vec<PathBuf> = std::env::var("CONV_FILES").unwrap().split_whitespace().map(PathBuf::from).collect();
        let (pl, _) = plan(&items, &set, 3, &|_| None);
        for (k, f) in items.iter().enumerate() {
            let t = std::time::Instant::now();
            let r = convert_one(f, &pl[k], &set, true);
            println!("{} -> {:?} in {:?}", f.display(), pl[k].iter().map(|x| x.1.file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>(), t.elapsed());
            assert!(r.is_ok(), "{:?}", r.err());
        }
    }
}
