// Finding the pictures of the chosen folders and analysing them on all cores (JPEGs on the GPU when asked).
use super::Pic;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The pictures of `folders` (with their subfolders when `deep`) and single files; Affinity files are left out
/// (only their preview could be read).
pub fn list(sources: &[PathBuf], deep: bool, stop: &AtomicBool) -> Vec<PathBuf> {
    fn walk(d: &Path, deep: bool, out: &mut Vec<PathBuf>, stop: &AtomicBool) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        let mut dirs = Vec::new();
        for e in rd.flatten() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    if deep {
                        dirs.push(p);
                    }
                }
                Ok(_) => {
                    if picture_ext(&p) {
                        out.push(p);
                    }
                }
                Err(_) => {}
            }
        }
        for d in dirs {
            walk(&d, deep, out, stop);
        }
    }
    let mut out = Vec::new();
    for s in sources {
        if s.is_dir() {
            walk(s, deep, &mut out, stop);
        } else if picture_ext(s) {
            out.push(s.clone());
        }
    }
    // a file found twice (a folder and its subfolder both chosen) counts once
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()));
    out
}

fn picture_ext(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    crate::decode::is_supported_ext(&e) && !matches!(e.as_str(), "afphoto" | "afdesign" | "afpub" | "af")
}

/// Size, format and upright size from the file's header (the pixels are not read).
pub fn probe(path: &Path) -> Option<Pic> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    let (size, modified) = (meta.len(), meta.modified().ok());
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(64).read_to_end(&mut head).ok()?;
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let format = crate::decode::sniff(&head, &ext).filter(|f| *f != "AFFINITY")?;
    let (w, h) = crate::decode::probe(path)?;
    if w == 0 || h == 0 {
        return None;
    }
    Some(Pic { path: path.to_path_buf(), size, modified, format, w, h, ..Default::default() })
}

/// Analyses `pics[i]` for every i in `todo` on `threads` threads; `progress` gets the count done.
pub fn analyze_all(pics: &mut [Pic], todo: &[usize], threads: usize, gpu: Option<&super::gpu::Gpu>, stop: &AtomicBool, progress: &(dyn Fn(usize) + Sync)) {
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results: Vec<(usize, Option<super::analyze::Analysis>)> = std::thread::scope(|s| {
        let pics = &*pics;
        let hands: Vec<_> = (0..threads.max(1))
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let k = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&i) = todo.get(k) else { break };
                        let p = &pics[i];
                        let ext = p.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                        let a = crate::platform::with_whole_file(&p.path, |d| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::analyze::analyze(d, &ext, gpu.filter(|g| g.active())))).ok().flatten()).flatten();
                        out.push((i, a));
                        progress(done.fetch_add(1, Ordering::Relaxed) + 1);
                    }
                    out
                })
            })
            .collect();
        hands.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    for (i, a) in results {
        match a {
            Some(a) => pics[i].set(a),
            None => pics[i].note = "cannot be read".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    /// DUP_DIR=folder: finds the duplicates there and prints the groups
    #[test]
    #[ignore]
    fn groups() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let files = super::list(&[std::path::PathBuf::from(std::env::var("DUP_DIR").unwrap())], true, &stop);
        let mut pics: Vec<super::Pic> = files.iter().filter_map(|p| super::probe(p)).collect();
        let todo: Vec<usize> = (0..pics.len()).collect();
        let t = std::time::Instant::now();
        super::analyze_all(&mut pics, &todo, 4, None, &stop, &|_| {});
        println!("{} pictures analysed in {:?}", pics.len(), t.elapsed());
        for p in &pics {
            println!("{:40} {:5} {}x{} mean {} fine {:.3} slope {:.3} q {} {} flat {:.3} look {} map {}", p.name(), p.format, p.w, p.h, p.mean, p.fine, p.slope, p.quality, p.note, p.coef_flat, p.look.is_some(), p.map.is_some());
        }
        let groups = super::super::rank::find_groups(&mut pics, 6.0, 3.0, &Default::default(), &stop, &|_| {}).unwrap();
        for (k, g) in groups.iter().enumerate() {
            println!("group {}", k + 1);
            for &i in g {
                let p = &pics[i];
                println!("  {:6.1} (rules {:5.1}) {:40} {}x{} {} {}{}{}{}", p.score, p.rule_score, p.name(), p.w, p.h, p.note, if p.upscaled { "enlarged " } else { "" }, if p.overlay >= 0.5 { "overlay " } else { "" }, if p.smoothed { "smoothed " } else { "" }, if p.sharpened { "sharpened" } else { "" });
            }
        }
    }
}
