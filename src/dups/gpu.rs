// The GPU part of the analysis (OpenCL, as in Pixel Sorter AI): the processor decodes a JPEG's Huffman data, the
// GPU reconstructs the pixels (IDCT, chroma, grey, orientation) and adds up what the analysis needs. Nothing is
// linked: OpenCL comes with the graphics driver and is looked for when the GPU is first used. The first pictures
// are also computed by the processor; any difference switches the GPU off.
use super::analyze::{Sums, HASH_COLS, HASH_ROWS};
use crate::decode::jpeg::Coefs;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

type H = *mut c_void;

/// The OpenCL functions used.
#[allow(clippy::type_complexity)]
struct Cl {
    get_platform_ids: unsafe extern "system" fn(u32, *mut H, *mut u32) -> i32,
    get_device_ids: unsafe extern "system" fn(H, u64, u32, *mut H, *mut u32) -> i32,
    get_device_info: unsafe extern "system" fn(H, u32, usize, *mut c_void, *mut usize) -> i32,
    create_context: unsafe extern "system" fn(*const isize, u32, *const H, H, H, *mut i32) -> H,
    create_queue: unsafe extern "system" fn(H, H, u64, *mut i32) -> H,
    create_program: unsafe extern "system" fn(H, u32, *const *const u8, *const usize, *mut i32) -> H,
    build_program: unsafe extern "system" fn(H, u32, *const H, *const u8, H, H) -> i32,
    program_build_info: unsafe extern "system" fn(H, H, u32, usize, *mut c_void, *mut usize) -> i32,
    create_kernel: unsafe extern "system" fn(H, *const u8, *mut i32) -> H,
    set_kernel_arg: unsafe extern "system" fn(H, u32, usize, *const c_void) -> i32,
    create_buffer: unsafe extern "system" fn(H, u64, usize, *mut c_void, *mut i32) -> H,
    write_buffer: unsafe extern "system" fn(H, H, u32, usize, usize, *const c_void, u32, *const H, *mut H) -> i32,
    read_buffer: unsafe extern "system" fn(H, H, u32, usize, usize, *mut c_void, u32, *const H, *mut H) -> i32,
    nd_range: unsafe extern "system" fn(H, H, u32, *const usize, *const usize, *const usize, u32, *const H, *mut H) -> i32,
    finish: unsafe extern "system" fn(H) -> i32,
    release_mem: unsafe extern "system" fn(H) -> i32,
}

#[cfg(windows)]
fn open_lib() -> Option<Box<dyn Fn(&str) -> *const c_void>> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let name: Vec<u16> = "OpenCL.dll\0".encode_utf16().collect();
    let lib = unsafe { LoadLibraryW(name.as_ptr()) };
    if lib.is_null() {
        return None;
    }
    let lib = lib as usize;
    Some(Box::new(move |f: &str| {
        let n = format!("{}\0", f);
        unsafe { GetProcAddress(lib as _, n.as_ptr()).map(|p| p as *const c_void).unwrap_or(std::ptr::null()) }
    }))
}

#[cfg(not(windows))]
fn open_lib() -> Option<Box<dyn Fn(&str) -> *const c_void>> {
    unsafe extern "C" {
        fn dlopen(file: *const u8, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const u8) -> *const c_void;
    }
    let lib = ["libOpenCL.so.1\0", "libOpenCL.so\0"].iter().map(|n| unsafe { dlopen(n.as_ptr(), 2) }).find(|h| !h.is_null())?;
    let lib = lib as usize;
    Some(Box::new(move |f: &str| {
        let n = format!("{}\0", f);
        unsafe { dlsym(lib as *mut c_void, n.as_ptr()) }
    }))
}

fn load() -> Option<Cl> {
    let sym = open_lib()?;
    macro_rules! f {
        ($n:expr) => {{
            let p = sym($n);
            if p.is_null() {
                return None;
            }
            unsafe { std::mem::transmute::<*const c_void, _>(p) }
        }};
    }
    Some(Cl {
        get_platform_ids: f!("clGetPlatformIDs"),
        get_device_ids: f!("clGetDeviceIDs"),
        get_device_info: f!("clGetDeviceInfo"),
        create_context: f!("clCreateContext"),
        create_queue: f!("clCreateCommandQueue"),
        create_program: f!("clCreateProgramWithSource"),
        build_program: f!("clBuildProgram"),
        program_build_info: f!("clGetProgramBuildInfo"),
        create_kernel: f!("clCreateKernel"),
        set_kernel_arg: f!("clSetKernelArg"),
        create_buffer: f!("clCreateBuffer"),
        write_buffer: f!("clEnqueueWriteBuffer"),
        read_buffer: f!("clEnqueueReadBuffer"),
        nd_range: f!("clEnqueueNDRangeKernel"),
        finish: f!("clFinish"),
        release_mem: f!("clReleaseMemObject"),
    })
}

const SOURCE: &str = include_str!("kernels.cl");
const READ_ONLY: u64 = 4;
const READ_WRITE: u64 = 1;
/// independent lanes (own queue, kernels and buffers): several pictures can be on the GPU at once
const LANES: usize = 4;

/// One lane's queue, kernels and the buffers kept between pictures.
struct Lane {
    queue: H,
    k_idct: H,
    k_idct8: H,
    k_color: H,
    k_hstat: H,
    k_hcells: H,
    k_hstats: H,
    k_vstat: H,
    buf: [H; 20],
    cap: [usize; 20],
}

pub struct Gpu {
    cl: Cl,
    ctx: H,
    max_alloc: usize,
    global_mem: usize,
    lanes: Vec<Mutex<Lane>>,
    next: AtomicUsize,
    disabled: AtomicBool,
    checked: AtomicUsize,
    failures: AtomicUsize,
    pub name: String,
    pub problem: Mutex<String>,
}

// the OpenCL objects may be used from any thread (a lane by one thread at a time)
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}
unsafe impl Send for Lane {}

fn err(e: i32, what: &str) -> Result<(), String> {
    if e != 0 { Err(format!("{} failed (OpenCL error {})", what, e)) } else { Ok(()) }
}

impl Gpu {
    /// The GPU with the most compute units; Err says why there is none.
    pub fn new() -> Result<Gpu, String> {
        let cl = load().ok_or("OpenCL is not installed")?;
        unsafe {
            let mut np = 0u32;
            if (cl.get_platform_ids)(0, std::ptr::null_mut(), &mut np) != 0 || np == 0 {
                return Err("no OpenCL platform".into());
            }
            let mut plats = vec![std::ptr::null_mut(); np as usize];
            (cl.get_platform_ids)(np, plats.as_mut_ptr(), &mut np);
            // VV_CL_ANY=1: any device (for testing on machines without a GPU)
            let kind: u64 = if std::env::var("VV_CL_ANY").as_deref() == Ok("1") { 0xFFFF_FFFF } else { 4 };
            let (mut best, mut best_cu) = (std::ptr::null_mut(), -1i64);
            for &pl in &plats {
                let mut nd = 0u32;
                if (cl.get_device_ids)(pl, kind, 0, std::ptr::null_mut(), &mut nd) != 0 || nd == 0 {
                    continue;
                }
                let mut devs = vec![std::ptr::null_mut(); nd as usize];
                (cl.get_device_ids)(pl, kind, nd, devs.as_mut_ptr(), &mut nd);
                for d in devs {
                    let mut cu = 0u32;
                    (cl.get_device_info)(d, 0x1002, 4, &mut cu as *mut u32 as *mut c_void, std::ptr::null_mut()); // CL_DEVICE_MAX_COMPUTE_UNITS
                    if cu as i64 > best_cu {
                        best_cu = cu as i64;
                        best = d;
                    }
                }
            }
            if best.is_null() {
                return Err("no GPU found".into());
            }
            let dev = best;
            let mut name = [0u8; 256];
            (cl.get_device_info)(dev, 0x102B, 256, name.as_mut_ptr() as *mut c_void, std::ptr::null_mut()); // CL_DEVICE_NAME
            let name = String::from_utf8_lossy(&name[..name.iter().position(|&b| b == 0).unwrap_or(0)]).trim().to_string();
            let (mut max_alloc, mut global_mem) = (0u64, 0u64);
            (cl.get_device_info)(dev, 0x1010, 8, &mut max_alloc as *mut u64 as *mut c_void, std::ptr::null_mut());
            (cl.get_device_info)(dev, 0x101F, 8, &mut global_mem as *mut u64 as *mut c_void, std::ptr::null_mut());
            let mut e = 0i32;
            let ctx = (cl.create_context)(std::ptr::null(), 1, &dev, std::ptr::null_mut(), std::ptr::null_mut(), &mut e);
            err(e, "context")?;
            let (src, len) = (SOURCE.as_ptr(), SOURCE.len());
            let prog = (cl.create_program)(ctx, 1, &src, &len, &mut e);
            err(e, "program")?;
            let opts = format!("-DHC={} -DHR={}\0", HASH_COLS, HASH_ROWS);
            if (cl.build_program)(prog, 1, &dev, opts.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                let mut log = vec![0u8; 8192];
                (cl.program_build_info)(prog, dev, 0x1183, 8192, log.as_mut_ptr() as *mut c_void, std::ptr::null_mut());
                let n = log.iter().position(|&b| b == 0).unwrap_or(0);
                return Err(format!("kernel build failed: {}", String::from_utf8_lossy(&log[..n]).replace('\n', " ")));
            }
            let mut lanes = Vec::new();
            for _ in 0..LANES {
                let queue = (cl.create_queue)(ctx, dev, 0, &mut e);
                err(e, "queue")?;
                let k = |n: &str| -> Result<H, String> {
                    let n = format!("{}\0", n);
                    let mut e = 0;
                    let k = (cl.create_kernel)(prog, n.as_ptr(), &mut e);
                    err(e, "kernel").map(|_| k)
                };
                lanes.push(Mutex::new(Lane {
                    queue,
                    k_idct: k("idct")?,
                    k_idct8: k("idct8")?,
                    k_color: k("color")?,
                    k_hstat: k("hstat")?,
                    k_hcells: k("hred_cells")?,
                    k_hstats: k("hred_stats")?,
                    k_vstat: k("vstat")?,
                    buf: [std::ptr::null_mut(); 20],
                    cap: [0; 20],
                }));
            }
            Ok(Gpu {
                cl,
                ctx,
                max_alloc: max_alloc as usize,
                global_mem: global_mem as usize,
                lanes,
                next: AtomicUsize::new(0),
                disabled: AtomicBool::new(false),
                checked: AtomicUsize::new(0),
                failures: AtomicUsize::new(0),
                name,
                problem: Mutex::new(String::new()),
            })
        }
    }

    pub fn active(&self) -> bool {
        !self.disabled.load(Ordering::Relaxed)
    }

    fn disable(&self, why: String) {
        self.disabled.store(true, Ordering::Relaxed);
        *self.problem.lock().unwrap() = why;
    }

    /// A device buffer of at least `bytes` that stays between pictures of this lane.
    unsafe fn slot(&self, l: &mut Lane, i: usize, bytes: usize, flags: u64) -> Result<H, String> {
        unsafe {
            if !l.buf[i].is_null() && l.cap[i] >= bytes {
                return Ok(l.buf[i]);
            }
            if !l.buf[i].is_null() {
                (self.cl.release_mem)(l.buf[i]);
                l.buf[i] = std::ptr::null_mut();
                l.cap[i] = 0;
            }
            let mut cap = 4096usize.max((bytes + bytes / 8 + 65535) & !65535);
            if cap > self.max_alloc {
                cap = bytes.max(self.max_alloc);
            }
            let mut e = 0;
            let b = (self.cl.create_buffer)(self.ctx, flags, cap.max(4), std::ptr::null_mut(), &mut e);
            err(e, "buffer")?;
            l.buf[i] = b;
            l.cap[i] = cap;
            Ok(b)
        }
    }

    unsafe fn write<T>(&self, l: &Lane, b: H, data: &[T]) -> Result<(), String> {
        unsafe { err((self.cl.write_buffer)(l.queue, b, 1, 0, std::mem::size_of_val(data), data.as_ptr() as *const c_void, 0, std::ptr::null(), std::ptr::null_mut()), "upload") }
    }

    unsafe fn read<T>(&self, l: &Lane, b: H, data: &mut [T]) -> Result<(), String> {
        unsafe { err((self.cl.read_buffer)(l.queue, b, 1, 0, std::mem::size_of_val(data), data.as_mut_ptr() as *mut c_void, 0, std::ptr::null(), std::ptr::null_mut()), "download") }
    }

    unsafe fn arg_m(&self, k: H, i: u32, m: H) -> Result<(), String> {
        unsafe { err((self.cl.set_kernel_arg)(k, i, std::mem::size_of::<H>(), &m as *const H as *const c_void), "argument") }
    }

    unsafe fn arg_i(&self, k: H, i: u32, v: i32) -> Result<(), String> {
        unsafe { err((self.cl.set_kernel_arg)(k, i, 4, &v as *const i32 as *const c_void), "argument") }
    }

    unsafe fn run(&self, l: &Lane, k: H, global: &[usize], local: Option<&[usize]>) -> Result<(), String> {
        unsafe {
            let lp = local.map(|l| l.as_ptr()).unwrap_or(std::ptr::null());
            err((self.cl.nd_range)(l.queue, k, global.len() as u32, std::ptr::null(), global.as_ptr(), lp, 0, std::ptr::null(), std::ptr::null_mut()), "kernel run")
        }
    }

    /// The sums of the analysis of a JPEG from its coefficients; None = let the processor do it.
    /// `d`: the file, for checking the first pictures against the processor.
    pub fn reduce(&self, c: &Coefs, d: &[u8]) -> Option<Sums> {
        if !self.active() {
            return None;
        }
        // AC coefficients as bytes (with the DC values apart) when they fit: half the upload
        let packed: Vec<Option<(Vec<i8>, Vec<i16>)>> = c.comps.iter().map(|cc| pack8(&cc.coef)).collect();
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let mut lane = None;
        for i in 0..self.lanes.len() {
            if let Ok(g) = self.lanes[(start + i) % self.lanes.len()].try_lock() {
                lane = Some(g);
                break;
            }
        }
        let mut lane = match lane {
            Some(l) => l,
            None => self.lanes[start % self.lanes.len()].lock().ok()?,
        };
        let r = unsafe { self.reduce_on(&mut lane, c, &packed) };
        unsafe {
            (self.cl.finish)(lane.queue);
        }
        drop(lane);
        match r {
            Ok(Some(s)) => {
                self.failures.store(0, Ordering::Relaxed);
                // the first pictures are also done by the processor: any difference switches the GPU off
                if self.checked.load(Ordering::Relaxed) < 4 {
                    self.checked.fetch_add(1, Ordering::Relaxed);
                    let same = cpu_sums_match(d, &s);
                    if !same {
                        self.disable("results differ from the processor".into());
                        return None;
                    }
                }
                Some(s)
            }
            Ok(None) => None,
            Err(e) => {
                if self.failures.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
                    self.disable(e);
                }
                None
            }
        }
    }

    unsafe fn reduce_on(&self, l: &mut Lane, c: &Coefs, packed: &[Option<(Vec<i8>, Vec<i16>)>]) -> Result<Option<Sums>, String> {
        unsafe {
            let nco = c.comps.len();
            let (w, h) = (c.w, c.h);
            let o = if (1..=8).contains(&c.orient) { c.orient } else { 1 };
            let (nw, nh) = if o >= 5 { (h, w) } else { (w, h) };
            let pix = w * h;
            let (hc, hr) = (HASH_COLS, HASH_ROWS);
            let (nseg_x, nch, ngx, nseg_y) = (nw.div_ceil(256), nh.div_ceil(64), nw.div_ceil(64), nh.div_ceil(128));
            let ho_bytes = nh * nseg_x * (11 + hc) * 8;
            // too big for this GPU: the processor
            if pix > self.max_alloc || ho_bytes > self.max_alloc || pix * 2 * LANES > self.global_mem / 2 {
                return Ok(None);
            }
            if c.comps.iter().any(|cc| cc.bw * cc.bh * 64 * 2 > self.max_alloc || cc.bw * 8 * cc.bh * 8 > self.max_alloc) {
                return Ok(None);
            }
            let mut planes = [std::ptr::null_mut(); 3];
            let mut p = [0i32; 21];
            for (i, cc) in c.comps.iter().enumerate() {
                let nb = cc.bw * cc.bh;
                let stride = cc.bw * 8;
                let qb = self.slot(l, 3 + i, 128, READ_ONLY)?;
                self.write(l, qb, &cc.q)?;
                let pb = self.slot(l, 6 + i, stride * cc.bh * 8, READ_WRITE)?;
                planes[i] = pb;
                match &packed[i] {
                    Some((ac, dc)) => {
                        let cb = self.slot(l, i, ac.len(), READ_ONLY)?;
                        self.write(l, cb, ac)?;
                        let dcb = self.slot(l, 15 + i, dc.len() * 2, READ_ONLY)?;
                        self.write(l, dcb, dc)?;
                        let k = l.k_idct8;
                        self.arg_m(k, 0, cb)?;
                        self.arg_m(k, 1, dcb)?;
                        self.arg_m(k, 2, qb)?;
                        self.arg_m(k, 3, pb)?;
                        self.arg_i(k, 4, cc.bw as i32)?;
                        self.arg_i(k, 5, nb as i32)?;
                        self.arg_i(k, 6, stride as i32)?;
                        self.run(l, k, &[nb], None)?;
                    }
                    None => {
                        let cb = self.slot(l, i, cc.coef.len() * 2, READ_ONLY)?;
                        self.write(l, cb, &cc.coef)?;
                        let k = l.k_idct;
                        self.arg_m(k, 0, cb)?;
                        self.arg_m(k, 1, qb)?;
                        self.arg_m(k, 2, pb)?;
                        self.arg_i(k, 3, cc.bw as i32)?;
                        self.arg_i(k, 4, nb as i32)?;
                        self.arg_i(k, 5, stride as i32)?;
                        self.run(l, k, &[nb], None)?;
                    }
                }
                p[i * 5..i * 5 + 5].copy_from_slice(&[cc.h as i32, cc.v as i32, stride as i32, cc.sw as i32, cc.sh as i32]);
            }
            for i in nco..3 {
                planes[i] = planes[0];
                for k in 0..5 {
                    p[i * 5 + k] = p[k];
                }
            }
            p[15..21].copy_from_slice(&[c.hmax as i32, c.vmax as i32, w as i32, h as i32, if nco == 1 { 0 } else { c.mode as i32 }, o as i32]);
            let pbuf = self.slot(l, 9, 21 * 4, READ_ONLY)?;
            self.write(l, pbuf, &p)?;
            let grey = self.slot(l, 10, pix, READ_WRITE)?;
            let hout = self.slot(l, 11, ho_bytes, READ_WRITE)?;
            let cellb = self.slot(l, 12, hr * hc * 8, READ_WRITE)?;
            let hstb = self.slot(l, 13, nch * 11 * 8, READ_WRITE)?;
            let vout = self.slot(l, 14, ngx * nseg_y * 11 * 8, READ_WRITE)?;
            let k = l.k_color;
            for (i, b) in [planes[0], planes[1], planes[2], pbuf, grey].into_iter().enumerate() {
                self.arg_m(k, i as u32, b)?;
            }
            self.run(l, k, &[w, h], None)?;
            let k = l.k_hstat;
            self.arg_m(k, 0, grey)?;
            self.arg_i(k, 1, nw as i32)?;
            self.arg_i(k, 2, nh as i32)?;
            self.arg_i(k, 3, nseg_x as i32)?;
            self.arg_m(k, 4, hout)?;
            self.run(l, k, &[nseg_x, nh], None)?;
            let k = l.k_hcells;
            self.arg_m(k, 0, hout)?;
            self.arg_i(k, 1, nh as i32)?;
            self.arg_i(k, 2, nseg_x as i32)?;
            self.arg_m(k, 3, cellb)?;
            self.run(l, k, &[hr * hc], None)?;
            let k = l.k_hstats;
            self.arg_m(k, 0, hout)?;
            self.arg_i(k, 1, nh as i32)?;
            self.arg_i(k, 2, nseg_x as i32)?;
            self.arg_m(k, 3, hstb)?;
            self.run(l, k, &[11, nch], None)?;
            let k = l.k_vstat;
            self.arg_m(k, 0, grey)?;
            self.arg_i(k, 1, nw as i32)?;
            self.arg_i(k, 2, nh as i32)?;
            self.arg_m(k, 3, vout)?;
            self.arg_i(k, 4, ngx as i32)?;
            self.run(l, k, &[ngx * 64, nseg_y], Some(&[64, 1]))?;
            err((self.cl.finish)(l.queue), "finish")?;
            let mut cell = vec![0i64; hr * hc];
            let mut hst = vec![0i64; nch * 11];
            let mut vo = vec![0i64; ngx * nseg_y * 11];
            self.read(l, cellb, &mut cell)?;
            self.read(l, hstb, &mut hst)?;
            self.read(l, vout, &mut vo)?;
            // huge buffers (very large pictures) are not kept
            for i in 0..l.buf.len() {
                if !l.buf[i].is_null() && l.cap[i] > 256 << 20 {
                    (self.cl.release_mem)(l.buf[i]);
                    l.buf[i] = std::ptr::null_mut();
                    l.cap[i] = 0;
                }
            }
            let mut s = Sums { w: nw, h: nh, sum: cell, cnt: vec![0; hc * hr], ..Default::default() };
            let mut col_cnt = vec![0i64; hc];
            for x in 0..nw {
                col_cnt[(hc - 1).min(x * hc / nw)] += 1;
            }
            for rr in 0..hr {
                let (y0, y1) = ((rr * nh).div_ceil(hr), ((rr + 1) * nh).div_ceil(hr));
                for ci in 0..hc {
                    s.cnt[rr * hc + ci] = (y1 - y0) as i64 * col_cnt[ci];
                }
            }
            for ch in 0..nch {
                s.h1 += hst[ch * 11];
                s.h4 += hst[ch * 11 + 1];
                s.h2 += hst[ch * 11 + 10];
                for k in 0..8 {
                    s.ph_h[k] += hst[ch * 11 + 2 + k];
                }
            }
            for i in 0..ngx * nseg_y {
                s.v1 += vo[i * 11];
                s.v4 += vo[i * 11 + 1];
                s.v2 += vo[i * 11 + 10];
                for k in 0..8 {
                    s.ph_v[k] += vo[i * 11 + 2 + k];
                }
            }
            Ok(Some(s))
        }
    }
}

/// The coefficients as signed bytes (slot 0 of each block unused) and the DC values apart, when every AC
/// coefficient fits in ±127.
fn pack8(src: &[i16]) -> Option<(Vec<i8>, Vec<i16>)> {
    let nb = src.len() / 64;
    let mut d = vec![0i8; src.len()];
    let mut dc = vec![0i16; nb];
    for b in 0..nb {
        let i = b * 64;
        dc[b] = src[i];
        for k in i + 1..i + 64 {
            let v = src[k];
            if !(-127..=127).contains(&v) {
                return None;
            }
            d[k] = v as i8;
        }
    }
    Some((d, dc))
}

/// The processor's result for the same JPEG equals the GPU's.
fn cpu_sums_match(d: &[u8], s: &Sums) -> bool {
    let Some((img, _)) = crate::decode::jpeg::decode_with_coefs(d) else { return false };
    let o = crate::decode::jpeg::orientation(d);
    let img = if o > 1 { crate::decode::orient(&img, o) } else { img };
    if (img.w as usize, img.h as usize) != (s.w, s.h) {
        return false;
    }
    let (a, sa) = super::analyze::reduce(&img);
    let (b, sb) = super::analyze::finish(s);
    a == b && sa.fine == sb.fine && sa.slope == sb.slope && sa.block == sb.block
}
