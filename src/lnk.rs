// Windows shortcuts (.lnk, the Shell Link format [MS-SHLLINK]): reads where a shortcut points, without the
// Shell API. Only the path is read (local path, network path, or the path relative to the shortcut).
use std::path::{Path, PathBuf};

fn u16_at(d: &[u8], p: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(p..p + 2)?.try_into().ok()?) as usize)
}

fn u32_at(d: &[u8], p: usize) -> Option<usize> {
    Some(u32::from_le_bytes(d.get(p..p + 4)?.try_into().ok()?) as usize)
}

/// Zero-terminated string in the system ANSI code page.
fn ansi(d: &[u8], p: usize) -> Option<String> {
    let b = d.get(p..)?;
    let n = b.iter().position(|&c| c == 0)?;
    Some(crate::platform::from_ansi(&b[..n]))
}

/// Zero-terminated UTF-16 string.
fn wide(d: &[u8], p: usize) -> Option<String> {
    let mut v = Vec::new();
    let mut q = p;
    loop {
        let c = u16_at(d, q)? as u16;
        if c == 0 {
            break;
        }
        v.push(c);
        q += 2;
    }
    Some(String::from_utf16_lossy(&v))
}

/// Paths a shortcut file holds, in the order Windows tries them: local path, network path, path relative
/// to the shortcut. None of them has to exist.
pub fn targets(lnk: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let _ = read_targets(lnk, &mut v);
    v
}

fn read_targets(lnk: &Path, out: &mut Vec<PathBuf>) -> Option<()> {
    let d = std::fs::read(lnk).ok().filter(|d| d.len() >= 0x4C && d.len() < 1 << 20)?;
    if u32_at(&d, 0)? != 0x4C || d[4..8] != [0x01, 0x14, 0x02, 0x00] {
        return None;
    }
    let flags = u32_at(&d, 0x14)?;
    let mut p = 0x4C;
    if flags & 0x01 != 0 {
        p += 2 + u16_at(&d, p)?; // LinkTargetIDList
    }
    if flags & 0x02 != 0 {
        // LinkInfo
        let li = p;
        let size = u32_at(&d, li)?;
        let hsize = u32_at(&d, li + 4)?;
        let lflags = u32_at(&d, li + 8)?;
        let suffix = if hsize >= 0x24 { u32_at(&d, li + 0x20).filter(|&o| o > 0).and_then(|o| wide(&d, li + o)) } else { None }
            .or_else(|| u32_at(&d, li + 0x18).and_then(|o| ansi(&d, li + o)))
            .unwrap_or_default();
        if lflags & 0x01 != 0 {
            let base = if hsize >= 0x24 { u32_at(&d, li + 0x1C).filter(|&o| o > 0).and_then(|o| wide(&d, li + o)) } else { None }.or_else(|| u32_at(&d, li + 0x10).and_then(|o| ansi(&d, li + o)));
            if let Some(b) = base.filter(|b| !b.is_empty()) {
                out.push(PathBuf::from(b + &suffix));
            }
        }
        if lflags & 0x02 != 0 {
            // CommonNetworkRelativeLink: \\server\share
            let n = li + u32_at(&d, li + 0x14)?;
            let nsize = u32_at(&d, n + 4)?;
            let net = if nsize > 0x14 { u32_at(&d, n + 0x14).filter(|&o| o > 0).and_then(|o| wide(&d, n + o)) } else { None }.or_else(|| u32_at(&d, n + 8).and_then(|o| ansi(&d, n + o)));
            if let Some(net) = net.filter(|s| !s.is_empty()) {
                let sep = if suffix.is_empty() || net.ends_with('\\') { "" } else { "\\" };
                out.push(PathBuf::from(net + sep + &suffix));
            }
        }
        p = li + size;
    }
    // StringData: NAME, RELATIVE_PATH, … (counted strings, UTF-16 when IsUnicode)
    let unicode = flags & 0x80 != 0;
    let read = |p: &mut usize| -> Option<String> {
        let n = u16_at(&d, *p)?;
        *p += 2;
        let s = if unicode {
            let b = d.get(*p..*p + n * 2)?;
            *p += n * 2;
            String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
        } else {
            let b = d.get(*p..*p + n)?;
            *p += n;
            crate::platform::from_ansi(b)
        };
        Some(s)
    };
    if flags & 0x04 != 0 {
        read(&mut p)?; // name (description)
    }
    if flags & 0x08 != 0 {
        let rel = read(&mut p)?;
        let rel = rel.replace('\\', std::path::MAIN_SEPARATOR_STR);
        let j = lnk.parent()?.join(rel);
        // "C:\x\.\y" → "C:\x\y"
        out.push(j.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect());
    }
    Some(())
}

/// Whether the shortcut was made for a folder (the target's attributes are stored in the shortcut itself).
fn made_for_folder(lnk: &Path) -> bool {
    use std::io::Read;
    let mut h = [0u8; 0x1C];
    std::fs::File::open(lnk).and_then(|mut f| f.read_exact(&mut h)).is_ok() && u32_at(&h, 0) == Some(0x4C) && u32_at(&h, 0x18).map(|a| a & 0x10 != 0).unwrap_or(false)
}

/// Folder a shortcut points to, for listing a folder (nothing has been opened yet).
/// Only targets on local disks are checked. A network target (\\server\share or a network drive letter) or one
/// on a removable drive is not touched: checking it would connect to that server (and log in to it) just because
/// a folder holding the shortcut is shown, or wait for a drive that is not there. Such a shortcut is shown when it
/// was made for a folder; whether the folder is there is found out when it is opened.
pub fn folder(lnk: &Path) -> Option<PathBuf> {
    if !made_for_folder(lnk) {
        return None;
    }
    let all = targets(lnk);
    let mut first_unchecked = None;
    for t in &all {
        if crate::platform::is_local_disk(t) {
            if t.is_dir() {
                return Some(t.clone());
            }
        } else if first_unchecked.is_none() {
            first_unchecked = Some(t.clone());
        }
    }
    first_unchecked
}

#[cfg(test)]
mod tests {
    /// LNK_FILES="a.lnk;b.lnk" cargo test --release lnk_dump -- --ignored --nocapture
    #[test]
    #[ignore]
    fn lnk_dump() {
        for f in std::env::var("LNK_FILES").unwrap_or_default().split(';').filter(|s| !s.is_empty()) {
            println!("{} -> {:?}", f, super::targets(std::path::Path::new(f)));
        }
        if let Ok(d) = std::env::var("LNK_DIR") {
            for e in std::fs::read_dir(d).unwrap().filter_map(|e| e.ok()) {
                if e.path().extension().map(|x| x == "lnk").unwrap_or(false) {
                    let t = super::targets(&e.path());
                    println!("{:?} -> {:?} dirs={:?}", e.path(), t, t.iter().map(|p| p.is_dir()).collect::<Vec<_>>());
                }
            }
        }
    }
}
