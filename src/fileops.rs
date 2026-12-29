// Moving and copying files and folders dropped on a folder, with the rules of the Windows Explorer:
// on the same drive they are moved, to another drive copied; Shift always moves, Ctrl always copies.
// The work runs on a worker thread; the last operation can be undone.
use std::path::{Path, PathBuf};

/// What to do with a file that already exists in the target folder.
#[derive(Clone, Copy, PartialEq)]
pub enum Existing {
    Replace,
    Skip,
    KeepBoth,
}

/// One planned step: from, to, move (false = copy).
#[derive(Clone)]
pub struct Step {
    pub from: PathBuf,
    pub to: PathBuf,
    pub mv: bool,
}

pub struct Plan {
    pub steps: Vec<Step>,
    /// steps whose target exists already
    pub existing: usize,
    pub dest: PathBuf,
}

/// The root a path lives on: the drive letter or the \\server\share (Windows), the device (elsewhere).
fn volume(p: &Path) -> String {
    #[cfg(windows)]
    {
        use std::path::Component;
        match p.components().next() {
            Some(Component::Prefix(pr)) => pr.as_os_str().to_string_lossy().to_lowercase(),
            _ => String::new(),
        }
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let mut q = Some(p);
        while let Some(x) = q {
            if let Ok(m) = std::fs::metadata(x) {
                return m.dev().to_string();
            }
            q = x.parent();
        }
        String::new()
    }
}

/// `force_move` / `force_copy`: Shift / Ctrl held when the files were let go.
pub fn plan(paths: &[PathBuf], dest: &Path, force_move: bool, force_copy: bool) -> Result<Plan, String> {
    let dvol = volume(dest);
    let mut steps = Vec::new();
    for p in paths {
        if p.parent() == Some(dest) && !force_copy {
            continue; // already there
        }
        if dest == p || dest.starts_with(p) {
            return Err("A folder cannot be moved into itself".into());
        }
        let Some(name) = p.file_name() else { continue };
        let mv = if force_copy {
            false
        } else if force_move {
            true
        } else {
            volume(p) == dvol
        };
        steps.push(Step { from: p.clone(), to: dest.join(name), mv });
    }
    let existing = steps.iter().filter(|s| s.to.exists() && !same_place(&s.from, &s.to)).count();
    Ok(Plan { steps, existing, dest: dest.to_path_buf() })
}

/// "name (2).ext", "name (3).ext"… the first that does not exist.
pub fn free_name(p: &Path) -> PathBuf {
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    (2..).map(|n| dir.join(format!("{} ({}){}", stem, n, ext))).find(|q| !q.exists()).unwrap()
}

pub fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_all(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to)?;
        // the copy keeps the time of the original (Windows does this itself)
        if let Ok(t) = std::fs::metadata(from).and_then(|m| m.modified()) {
            if let Ok(f) = std::fs::File::options().write(true).open(to) {
                let _ = f.set_modified(t);
            }
        }
        Ok(())
    }
}

fn remove_all(p: &Path) -> std::io::Result<()> {
    if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }
}

/// Takes a file or folder away: into the Recycle Bin, or for good on a drive that has none. False when it is still
/// there. When the bin does not take it (too big and the user said No to Windows, a file in use), it stays.
pub fn discard(p: &Path) -> bool {
    discard_with(p, crate::platform::has_recycle_bin(p), crate::platform::move_to_trash)
}

fn discard_with(p: &Path, has_bin: bool, trash: impl Fn(&Path) -> bool) -> bool {
    if has_bin { trash(p) } else { remove_all(p).is_ok() }
}

/// Whether both paths name the same file (the same folder can be written in several ways, and names do not
/// differ in case on Windows).
fn same_place(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let name = |p: &Path| p.file_name().map(|n| if cfg!(windows) { n.to_string_lossy().to_lowercase() } else { n.to_string_lossy().to_string() });
    let dir = |p: &Path| p.parent().and_then(|d| std::fs::canonicalize(d).ok());
    name(a) == name(b) && dir(a).is_some() && dir(a) == dir(b)
}

/// One move or copy; a move to another drive is a copy and then removing the original.
fn transfer(from: &Path, to: &Path, mv: bool) -> std::io::Result<()> {
    if mv && std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_all(from, to)?;
    if mv {
        remove_all(from)?;
    }
    Ok(())
}

/// What was done, so it can be undone.
#[derive(Clone)]
pub enum Done {
    Moved { from: PathBuf, to: PathBuf },
    Copied { to: PathBuf },
}

pub struct Outcome {
    pub done: Vec<Done>,
    pub failed: Vec<(PathBuf, String)>,
    pub skipped: usize,
    pub moved: bool,
    pub dest: PathBuf,
    pub undo: bool,
}

impl Outcome {
    pub fn message(&self) -> String {
        let n = self.done.len();
        let what = if n == 1 { "1 item".to_string() } else { format!("{} items", n) };
        let mut m = if self.undo {
            format!("Undone: {}", what)
        } else {
            let to = self.dest.file_name().map(|d| d.to_string_lossy().to_string()).unwrap_or_else(|| self.dest.to_string_lossy().to_string());
            format!("{} {} to {}", if self.moved { "Moved" } else { "Copied" }, what, to)
        };
        if self.skipped > 0 {
            m += &format!(", {} skipped", self.skipped);
        }
        if !self.failed.is_empty() {
            m += &format!(", {} failed ({})", self.failed.len(), self.failed[0].1);
        }
        m
    }
}

/// Runs the plan. Replaced files go to the Recycle Bin first (nothing is overwritten for good).
pub fn run(plan: Plan, existing: Existing) -> Outcome {
    let moved = plan.steps.iter().any(|s| s.mv);
    let mut out = Outcome { done: Vec::new(), failed: Vec::new(), skipped: 0, moved, dest: plan.dest.clone(), undo: false };
    for s in plan.steps {
        let mut to = s.to.clone();
        if to.exists() && same_place(&s.from, &to) {
            // a copy next to the original gets a number, whatever was chosen for the others; a move has nothing to do
            if s.mv {
                out.skipped += 1;
                continue;
            }
            to = free_name(&to);
        } else if to.exists() {
            match existing {
                Existing::Skip => {
                    out.skipped += 1;
                    continue;
                }
                Existing::KeepBoth => to = free_name(&to),
                Existing::Replace => {
                    if !discard(&to) {
                        out.failed.push((s.from.clone(), "cannot replace".into()));
                        continue;
                    }
                }
            }
        }
        match transfer(&s.from, &to, s.mv) {
            Ok(()) => out.done.push(if s.mv { Done::Moved { from: s.from, to } } else { Done::Copied { to } }),
            Err(e) => out.failed.push((s.from, e.kind().to_string())),
        }
    }
    out
}

/// Undoes what `run` did: moved items go back, copies go to the Recycle Bin (removed where the drive has none).
pub fn undo(done: Vec<Done>) -> Outcome {
    let mut out = Outcome { done: Vec::new(), failed: Vec::new(), skipped: 0, moved: true, dest: PathBuf::new(), undo: true };
    for d in done.into_iter().rev() {
        match &d {
            Done::Moved { from, to } => {
                if from.exists() {
                    out.failed.push((from.clone(), "the original place is taken".into()));
                } else if let Err(e) = transfer(to, from, true) {
                    out.failed.push((to.clone(), e.kind().to_string()));
                } else {
                    out.done.push(d.clone());
                }
            }
            Done::Copied { to } => {
                if discard(to) {
                    out.done.push(d.clone());
                } else {
                    out.failed.push((to.clone(), "cannot remove the copy".into()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_copy_undo() {
        let base = std::env::temp_dir().join(format!("vv_fileops_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.png"), b"1").unwrap();
        std::fs::write(a.join("sub").join("y.png"), b"2").unwrap();
        std::fs::write(b.join("x.png"), b"old").unwrap();
        // same drive: moved; the existing x.png kept as "x (2).png"
        let p = plan(&[a.join("x.png"), a.join("sub")], &b, false, false).unwrap();
        assert_eq!(p.existing, 1);
        assert!(p.steps.iter().all(|s| s.mv));
        let o = run(p, Existing::KeepBoth);
        assert!(o.failed.is_empty(), "{}", o.message());
        assert_eq!(std::fs::read(b.join("x (2).png")).unwrap(), b"1");
        assert_eq!(std::fs::read(b.join("sub").join("y.png")).unwrap(), b"2");
        assert!(!a.join("x.png").exists());
        // undo puts them back
        let u = undo(o.done);
        assert!(u.failed.is_empty(), "{}", u.message());
        assert!(a.join("x.png").exists() && a.join("sub").join("y.png").exists());
        assert_eq!(std::fs::read(b.join("x.png")).unwrap(), b"old");
        // Ctrl: copy; into itself refused; already there: nothing to do
        let c = run(plan(&[a.join("x.png")], &b, false, true).unwrap(), Existing::Skip);
        assert_eq!(c.skipped, 1);
        assert!(plan(&[a.clone()], &a.join("sub"), false, false).is_err());
        assert!(plan(&[a.join("x.png")], &a, false, false).unwrap().steps.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_into_the_same_folder() {
        let d = std::env::temp_dir().join(format!("vv_same_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("x.png"), b"1").unwrap();
        // the same folder written another way
        for dest in [d.clone(), d.join("sub").join("..")] {
            for (k, ex) in [Existing::Replace, Existing::Skip, Existing::KeepBoth].into_iter().enumerate() {
                let p = plan(&[d.join("x.png")], &dest, false, true).unwrap();
                assert_eq!(p.existing, 0); // nothing to ask
                let o = run(p, ex);
                assert_eq!((o.done.len(), o.failed.len()), (1, 0), "{}", o.message());
                assert_eq!(std::fs::read(d.join("x.png")).unwrap(), b"1");
                assert!(d.join(format!("x ({}).png", k + 2)).exists());
            }
            for k in 2..5 {
                std::fs::remove_file(d.join(format!("x ({}).png", k))).unwrap();
            }
            let o = run(plan(&[d.join("x.png")], &dest, true, false).unwrap(), Existing::Replace);
            assert!(o.done.is_empty() && o.failed.is_empty());
            assert_eq!(std::fs::read(d.join("x.png")).unwrap(), b"1");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nothing_deleted_when_the_bin_refuses() {
        let f = std::env::temp_dir().join(format!("vv_bin_{}.png", std::process::id()));
        std::fs::write(&f, b"1").unwrap();
        assert!(!discard_with(&f, true, |_| false));
        assert!(f.exists());
        assert!(discard_with(&f, false, |_| unreachable!()));
        assert!(!f.exists());
    }
}
