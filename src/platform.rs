// Operating-system specific bits, kept in one place so a Linux port only has to replace this file.
// Windows: single instance (named pipe), active monitor, dark title bar, recycle bin, Open dialog, local time.
use std::path::{Path, PathBuf};

/// Work area of a monitor in physical pixels and its scale factor.
#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Graphics::Dwm::*;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Pipes::*;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    use windows_sys::Win32::UI::HiDpi::*;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Session number: the same user logged in twice (remote desktop) gets one window per session.
    fn session() -> u32 {
        let mut id = 0u32;
        unsafe { windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(windows_sys::Win32::System::Threading::GetCurrentProcessId(), &mut id) };
        id
    }

    fn pipe_name() -> Vec<u16> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        wide(std::ffi::OsStr::new(&format!("\\\\.\\pipe\\zgphotomanager-{}-{}", user, session())))
    }

    /// True for the first program started in this session. A named mutex decides it, not the pipe: when several
    /// files are opened at once, several programs start at the same moment and none has a pipe yet.
    pub fn claim_first() -> bool {
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let user = std::env::var("USERNAME").unwrap_or_default();
        let name = wide(std::ffi::OsStr::new(&format!("Local\\zgphotomanager-{}", user)));
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            // the handle stays open for the life of the program (that is what keeps the name taken)
            !h.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
        }
    }

    pub fn monitor_of_foreground() -> Option<Monitor> {
        unsafe {
            let fg = GetForegroundWindow();
            let mon = if !fg.is_null() {
                MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
            } else {
                let mut p = POINT { x: 0, y: 0 };
                GetCursorPos(&mut p);
                MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)
            };
            if mon.is_null() {
                return None;
            }
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut mi) == 0 {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let r = mi.rcWork;
            Some(Monitor { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top, scale: dx as f32 / 96.0 })
        }
    }

    /// Sends the path and monitor to an already running instance; true if one took it.
    pub fn send_to_running(path: &Path, mon: Option<Monitor>) -> bool {
        unsafe {
            let name = pipe_name();
            // the first program may still be starting (no pipe yet) or busy with another one: try for a while
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let h = loop {
                let h = CreateFileW(name.as_ptr(), GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
                if h != INVALID_HANDLE_VALUE {
                    break h;
                }
                if std::time::Instant::now() > until {
                    return false;
                }
                if GetLastError() == ERROR_PIPE_BUSY {
                    WaitNamedPipeW(name.as_ptr(), 500);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            };
            let m = mon.map(|m| format!("{} {} {} {} {}", m.x, m.y, m.w, m.h, m.scale)).unwrap_or_default();
            let msg = format!("{}\n{}", m, path.to_string_lossy());
            let data: Vec<u16> = msg.encode_utf16().collect();
            let mut written = 0u32;
            AllowSetForegroundWindow(ASFW_ANY);
            let ok = WriteFile(h, data.as_ptr() as *const u8, (data.len() * 2) as u32, &mut written, std::ptr::null_mut());
            CloseHandle(h);
            ok != 0
        }
    }

    /// Listens for paths sent by later instances.
    pub fn serve(on_open: impl Fn(PathBuf, Option<Monitor>) + Send + 'static) {
        std::thread::spawn(move || unsafe {
            let name = pipe_name();
            // local clients only; the first instance must be ours (nobody else may have made the pipe before us)
            let create = |first: bool| {
                let access = PIPE_ACCESS_INBOUND | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
                CreateNamedPipeW(name.as_ptr(), access, PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 0, 65536, 0, std::ptr::null())
            };
            let mut h = create(true);
            loop {
                if h == INVALID_HANDLE_VALUE {
                    return;
                }
                let ok = ConnectNamedPipe(h, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED;
                // the next instance is there before this one is closed: a program starting meanwhile finds it
                let next = create(false);
                if ok {
                    let mut buf = vec![0u16; 32768];
                    let mut read = 0u32;
                    if ReadFile(h, buf.as_mut_ptr() as *mut u8, (buf.len() * 2) as u32, &mut read, std::ptr::null_mut()) != 0 {
                        let s = String::from_utf16_lossy(&buf[..read as usize / 2]);
                        if let Some((m, p)) = s.split_once('\n') {
                            let v: Vec<f32> = m.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                            let mon = if v.len() == 5 { Some(Monitor { x: v[0] as i32, y: v[1] as i32, w: v[2] as i32, h: v[3] as i32, scale: v[4] }) } else { None };
                            on_open(PathBuf::from(p), mon);
                        }
                    }
                }
                DisconnectNamedPipe(h);
                CloseHandle(h);
                h = next;
            }
        });
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let out = lp as *mut Vec<HWND>;
        if IsWindowVisible(hwnd) != 0 {
            (*out).push(hwnd);
        }
        1
    }

    /// The program window, remembered for work on other threads (the clipboard needs an owner).
    static MAIN_WINDOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn own_windows() -> Vec<HWND> {
        let mut v: Vec<HWND> = Vec::new();
        unsafe {
            EnumThreadWindows(GetCurrentThreadId(), Some(enum_cb), &mut v as *mut _ as LPARAM);
        }
        if let Some(h) = v.first() {
            MAIN_WINDOW.store(*h as usize, std::sync::atomic::Ordering::Relaxed);
        }
        v
    }

    pub fn set_dark_title(dark: bool) {
        for h in own_windows() {
            let v: i32 = dark as i32;
            unsafe {
                DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &v as *const i32 as *const c_void, 4);
            }
        }
    }

    pub fn bring_to_front() {
        for h in own_windows() {
            unsafe {
                SetForegroundWindow(h);
            }
        }
    }

    pub fn move_to_trash(p: &Path) -> bool {
        move_to_trash_many(&[p.to_path_buf()]).len() == 1
    }

    /// Moves files to the Recycle Bin in one shell call; returns the ones that are gone. If the shell would
    /// have to delete something for good instead (file too big for the bin), it asks first (FOF_WANTNUKEWARNING).
    pub fn move_to_trash_many(paths: &[PathBuf]) -> Vec<PathBuf> {
        if paths.is_empty() {
            return Vec::new();
        }
        let mut from: Vec<u16> = Vec::new();
        for p in paths {
            from.extend(wide(p.as_os_str())); // each zero terminated
        }
        from.push(0); // and the list double zero terminated
        unsafe {
            let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
            op.wFunc = FO_DELETE;
            op.pFrom = from.as_ptr();
            op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI) as u16;
            SHFileOperationW(&mut op);
        }
        paths.iter().filter(|p| !p.exists()).cloned().collect()
    }

    /// A path on a local fixed disk: looking at it never goes to the network or waits for a missing drive.
    /// Runs `f` on the whole file mapped into memory: only the parts `f` reads are loaded from the disk
    /// (headers of a picture of hundreds of MB). Local disks only: a read error through a mapping (network
    /// gone, USB pulled) would end the program, so other drives get the first part of the file read normally.
    pub fn with_file_bytes<R>(p: &Path, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        if !is_local_disk(p) {
            return super::read_head(p).map(|d| f(&d));
        }
        map_file(p, f)
    }

    /// The whole file: mapped on local disks (a big picture is not copied into memory), read on other drives.
    pub fn with_whole_file<R>(p: &Path, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        if !is_local_disk(p) {
            return std::fs::read(p).ok().map(|d| f(&d));
        }
        map_file(p, f)
    }

    fn map_file<R>(p: &Path, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        use windows_sys::Win32::System::Memory::*;
        unsafe {
            let w = wide(p.as_os_str());
            let h = CreateFileW(w.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut size: i64 = 0;
            let mut out = None;
            if GetFileSizeEx(h, &mut size) != 0 && size > 0 && size as u64 <= usize::MAX as u64 {
                let m = CreateFileMappingW(h, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
                if !m.is_null() {
                    let v = MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0);
                    if !v.Value.is_null() {
                        let d = std::slice::from_raw_parts(v.Value as *const u8, size as usize);
                        out = Some(f(d));
                        UnmapViewOfFile(v);
                    }
                    CloseHandle(m);
                }
            }
            CloseHandle(h);
            out
        }
    }

    pub fn is_local_disk(p: &Path) -> bool {
        drive_type(p) == 3 // DRIVE_FIXED (a \\server path has no drive type: not local)
    }

    fn drive_type(p: &Path) -> u32 {
        use std::path::{Component, Prefix};
        let mut root = PathBuf::new();
        for c in p.components() {
            match c {
                Component::Prefix(pr) => {
                    if !matches!(pr.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                        return 4; // DRIVE_REMOTE: \\server\share
                    }
                    root.push(c.as_os_str())
                }
                Component::RootDir => root.push(c.as_os_str()),
                _ => break,
            }
        }
        if root.as_os_str().is_empty() {
            return 0;
        }
        let mut w = wide(root.as_os_str());
        if w.len() > 1 && w[w.len() - 2] != b'\\' as u16 {
            w.insert(w.len() - 1, b'\\' as u16);
        }
        unsafe { GetDriveTypeW(w.as_ptr()) }
    }

    /// Whether deleting on this drive goes to a Recycle Bin: only local fixed disks have one (network drives,
    /// most USB sticks and cards delete for good). Asks the drive type only, the drive is not touched.
    pub fn has_recycle_bin(p: &Path) -> bool {
        drive_type(p) == 3 // DRIVE_FIXED
    }

    pub fn open_dialog(dir: Option<&Path>) -> Option<PathBuf> {
        let mut buf = vec![0u16; 32768];
        let pats: Vec<String> = crate::decode::EXTENSIONS.iter().map(|e| format!("*.{}", e)).collect();
        let filter: Vec<u16> = format!("Pictures\0{}\0All files\0*.*\0\0", pats.join(";")).encode_utf16().collect();
        let dirw = dir.map(|d| wide(d.as_os_str()));
        unsafe {
            let mut ofn: OPENFILENAMEW = std::mem::zeroed();
            ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            ofn.hwndOwner = own_windows().first().copied().unwrap_or(std::ptr::null_mut());
            ofn.lpstrFilter = filter.as_ptr();
            ofn.lpstrFile = buf.as_mut_ptr();
            ofn.nMaxFile = buf.len() as u32;
            ofn.lpstrInitialDir = dirw.as_ref().map(|d| d.as_ptr()).unwrap_or(std::ptr::null());
            ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER;
            // the dialog moves the working folder to the chosen file's folder, which then cannot be renamed or a
            // USB drive with it safely removed while the program runs: put it back
            let cwd = std::env::current_dir().ok();
            let ok = GetOpenFileNameW(&mut ofn) != 0;
            if let Some(c) = cwd {
                let _ = std::env::set_current_dir(c);
            }
            if !ok {
                return None;
            }
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])))
    }

    /// The Explorer-style folder picker (IFileOpenDialog with FOS_PICKFOLDERS), which can also make a new folder.
    /// windows-sys has no COM interfaces, so the few methods used are called through the vtable by index.
    pub fn folder_dialog(start: Option<&Path>) -> Option<PathBuf> {
        use windows_sys::core::{GUID, HRESULT};
        use windows_sys::Win32::System::Com::*;
        const IID_IFILEOPENDIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
        const IID_ISHELLITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
        // vtable slot of a COM object
        unsafe fn slot(obj: *mut c_void, i: usize) -> usize {
            unsafe { *(*(obj as *const *const usize)).add(i) }
        }
        unsafe fn release(obj: *mut c_void) {
            let f: extern "system" fn(*mut c_void) -> u32 = unsafe { std::mem::transmute(slot(obj, 2)) };
            f(obj);
        }
        unsafe {
            // winit has already set up COM on this thread for drag and drop; this only balances the count
            let init = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            let mut dlg: *mut c_void = std::ptr::null_mut();
            let mut out = None;
            if CoCreateInstance(&FileOpenDialog, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_IFILEOPENDIALOG, &mut dlg) >= 0 && !dlg.is_null() {
                // IFileDialog: 9 SetOptions, 10 GetOptions, 12 SetFolder, 20 GetResult; IModalWindow: 3 Show
                let get_opts: extern "system" fn(*mut c_void, *mut u32) -> HRESULT = std::mem::transmute(slot(dlg, 10));
                let set_opts: extern "system" fn(*mut c_void, u32) -> HRESULT = std::mem::transmute(slot(dlg, 9));
                let mut o = 0u32;
                get_opts(dlg, &mut o);
                set_opts(dlg, o | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
                if let Some(d) = start.filter(|d| d.is_dir()) {
                    let w = wide(d.as_os_str());
                    let mut item: *mut c_void = std::ptr::null_mut();
                    if SHCreateItemFromParsingName(w.as_ptr(), std::ptr::null_mut(), &IID_ISHELLITEM, &mut item) >= 0 && !item.is_null() {
                        let set_folder: extern "system" fn(*mut c_void, *mut c_void) -> HRESULT = std::mem::transmute(slot(dlg, 12));
                        set_folder(dlg, item);
                        release(item);
                    }
                }
                let show: extern "system" fn(*mut c_void, HWND) -> HRESULT = std::mem::transmute(slot(dlg, 3));
                if show(dlg, own_windows().first().copied().unwrap_or(std::ptr::null_mut())) >= 0 {
                    let get_result: extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT = std::mem::transmute(slot(dlg, 20));
                    let mut item: *mut c_void = std::ptr::null_mut();
                    if get_result(dlg, &mut item) >= 0 && !item.is_null() {
                        // IShellItem: 5 GetDisplayName
                        let name: extern "system" fn(*mut c_void, i32, *mut *mut u16) -> HRESULT = std::mem::transmute(slot(item, 5));
                        let mut s: *mut u16 = std::ptr::null_mut();
                        if name(item, SIGDN_FILESYSPATH, &mut s) >= 0 && !s.is_null() {
                            let n = (0..).take_while(|&i| *s.add(i) != 0).count();
                            out = Some(PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(s, n))));
                            CoTaskMemFree(s as *const c_void);
                        }
                        release(item);
                    }
                }
                release(dlg);
            }
            if init >= 0 {
                CoUninitialize();
            }
            out
        }
    }

    /// Local time of a file time as (year, month, day, hour, minute, second).
    pub fn local_time(t: std::time::SystemTime) -> Option<(u32, u32, u32, u32, u32, u32)> {
        let d = t.duration_since(std::time::UNIX_EPOCH).ok()?;
        let ft100 = (d.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
        let ft = FILETIME { dwLowDateTime: ft100 as u32, dwHighDateTime: (ft100 >> 32) as u32 };
        unsafe {
            // convert with the daylight saving rule of that date (as Explorer does), not today's offset
            let mut utc: SYSTEMTIME = std::mem::zeroed();
            if FileTimeToSystemTime(&ft, &mut utc) == 0 {
                return None;
            }
            let mut st: SYSTEMTIME = std::mem::zeroed();
            if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut st) == 0 {
                return None;
            }
            Some((st.wYear as u32, st.wMonth as u32, st.wDay as u32, st.wHour as u32, st.wMinute as u32, st.wSecond as u32))
        }
    }
    fn set_clip(items: &[(u32, Vec<u8>)]) -> bool {
        use windows_sys::Win32::System::DataExchange::*;
        use windows_sys::Win32::System::Memory::*;
        let owner = MAIN_WINDOW.load(std::sync::atomic::Ordering::Relaxed) as HWND;
        unsafe {
            // another program may be holding the clipboard for a moment
            let mut tries = 0;
            while OpenClipboard(owner) == 0 {
                tries += 1;
                if tries == 10 {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            EmptyClipboard();
            let mut placed = 0;
            for (fmt, data) in items {
                let h = GlobalAlloc(GMEM_MOVEABLE, data.len());
                if h.is_null() {
                    continue;
                }
                let p = GlobalLock(h) as *mut u8;
                if p.is_null() {
                    GlobalFree(h);
                    continue;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                GlobalUnlock(h);
                // on success the clipboard owns the memory; otherwise it is still ours to free
                if SetClipboardData(*fmt, h as _).is_null() {
                    GlobalFree(h);
                } else {
                    placed += 1;
                }
            }
            CloseClipboard();
            placed > 0
        }
    }

    pub fn copy_text(s: &str) -> bool {
        let w: Vec<u8> = s.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
        set_clip(&[(13, w)]) // CF_UNICODETEXT
    }

    /// Physical memory free for use now, in bytes.
    pub fn free_memory() -> Option<u64> {
        use windows_sys::Win32::System::SystemInformation::*;
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut m) != 0).then_some(m.ullAvailPhys)
        }
    }

    /// Text on the system clipboard, if there is any.
    pub fn paste_text() -> Option<String> {
        use windows_sys::Win32::System::DataExchange::*;
        use windows_sys::Win32::System::Memory::*;
        let owner = MAIN_WINDOW.load(std::sync::atomic::Ordering::Relaxed) as HWND;
        unsafe {
            let mut tries = 0;
            while OpenClipboard(owner) == 0 {
                tries += 1;
                if tries == 10 {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let mut out = None;
            let h = GetClipboardData(13); // CF_UNICODETEXT
            if !h.is_null() {
                let p = GlobalLock(h as _) as *const u16;
                if !p.is_null() {
                    let max = GlobalSize(h as _) / 2;
                    let n = (0..max).take_while(|&i| *p.add(i) != 0).count();
                    out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                    GlobalUnlock(h as _);
                }
            }
            CloseClipboard();
            out
        }
    }

    pub fn copy_files(paths: &[PathBuf]) -> bool {
        // DROPFILES header (20 bytes) + double-zero terminated UTF-16 list
        let mut d: Vec<u8> = Vec::new();
        d.extend_from_slice(&20u32.to_le_bytes());
        d.extend_from_slice(&[0u8; 12]);
        d.extend_from_slice(&1u32.to_le_bytes()); // fWide
        for p in paths {
            for c in wide(p.as_os_str()) {
                d.extend_from_slice(&c.to_le_bytes());
            }
        }
        d.extend_from_slice(&[0, 0]);
        set_clip(&[(15, d)]) // CF_HDROP
    }

    pub fn copy_image(img: &crate::decode::Image) -> bool {
        use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
        let (w, h) = (img.w as usize, img.h as usize);
        // CF_DIB: BITMAPINFOHEADER + bottom-up BGRA
        let mut dib: Vec<u8> = Vec::with_capacity(40 + w * h * 4);
        for v in [40u32, w as u32, h as u32] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        for v in [0u32, (w * h * 4) as u32, 2835, 2835, 0, 0] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        for y in (0..h).rev() {
            for p in img.rgba[y * w * 4..(y + 1) * w * 4].chunks_exact(4) {
                dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        let png_fmt = unsafe { RegisterClipboardFormatW(wide(std::ffi::OsStr::new("PNG")).as_ptr()) };
        let png = crate::decode::png::encode_stored(img);
        set_clip(&[(8, dib), (png_fmt, png)]) // CF_DIB + PNG (keeps transparency)
    }

    /// An event handle shared by the watch and its thread (closed when both are done with it).
    struct Ev(usize);
    impl Drop for Ev {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0 as HANDLE) };
        }
    }

    /// Watching a folder: the system wakes our thread when files appear, disappear or change; nothing runs
    /// in between. Dropping it stops the thread.
    pub struct Watch {
        stop: std::sync::Arc<Ev>,
    }
    impl Drop for Watch {
        fn drop(&mut self) {
            unsafe { windows_sys::Win32::System::Threading::SetEvent(self.stop.0 as HANDLE) };
        }
    }

    pub fn watch_dir(dir: &Path, on_change: impl Fn() + Send + 'static) -> Option<Watch> {
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects, INFINITE};
        unsafe {
            let flags = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
            let h = FindFirstChangeNotificationW(wide(dir.as_os_str()).as_ptr(), 0, flags);
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let ev = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            if ev.is_null() {
                FindCloseChangeNotification(h);
                return None;
            }
            let stop = std::sync::Arc::new(Ev(ev as usize));
            let s2 = stop.clone();
            let hv = h as usize;
            std::thread::spawn(move || {
                let handles = [hv as HANDLE, s2.0 as HANDLE];
                loop {
                    let r = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
                    if r != WAIT_OBJECT_0 {
                        break; // stopped (or an error)
                    }
                    on_change();
                    if FindNextChangeNotification(hv as HANDLE) == 0 {
                        break;
                    }
                }
                FindCloseChangeNotification(hv as HANDLE);
            });
            Some(Watch { stop })
        }
    }

    pub fn show_in_folder(p: &Path) {
        use std::os::windows::process::CommandExt;
        // full path: Rust would look for "explorer.exe" in the program's own folder first
        let exe = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("explorer.exe");
        let _ = std::process::Command::new(exe).raw_arg(format!("/select,\"{}\"", p.display())).spawn();
    }
}

/// The first 16 MB of a file (headers; where a memory mapping is not used).
pub fn read_head(p: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut d = Vec::new();
    std::fs::File::open(p).ok()?.take(16 << 20).read_to_end(&mut d).ok()?;
    Some(d)
}

#[cfg(windows)]
pub use win::{claim_first, with_file_bytes, with_whole_file, has_recycle_bin, is_local_disk, move_to_trash_many, watch_dir, Watch, bring_to_front, copy_files, copy_image, copy_text, paste_text, free_memory, local_time, monitor_of_foreground, move_to_trash, open_dialog, folder_dialog, send_to_running, serve, set_dark_title, show_in_folder};

// ---- other systems (Linux port): simple fallbacks ----
#[cfg(not(windows))]
pub struct Watch;
#[cfg(not(windows))]
pub fn watch_dir(_dir: &Path, _on_change: impl Fn() + Send + 'static) -> Option<Watch> {
    // a Linux port would use inotify
    None
}
#[cfg(not(windows))]
pub fn monitor_of_foreground() -> Option<Monitor> {
    None
}
#[cfg(not(windows))]
pub fn claim_first() -> bool {
    true
}
#[cfg(not(windows))]
pub fn send_to_running(_p: &Path, _m: Option<Monitor>) -> bool {
    false
}
#[cfg(not(windows))]
pub fn serve(_f: impl Fn(PathBuf, Option<Monitor>) + Send + 'static) {}
#[cfg(not(windows))]
pub fn set_dark_title(_dark: bool) {}
#[cfg(not(windows))]
pub fn bring_to_front() {}
#[cfg(not(windows))]
pub fn move_to_trash(_p: &Path) -> bool {
    false
}
#[cfg(not(windows))]
pub fn move_to_trash_many(_p: &[PathBuf]) -> Vec<PathBuf> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn has_recycle_bin(_p: &Path) -> bool {
    false // move_to_trash does nothing here yet, so deleting has to ask
}
#[cfg(not(windows))]
pub fn with_file_bytes<R>(p: &Path, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    read_head(p).map(|d| f(&d))
}
#[cfg(not(windows))]
pub fn with_whole_file<R>(p: &Path, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    std::fs::read(p).ok().map(|d| f(&d))
}
#[cfg(not(windows))]
pub fn is_local_disk(p: &Path) -> bool {
    // a Linux port would look at the mount type; network mounts usually live under these
    !["/mnt/", "/media/", "/run/media/", "/net/"].iter().any(|m| p.to_string_lossy().starts_with(m))
}
#[cfg(not(windows))]
pub fn open_dialog(_dir: Option<&Path>) -> Option<PathBuf> {
    None
}
#[cfg(not(windows))]
pub fn free_memory() -> Option<u64> {
    let m = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = m.lines().find(|l| l.starts_with("MemAvailable:"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}
#[cfg(not(windows))]
pub fn folder_dialog(_start: Option<&Path>) -> Option<PathBuf> {
    None
}
#[cfg(not(windows))]
pub fn local_time(t: std::time::SystemTime) -> Option<(u32, u32, u32, u32, u32, u32)> {
    // UTC (a Linux port would use the system time zone)
    let s = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    let (days, rem) = (s.div_euclid(86400), s.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    Some((y as u32, m as u32, d as u32, (rem / 3600) as u32, (rem / 60 % 60) as u32, (rem % 60) as u32))
}
#[cfg(not(windows))]
pub fn copy_text(_s: &str) -> bool {
    false
}
#[cfg(not(windows))]
pub fn copy_files(_p: &[PathBuf]) -> bool {
    false
}
#[cfg(not(windows))]
pub fn copy_image(_i: &crate::decode::Image) -> bool {
    false
}
#[cfg(not(windows))]
pub fn show_in_folder(p: &Path) {
    if let Some(d) = p.parent() {
        let _ = std::process::Command::new("xdg-open").arg(d).spawn();
    }
}

/// Places for the folder tree: (label, path).
pub fn places() -> Vec<(String, PathBuf)> {
    let mut v = Vec::new();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if let Some(h) = &home {
        for (label, sub) in [("Desktop", "Desktop"), ("Pictures", "Pictures"), ("Downloads", "Downloads"), ("Documents", "Documents")] {
            let p = h.join(sub);
            if p.is_dir() {
                v.push((label.to_string(), p));
            }
        }
    }
    if cfg!(windows) {
        // the drive letters in use, without touching the drives (a disconnected network drive or an empty card
        // reader would make the program wait)
        let mask = logical_drives();
        for c in b'C'..=b'Z' {
            if mask & (1 << (c - b'A')) != 0 {
                v.push((format!("{}:", c as char), PathBuf::from(format!("{}:\\", c as char))));
            }
        }
    } else {
        v.push(("/".into(), PathBuf::from("/")));
    }
    v
}

#[cfg(windows)]
fn logical_drives() -> u32 {
    unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() }
}
#[cfg(not(windows))]
fn logical_drives() -> u32 {
    0
}

/// Text in the system ANSI code page (Windows-1250 on Czech Windows) to a String.
#[cfg(windows)]
pub fn from_ansi(b: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    if b.is_empty() {
        return String::new();
    }
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, 0, b.as_ptr(), b.len() as i32, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::from_utf8_lossy(b).into_owned();
        }
        let mut w = vec![0u16; n as usize];
        MultiByteToWideChar(CP_ACP, 0, b.as_ptr(), b.len() as i32, w.as_mut_ptr(), n);
        String::from_utf16_lossy(&w)
    }
}

#[cfg(not(windows))]
pub fn from_ansi(b: &[u8]) -> String {
    // Windows-1252 is close enough off Windows: bytes 0x80–0xFF taken as Latin-1
    b.iter().map(|&c| c as char).collect()
}

/// Text fields and the system clipboard. eframe is built without its clipboard crates (no extra crates), so it
/// only keeps an internal clipboard: copied text would not leave the program and Ctrl+V would paste nothing.
/// This plugin sends copied text to the system clipboard and fills each paste with the system clipboard's text.
/// egui only reports a paste while its internal clipboard is not empty, so a marker is put there at the start.
#[cfg(windows)]
#[derive(Default)]
pub struct ClipPlugin {
    primed: bool,
}
#[cfg(windows)]
const CLIP_MARK: &str = "\u{1}";
#[cfg(windows)]
impl eframe::egui::Plugin for ClipPlugin {
    fn debug_name(&self) -> &'static str {
        "clipboard"
    }
    fn input_hook(&mut self, _ctx: &eframe::egui::Context, input: &mut eframe::egui::RawInput) {
        use eframe::egui::Event;
        if !input.events.iter().any(|e| matches!(e, Event::Paste(_))) {
            return;
        }
        let text = paste_text().map(|t| t.replace("\r\n", "\n")).filter(|t| !t.is_empty());
        input.events.retain_mut(|e| match e {
            Event::Paste(s) => match &text {
                Some(t) => {
                    *s = t.clone();
                    true
                }
                None => false,
            },
            _ => true,
        });
    }
    fn output_hook(&mut self, _ctx: &eframe::egui::Context, out: &mut eframe::egui::FullOutput) {
        use eframe::egui::OutputCommand;
        for c in &out.platform_output.commands {
            if let OutputCommand::CopyText(t) = c {
                if t != CLIP_MARK {
                    copy_text(t);
                }
            }
        }
        if !self.primed {
            self.primed = true;
            out.platform_output.commands.push(OutputCommand::CopyText(CLIP_MARK.to_string()));
        }
    }
}
