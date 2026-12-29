// Thumbnails for Manage: made on worker threads, cached as small JPEG files in "Thumbnails" next to the exe.
use crate::decode::{self, jpeg, jpeg_enc, Image};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

pub const SIZE: u32 = 256;
/// Disk cache limit in MB (0 = no disk cache), from Options.
pub static CACHE_MB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1024);

/// Bytes of thumbnails written since the cache was last trimmed.
static WRITTEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn limit() -> u64 {
    CACHE_MB.load(std::sync::atomic::Ordering::Relaxed) << 20
}

#[derive(Default)]
struct State {
    wanted: Vec<PathBuf>,
    inflight: HashSet<PathBuf>,
    done: Vec<(PathBuf, Option<Image>)>,
}

pub struct Thumbs {
    sh: Arc<(Mutex<State>, Condvar)>,
}

pub fn cache_dir() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("Thumbnails")
}

fn key(p: &Path) -> Option<PathBuf> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    // thumbnails made without colour management are kept apart (the default, with it, keeps the old names)
    let cm = if crate::decode::COLOR_MANAGE.load(std::sync::atomic::Ordering::Relaxed) { "" } else { "|raw" };
    let s = format!("{}|{}|{}|{}{}", p.to_string_lossy().to_lowercase(), m.len(), t, SIZE, cm);
    let mut h: u64 = 0xcbf29ce484222325; // FNV-1a
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    Some(cache_dir().join(format!("{:016x}.jpg", h)))
}

fn make(p: &Path) -> Option<Image> {
    let k = key(p);
    if let Some(k) = &k {
        if let Ok(d) = std::fs::read(k) {
            if let Some(mut img) = jpeg::decode(&d) {
                if let Some(a) = read_alpha(&d, (img.w * img.h) as usize) {
                    for (px, a) in img.rgba.chunks_exact_mut(4).zip(a) {
                        px[3] = a;
                    }
                }
                return Some(img);
            }
        }
    }
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let d = std::fs::read(p).ok()?;
    let img = decode::thumbnail(&d, &ext, SIZE)?;
    if let Some(k) = k.filter(|_| limit() > 0) {
        let _ = std::fs::create_dir_all(cache_dir());
        // colour as a JPEG; transparency (DDS, TGA, PNG textures) as a packed plane after the end of the JPEG,
        // which JPEG readers ignore
        let opaque = img.rgba.chunks_exact(4).all(|px| px[3] == 255);
        let mut solid = img.clone();
        if !opaque {
            for px in solid.rgba.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        let mut data = jpeg_enc::encode_with_comment(&solid, 85, [0, 0, 0], Some(&format!("zgphotomanager-src:{}", p.to_string_lossy())));
        if !opaque {
            write_alpha(&mut data, &img);
        }
        // written under another name first, so a crash or a full disk never leaves a broken thumbnail
        let tmp = k.with_extension("tmp");
        let len = data.len() as u64;
        if std::fs::write(&tmp, data).is_ok() {
            if std::fs::rename(&tmp, &k).is_err() {
                let _ = std::fs::remove_file(&tmp);
            } else if WRITTEN.fetch_add(len, std::sync::atomic::Ordering::Relaxed) + len > limit() / 10 {
                // a long session in big folders must not outgrow the limit until the next start
                WRITTEN.store(0, std::sync::atomic::Ordering::Relaxed);
                std::thread::spawn(trim_cache);
            }
        }
    }
    Some(img)
}

const ALPHA_TAG: &[u8; 4] = b"VVA1";

/// Appends the alpha plane, run-length packed (count, value), then its length and a tag.
fn write_alpha(out: &mut Vec<u8>, img: &Image) {
    let start = out.len();
    let a: Vec<u8> = img.rgba.chunks_exact(4).map(|p| p[3]).collect();
    let mut i = 0;
    while i < a.len() {
        let v = a[i];
        let mut n = 1;
        while i + n < a.len() && a[i + n] == v && n < 255 {
            n += 1;
        }
        out.push(n as u8);
        out.push(v);
        i += n;
    }
    let len = (out.len() - start) as u32;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(ALPHA_TAG);
}

/// The alpha plane written by `write_alpha`, when the file has one and it fits the picture.
fn read_alpha(d: &[u8], pixels: usize) -> Option<Vec<u8>> {
    if d.len() < 8 || &d[d.len() - 4..] != ALPHA_TAG {
        return None;
    }
    let len = u32::from_le_bytes(d[d.len() - 8..d.len() - 4].try_into().ok()?) as usize;
    let rle = d.get(d.len().checked_sub(8 + len)?..d.len() - 8)?;
    let mut a = Vec::with_capacity(pixels);
    for pair in rle.chunks_exact(2) {
        a.extend(std::iter::repeat_n(pair[1], pair[0] as usize));
    }
    (a.len() == pixels).then_some(a)
}

/// One of our own cache files: 16 hex digits + ".jpg" (or ".tmp" while written). The folder has a common name
/// and may hold other files; those are never counted, trimmed or deleted.
fn own_file(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else { return false };
    let Some((stem, ext)) = name.split_once('.') else { return false };
    stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) && (ext == "jpg" || ext == "tmp")
}

/// Our files in the cache folder.
fn own_files() -> Vec<std::fs::DirEntry> {
    std::fs::read_dir(cache_dir()).map(|rd| rd.filter_map(|e| e.ok()).filter(|e| own_file(&e.path())).collect()).unwrap_or_default()
}

/// Size of the cache on disk in bytes.
pub fn used() -> u64 {
    own_files().iter().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()
}

/// Deletes every cached thumbnail.
pub fn clear() {
    for e in own_files() {
        let _ = std::fs::remove_file(e.path());
    }
}

/// Keeps the cache under its limit (oldest files go first).
pub fn trim_cache() {
    let mut v: Vec<(std::time::SystemTime, u64, PathBuf)> = own_files()
        .into_iter()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = v.iter().map(|x| x.1).sum();
    let lim = limit();
    if total <= lim {
        return;
    }
    v.sort_by_key(|x| x.0);
    for (_, len, p) in v {
        if total <= lim * 8 / 10 {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
        }
    }
}

impl Thumbs {
    pub fn new(threads: usize, repaint: Arc<Mutex<Option<eframe::egui::Context>>>) -> Thumbs {
        let sh: Arc<(Mutex<State>, Condvar)> = Arc::new((Mutex::new(State::default()), Condvar::new()));
        std::thread::spawn(trim_cache);
        for _ in 0..threads {
            let sh = sh.clone();
            let repaint = repaint.clone();
            std::thread::spawn(move || loop {
                let p = {
                    let (m, cv) = &*sh;
                    let mut s = m.lock().unwrap();
                    loop {
                        let next = s.wanted.iter().find(|p| !s.inflight.contains(*p)).cloned();
                        if let Some(p) = next {
                            s.inflight.insert(p.clone());
                            s.wanted.retain(|x| x != &p);
                            break p;
                        }
                        s = cv.wait(s).unwrap();
                    }
                };
                // never lose a worker to a damaged file
                let img = std::panic::catch_unwind(|| make(&p)).ok().flatten().filter(|i| i.w > 0 && i.h > 0 && i.rgba.len() >= i.w as usize * i.h as usize * 4);
                {
                    let (m, _) = &*sh;
                    let mut s = m.lock().unwrap();
                    s.inflight.remove(&p);
                    s.done.push((p, img));
                }
                if let Some(c) = repaint.lock().unwrap().as_ref() {
                    c.request_repaint();
                }
            });
        }
        Thumbs { sh }
    }

    /// Files that need a thumbnail, most important first (replaces the previous list).
    pub fn want(&self, list: Vec<PathBuf>) {
        let (m, cv) = &*self.sh;
        let mut s = m.lock().unwrap();
        let list: Vec<PathBuf> = list.into_iter().filter(|p| !s.inflight.contains(p)).collect();
        if s.wanted != list {
            s.wanted = list;
            cv.notify_all();
        }
    }

    pub fn take(&self) -> Vec<(PathBuf, Option<Image>)> {
        std::mem::take(&mut self.sh.0.lock().unwrap().done)
    }

    /// true when a thumbnail of one of these files is being made (one lock for the whole list).
    pub fn busy_any<'a>(&self, mut paths: impl Iterator<Item = &'a Path>) -> bool {
        let s = self.sh.0.lock().unwrap();
        !s.inflight.is_empty() && paths.any(|p| s.inflight.contains(p))
    }
}

/// One cached thumbnail: its file, size, and the picture it was made from (None for unknown).
pub struct Entry {
    pub file: PathBuf,
    pub bytes: u64,
    pub source: Option<PathBuf>,
}

/// Source path stored in the COM segment of a cached thumbnail.
fn source_of(d: &[u8]) -> Option<PathBuf> {
    let mut p = 2;
    while p + 4 <= d.len() && d[p] == 0xFF {
        let m = d[p + 1];
        let len = ((d[p + 2] as usize) << 8) | d[p + 3] as usize;
        if m == 0xFE {
            let s = std::str::from_utf8(d.get(p + 4..p + 2 + len)?).ok()?;
            // "vibeviewer-src:" is what versions up to 0.9.3 wrote (the program's old name)
            return s.strip_prefix("zgphotomanager-src:").or_else(|| s.strip_prefix("vibeviewer-src:")).map(PathBuf::from);
        }
        if m == 0xDA {
            break;
        }
        p += 2 + len;
    }
    None
}

/// Reads the whole cache (only the beginning of every file).
pub fn scan() -> Vec<Entry> {
    use std::io::Read;
    let mut v = Vec::new();
    for e in own_files() {
        let p = e.path();
        if p.extension().map(|x| x != "jpg").unwrap_or(true) {
            continue;
        }
        let bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
        let mut head = vec![0u8; 4096];
        let n = std::fs::File::open(&p).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
        head.truncate(n);
        v.push(Entry { file: p, bytes, source: source_of(&head) });
    }
    v
}

/// Deletes the cached thumbnails of pictures in `dir` and its subfolders; returns how many.
pub fn remove_folder(dir: &Path) -> usize {
    let mut n = 0;
    for e in scan() {
        if e.source.as_ref().map(|s| s.starts_with(dir)).unwrap_or(false) && std::fs::remove_file(&e.file).is_ok() {
            n += 1;
        }
    }
    n
}

/// Deletes thumbnails whose picture no longer exists (and those without a known source). Thumbnails of pictures
/// on drives that are not connected are kept.
pub fn remove_orphans() {
    let mut off = Offline::default();
    for e in scan() {
        if e.source.as_ref().map(|s| !off.check(s) && !s.is_file()).unwrap_or(true) {
            let _ = std::fs::remove_file(&e.file);
        }
    }
}

/// Tells whether a path lies on a drive that is not connected now (USB disk, card, network share), so its
/// thumbnails are kept. Results are remembered per drive: an unreachable network share can take seconds to answer.
#[derive(Default)]
pub struct Offline {
    known: std::collections::HashMap<PathBuf, bool>,
}

impl Offline {
    /// The drive part of a path: `E:\`, `\\server\share\`, or on Linux the mount point under /media, /mnt, /run/media.
    fn drive_of(p: &Path) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            use std::path::Component;
            let mut r = PathBuf::new();
            for c in p.components() {
                match c {
                    Component::Prefix(_) | Component::RootDir => r.push(c.as_os_str()),
                    _ => break,
                }
            }
            if r.as_os_str().is_empty() {
                None
            } else {
                Some(r)
            }
        }
        #[cfg(not(windows))]
        {
            let s = p.to_string_lossy();
            // /media/<label>, /media/<user>/<label>, /run/media/<user>/<label>, /mnt/<name>
            let (base, depth) = if s.starts_with("/run/media/") {
                ("/run/media", 2)
            } else if s.starts_with("/media/") {
                ("/media", if std::env::var("USER").map(|u| s.starts_with(&format!("/media/{}/", u))).unwrap_or(false) { 2 } else { 1 })
            } else if s.starts_with("/mnt/") {
                ("/mnt", 1)
            } else {
                return None;
            };
            let rest: Vec<_> = p.strip_prefix(base).ok()?.components().take(depth).collect();
            if rest.len() < depth {
                return None;
            }
            let mut r = PathBuf::from(base);
            for c in rest {
                r.push(c);
            }
            Some(r)
        }
    }

    pub fn check(&mut self, p: &Path) -> bool {
        let Some(d) = Self::drive_of(p) else { return false };
        *self.known.entry(d.clone()).or_insert_with(|| {
            #[cfg(windows)]
            {
                !d.is_dir()
            }
            #[cfg(not(windows))]
            {
                // a mount point that is missing or empty: nothing is mounted there
                std::fs::read_dir(&d).map(|mut rd| rd.next().is_none()).unwrap_or(true)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn own_files_only() {
        use std::path::Path;
        assert!(super::own_file(Path::new("/x/0123456789abcdef.jpg")));
        assert!(super::own_file(Path::new("/x/0123456789abcdef.tmp")));
        assert!(!super::own_file(Path::new("/x/holiday.jpg")));
        assert!(!super::own_file(Path::new("/x/0123456789ABCDEF.jpg")));
        assert!(!super::own_file(Path::new("/x/0123456789abcdef.jpg.bak")));
        assert!(!super::own_file(Path::new("/x/0123456789abcde.jpg")));
    }

    #[test]
    fn alpha_round_trip() {
        let mut img = crate::decode::Image::new(37, 21);
        for (i, px) in img.rgba.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[200, 100, 50, if i % 7 == 0 { 0 } else if i % 3 == 0 { 128 } else { 255 }]);
        }
        let mut d = vec![0xFF, 0xD8, 0xFF, 0xD9];
        super::write_alpha(&mut d, &img);
        let a = super::read_alpha(&d, 37 * 21).unwrap();
        assert!(a.iter().zip(img.rgba.chunks_exact(4)).all(|(a, p)| *a == p[3]));
        assert!(super::read_alpha(&d, 37 * 20).is_none());
    }
}
