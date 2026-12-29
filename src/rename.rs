// Batch renaming: the steps (template, search and replace, case, insert, remove, spaces) turn the names of the
// queue into new names; conflicts are found before anything is renamed, and a rename can be undone.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Values for the {…} fields of a template.
#[derive(Clone, Default, PartialEq)]
pub struct Meta {
    pub date: Option<String>,
    pub time: Option<String>,
    pub size: Option<(u32, u32)>,
    pub camera: Option<String>,
    /// modified time of the file (when there is no EXIF date): "YYYY-MM-DD", "HH-MM-SS"
    pub mdate: Option<(String, String)>,
}

pub const STEP_NAMES: [&str; 6] = ["Template", "Search and replace", "Case change", "Insert text", "Remove text", "Strip spaces"];

#[derive(Clone, PartialEq)]
pub struct RenameSet {
    /// the steps in their order (indices into STEP_NAMES) and which of them are on
    pub order: [usize; 6],
    pub on: [bool; 6],
    pub template: String,
    pub letters: bool,
    pub start: i64,
    pub step: i64,
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub include_ext: bool,
    /// 0 no change, 1 lowercase, 2 uppercase, 3 title case
    pub case_name: u8,
    /// 0 no change, 1 lowercase, 2 uppercase
    pub case_ext: u8,
    pub insert: String,
    /// 0 at the start, 1 at the end, 2 after `insert_at` characters
    pub insert_pos: u8,
    pub insert_at: usize,
    /// 0 from the start, 1 from the end, 2 after `remove_at` characters
    pub remove_pos: u8,
    pub remove_at: usize,
    pub remove_count: usize,
    /// 0 remove all, 1 replace by `strip_with`, 2 only at both ends
    pub strip_mode: u8,
    pub strip_with: String,
    pub remove_done: bool,
    /// false: rename the originals; true: copy them under the new names into `copy_dir`
    pub copy: bool,
    pub copy_dir: String,
    /// copies onto existing files: 0 ask, 1 skip, 2 add a number, 3 overwrite
    pub existing: u8,
}

impl Default for RenameSet {
    fn default() -> Self {
        RenameSet {
            order: [0, 1, 2, 3, 4, 5],
            on: [true, false, false, false, false, false],
            template: "*".into(),
            letters: false,
            start: 1,
            step: 1,
            find: String::new(),
            replace: String::new(),
            case_sensitive: false,
            include_ext: false,
            case_name: 0,
            case_ext: 0,
            insert: String::new(),
            insert_pos: 1,
            insert_at: 0,
            remove_pos: 0,
            remove_at: 0,
            remove_count: 0,
            strip_mode: 1,
            strip_with: "_".into(),
            remove_done: false,
            copy: false,
            copy_dir: String::new(),
            existing: 0,
        }
    }
}

impl RenameSet {
    /// true when a step needs the picture's metadata ({date}, {w}…)
    pub fn needs_meta(&self) -> bool {
        let uses = |s: &str| ["{date}", "{time}", "{w}", "{h}", "{camera}"].iter().any(|t| s.contains(t));
        (self.on[0] && uses(&self.template)) || (self.on[1] && uses(&self.replace)) || (self.on[3] && uses(&self.insert))
    }
}

/// A number as letters: 1 = A, 26 = Z, 27 = AA…
fn letters(mut n: i64) -> String {
    if n < 1 {
        return "A".into();
    }
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// Replaces `*` (the original name), runs of `#` (the number, padded to the run) and the {fields}.
pub fn fill(tpl: &str, stem: &str, ext: &str, folder: &str, number: i64, use_letters: bool, meta: Option<&Meta>) -> String {
    let mut out = String::new();
    let ch: Vec<char> = tpl.chars().collect();
    let mut i = 0;
    while i < ch.len() {
        match ch[i] {
            '*' => {
                out.push_str(stem);
                i += 1;
            }
            '#' => {
                let mut n = 0;
                while i < ch.len() && ch[i] == '#' {
                    n += 1;
                    i += 1;
                }
                let s = if use_letters { letters(number) } else { number.abs().to_string() };
                let pad = if use_letters { 'A' } else { '0' };
                if number < 0 && !use_letters {
                    out.push('-');
                }
                for _ in s.chars().count()..n {
                    out.push(pad);
                }
                out.push_str(&s);
            }
            '{' => {
                let end = ch[i..].iter().position(|&c| c == '}').map(|e| i + e);
                let Some(end) = end else {
                    out.push('{');
                    i += 1;
                    continue;
                };
                let key: String = ch[i + 1..end].iter().collect();
                let m = meta.cloned().unwrap_or_default();
                let v = match key.as_str() {
                    "date" => m.date.or(m.mdate.as_ref().map(|d| d.0.clone())),
                    "time" => m.time.or(m.mdate.as_ref().map(|d| d.1.clone())),
                    "w" => m.size.map(|s| s.0.to_string()),
                    "h" => m.size.map(|s| s.1.to_string()),
                    "camera" => m.camera,
                    "folder" => Some(folder.to_string()),
                    "ext" => Some(ext.to_string()),
                    _ => None,
                };
                match v {
                    Some(v) => out.push_str(&v),
                    None if ["date", "time", "w", "h", "camera"].contains(&key.as_str()) => {}
                    None => out.extend(&ch[i..=end]),
                }
                i = end + 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn title_case(s: &str) -> String {
    let mut out = String::new();
    let mut start = true;
    for c in s.chars() {
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        start = c.is_whitespace() || c == '_' || c == '-' || c == '.';
    }
    out
}

fn replace_ci(s: &str, find: &str, with: &str) -> String {
    if find.is_empty() {
        return s.to_string();
    }
    let ls = s.to_lowercase();
    let lf = find.to_lowercase();
    // positions are taken in the lowercase text; only when lowercasing keeps the length are they the same
    if ls.len() != s.len() {
        return s.replace(find, with);
    }
    let mut out = String::new();
    let mut i = 0;
    while let Some(k) = ls[i..].find(&lf) {
        out.push_str(&s[i..i + k]);
        out.push_str(with);
        i += k + lf.len();
    }
    out.push_str(&s[i..]);
    out
}

/// The new file name (with extension) of every item; `index` counts from 0 in queue order.
pub fn new_name(path: &Path, index: usize, set: &RenameSet, meta: Option<&Meta>) -> String {
    let stem0 = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext0 = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let folder = path.parent().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    let number = set.start + index as i64 * set.step;
    let (mut stem, mut ext) = (stem0.clone(), ext0.clone());
    for &s in &set.order {
        if !set.on[s] {
            continue;
        }
        match s {
            0 => stem = fill(&set.template, &stem, &ext0, &folder, number, set.letters, meta),
            1 if !set.find.is_empty() => {
                let with = fill(&set.replace, &stem0, &ext0, &folder, number, set.letters, meta);
                let mut whole = if set.include_ext && !ext.is_empty() { format!("{}.{}", stem, ext) } else { stem.clone() };
                whole = if set.case_sensitive { whole.replace(&set.find, &with) } else { replace_ci(&whole, &set.find, &with) };
                if set.include_ext && !ext.is_empty() {
                    match whole.rfind('.') {
                        Some(k) => {
                            ext = whole[k + 1..].to_string();
                            stem = whole[..k].to_string();
                        }
                        None => {
                            stem = whole;
                            ext = String::new();
                        }
                    }
                } else {
                    stem = whole;
                }
            }
            2 => {
                stem = match set.case_name {
                    1 => stem.to_lowercase(),
                    2 => stem.to_uppercase(),
                    3 => title_case(&stem),
                    _ => stem,
                };
                ext = match set.case_ext {
                    1 => ext.to_lowercase(),
                    2 => ext.to_uppercase(),
                    _ => ext,
                };
            }
            3 if !set.insert.is_empty() => {
                let text = fill(&set.insert, &stem0, &ext0, &folder, number, set.letters, meta);
                let ch: Vec<char> = stem.chars().collect();
                let at = match set.insert_pos {
                    0 => 0,
                    1 => ch.len(),
                    _ => set.insert_at.min(ch.len()),
                };
                stem = ch[..at].iter().collect::<String>() + &text + &ch[at..].iter().collect::<String>();
            }
            4 if set.remove_count > 0 => {
                let ch: Vec<char> = stem.chars().collect();
                let n = set.remove_count.min(ch.len());
                let (a, b) = match set.remove_pos {
                    0 => (0, n),
                    1 => (ch.len() - n, ch.len()),
                    _ => {
                        let a = set.remove_at.min(ch.len());
                        (a, (a + n).min(ch.len()))
                    }
                };
                stem = ch[..a].iter().chain(ch[b..].iter()).collect();
            }
            5 => {
                stem = match set.strip_mode {
                    0 => stem.chars().filter(|c| *c != ' ').collect(),
                    1 => stem.replace(' ', &set.strip_with),
                    _ => stem.trim().to_string(),
                };
            }
            _ => {}
        }
    }
    if ext.is_empty() { stem } else { format!("{}.{}", stem, ext) }
}

/// Why a new name cannot be used.
#[derive(Clone, PartialEq, Debug)]
pub enum Problem {
    Invalid,
    Duplicate,
    Exists,
}

impl Problem {
    pub fn text(&self) -> &'static str {
        match self {
            Problem::Invalid => "invalid name",
            Problem::Duplicate => "same name twice",
            Problem::Exists => "exists",
        }
    }
}

fn key(p: &Path) -> String {
    // Windows names do not differ in case
    if cfg!(windows) { p.to_string_lossy().to_lowercase() } else { p.to_string_lossy().to_string() }
}

pub fn invalid(name: &str) -> bool {
    let bad = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    let stem = name.split('.').next().unwrap_or("").to_uppercase();
    name.trim().is_empty() || name.chars().any(|c| bad.contains(&c) || (c as u32) < 32) || name.ends_with('.') || name.ends_with(' ')
        || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ["COM", "LPT"].iter().any(|d| stem.strip_prefix(d).map(|n| n.len() == 1 && ('1'..='9').contains(&n.chars().next().unwrap())).unwrap_or(false))
        || (if cfg!(windows) { name.encode_utf16().count() } else { name.len() }) > 255 // the longest name a disk takes
}

/// Problems of the planned targets: (index, problem). With `renames` the sources free their names (they are
/// renamed in the same run); copies leave them taken. `exists` tells whether a path is taken on the disk.
pub fn check(paths: &[PathBuf], targets: &[PathBuf], renames: bool, exists: impl Fn(&Path) -> bool) -> HashMap<usize, Problem> {
    let mut out = HashMap::new();
    let sources: HashSet<String> = if renames { paths.iter().map(|p| key(p)).collect() } else { HashSet::new() };
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (i, (p, to)) in paths.iter().zip(targets).enumerate() {
        if to.file_name().map(|n| invalid(&n.to_string_lossy())).unwrap_or(true) {
            out.insert(i, Problem::Invalid);
            continue;
        }
        let k = key(to);
        if let Some(&j) = seen.get(&k) {
            out.insert(i, Problem::Duplicate);
            out.entry(j).or_insert(Problem::Duplicate);
            continue;
        }
        seen.insert(k.clone(), i);
        // a name taken by a file that is not renamed in this run (renamed ones free their names)
        if key(p) != k && !sources.contains(&k) && exists(to) {
            out.insert(i, Problem::Exists);
        }
    }
    out
}

/// Puts a file waiting under its temporary name back to `from`. Another file of the run may have that name by now;
/// it is never overwritten, the file then gets a free name. Returns where the file is.
fn put_back(tmp: &Path, from: &Path) -> PathBuf {
    let to = if from.exists() { crate::fileops::free_name(from) } else { from.to_path_buf() };
    if std::fs::rename(tmp, &to).is_ok() { to } else { tmp.to_path_buf() }
}

/// Renames in two steps (first to temporary names), so names can be swapped; returns the renames done
/// (old, new) and the failures. On a failure in the second step the file keeps its old name; when that is taken by
/// then, it is in both lists, with the name it got (so the queue finds it and Undo brings it back).
pub fn run(plan: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, String)>) {
    let stamp = std::process::id();
    let mut temp: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    let mut failed = Vec::new();
    for (k, (from, to)) in plan.iter().enumerate() {
        if from == to {
            continue;
        }
        let tmp = from.with_file_name(format!(".vvren-{}-{}.tmp", stamp, k));
        match std::fs::rename(from, &tmp) {
            Ok(()) => temp.push((from.clone(), tmp, to.clone())),
            Err(e) => failed.push((from.clone(), e.kind().to_string())),
        }
    }
    let mut done = Vec::new();
    for (from, tmp, to) in temp {
        let why = if to.exists() && key(&to) != key(&from) {
            "exists".to_string()
        } else {
            match std::fs::rename(&tmp, &to) {
                Ok(()) => {
                    done.push((from, to));
                    continue;
                }
                Err(e) => e.kind().to_string(),
            }
        };
        let now = put_back(&tmp, &from);
        if now == from {
            failed.push((from, why));
        } else {
            let name = now.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            failed.push((from.clone(), format!("{}, kept as \u{201C}{}\u{201D}", why, name)));
            done.push((from, now));
        }
    }
    (done, failed)
}

/// Copies the files under their new names. `existing`: 1 skip, 2 add a number, 3 overwrite (the old file
/// goes to the Recycle Bin when the drive has one). Returns the copies made (source, copy), the skipped
/// sources and the failures.
pub fn copy_run(plan: &[(PathBuf, PathBuf)], existing: u8) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let (mut done, mut skipped, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for (from, to) in plan {
        if let Some(d) = to.parent() {
            if let Err(e) = std::fs::create_dir_all(d) {
                failed.push((from.clone(), e.kind().to_string()));
                continue;
            }
        }
        let mut to = to.clone();
        if key(&to) == key(from) {
            skipped.push(from.clone());
            continue;
        }
        if to.exists() {
            match existing {
                2 => to = crate::fileops::free_name(&to),
                3 => {
                    // a file the bin does not take stays (without a bin the copy overwrites it)
                    if crate::platform::has_recycle_bin(&to) && !crate::platform::move_to_trash(&to) {
                        failed.push((from.clone(), "cannot replace".into()));
                        continue;
                    }
                }
                _ => {
                    skipped.push(from.clone());
                    continue;
                }
            }
        }
        match crate::fileops::copy_all(from, &to) {
            Ok(()) => done.push((from.clone(), to)),
            Err(e) => failed.push((from.clone(), e.kind().to_string())),
        }
    }
    (done, skipped, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tg(paths: &[PathBuf], names: &[String]) -> Vec<PathBuf> {
        paths.iter().zip(names).map(|(p, n)| p.with_file_name(n)).collect()
    }

    #[test]
    fn templates_and_steps() {
        let p = Path::new("/x/Fotky/IMG 0012.JPG");
        let mut s = RenameSet { template: "Dov_###".into(), ..Default::default() };
        assert_eq!(new_name(p, 0, &s, None), "Dov_001.JPG");
        assert_eq!(new_name(p, 11, &s, None), "Dov_012.JPG");
        s.template = "{folder}-*-#".into();
        s.start = 9;
        assert_eq!(new_name(p, 1, &s, None), "Fotky-IMG 0012-10.JPG");
        s.letters = true;
        s.template = "x##".into();
        s.start = 27;
        assert_eq!(new_name(p, 0, &s, None), "xAA.JPG");
        let m = Meta { date: Some("2024-05-06".into()), size: Some((4000, 3000)), ..Default::default() };
        let s = RenameSet { template: "{date}_{w}x{h}_*".into(), ..Default::default() };
        assert!(s.needs_meta());
        assert_eq!(new_name(p, 0, &s, Some(&m)), "2024-05-06_4000x3000_IMG 0012.JPG");
        // search/replace, case, insert, remove, spaces in their order
        let mut s = RenameSet::default();
        s.on = [false, true, true, true, true, true];
        s.find = "img".into();
        s.replace = "pic".into();
        s.case_name = 3;
        s.case_ext = 1;
        s.insert = "!".into();
        s.insert_pos = 0;
        s.remove_count = 1;
        s.remove_pos = 1;
        s.strip_mode = 1;
        assert_eq!(new_name(p, 0, &s, None), "!Pic_001.jpg");
        s.order = [5, 4, 3, 2, 1, 0];
        assert_eq!(new_name(p, 0, &s, None), "!pic_001.jpg");
    }

    #[test]
    fn conflicts() {
        let paths = vec![PathBuf::from("/d/a.jpg"), PathBuf::from("/d/b.jpg"), PathBuf::from("/d/c.jpg")];
        // swapping a and b is fine, c onto an existing file is not, a name twice is not
        let names = vec!["b.jpg".to_string(), "a.jpg".to_string(), "x.jpg".to_string()];
        let pr = check(&paths, &tg(&paths, &names), true, |p| p.ends_with("x.jpg"));
        assert_eq!(pr.get(&2), Some(&Problem::Exists));
        assert!(pr.get(&0).is_none() && pr.get(&1).is_none());
        let pr = check(&paths, &tg(&paths, &["n.jpg".into(), "n.jpg".into(), "bad?.jpg".into()]), true, |_| false);
        assert_eq!(pr.get(&0), Some(&Problem::Duplicate));
        assert_eq!(pr.get(&2), Some(&Problem::Invalid));
    }

    #[test]
    fn swap_on_disk_and_undo() {
        let d = std::env::temp_dir().join(format!("vv_ren_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.jpg"), b"A").unwrap();
        std::fs::write(d.join("b.jpg"), b"B").unwrap();
        let plan = vec![(d.join("a.jpg"), d.join("b.jpg")), (d.join("b.jpg"), d.join("a.jpg"))];
        let (done, failed) = run(&plan);
        assert!(failed.is_empty());
        assert_eq!(std::fs::read(d.join("b.jpg")).unwrap(), b"A");
        let back: Vec<(PathBuf, PathBuf)> = done.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
        let (_, f2) = run(&back);
        assert!(f2.is_empty());
        assert_eq!(std::fs::read(d.join("a.jpg")).unwrap(), b"A");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_rename_overwrites_nothing() {
        let d = std::env::temp_dir().join(format!("vv_ren_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.jpg"), b"A").unwrap();
        std::fs::write(d.join("b.jpg"), b"B").unwrap();
        // a takes the name of b, then b cannot get its own (its folder does not exist)
        let plan = vec![(d.join("a.jpg"), d.join("b.jpg")), (d.join("b.jpg"), d.join("no").join("c.jpg"))];
        let (done, failed) = run(&plan);
        assert_eq!(failed.len(), 1);
        assert_eq!(std::fs::read(d.join("b.jpg")).unwrap(), b"A");
        assert_eq!(std::fs::read(d.join("b (2).jpg")).unwrap(), b"B");
        // Undo brings both back
        let back: Vec<(PathBuf, PathBuf)> = done.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
        assert!(run(&back).1.is_empty());
        assert_eq!(std::fs::read(d.join("a.jpg")).unwrap(), b"A");
        assert_eq!(std::fs::read(d.join("b.jpg")).unwrap(), b"B");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn invalid_names() {
        for n in ["COM5.jpg", "lpt9", "nul.png", "a?.jpg", "a.", ""] {
            assert!(invalid(n), "{}", n);
        }
        assert!(invalid(&"x".repeat(256)));
        for n in ["COM10.jpg", "COM.jpg", "LPT0", "com\u{e9}t.jpg", "a.jpg"] {
            assert!(!invalid(n), "{}", n);
        }
        assert!(!invalid(&"x".repeat(255)));
    }
}
