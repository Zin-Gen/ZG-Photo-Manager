// Duplicate groups and the order of their copies (ported from Pixel Sorter; the final order comes from the
// learned weights, see model.rs).
use super::analyze::HASH_WORDS;
use super::{look, model, Pic};
use std::collections::HashSet;

/// Pictures whose average grey levels differ by more than this cannot be the same picture (it keeps e.g. an
/// all-black and an all-white picture apart, whose gradient hashes are both empty).
pub const MEAN_TOLERANCE: i32 = 40;

fn path_key(p: &std::path::Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Pairs the user said are not copies of each other: for this run of the program only.
#[derive(Default, Clone)]
pub struct Ignored(HashSet<(String, String)>);

impl Ignored {
    fn key(a: &Pic, b: &Pic) -> (String, String) {
        let (x, y) = (path_key(&a.path), path_key(&b.path));
        if x <= y { (x, y) } else { (y, x) }
    }
    pub fn add(&mut self, a: &Pic, b: &Pic) {
        self.0.insert(Self::key(a, b));
    }
    pub fn contains(&self, a: &Pic, b: &Pic) -> bool {
        !self.0.is_empty() && self.0.contains(&Self::key(a, b))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

fn same_sharpness(a: &Pic, b: &Pic) -> bool {
    a.fine > 0.0 && b.fine > 0.0 && a.slope != 0.0 && b.slope != 0.0 && a.fine <= b.fine * 1.10 && b.fine <= a.fine * 1.10 && (a.slope - b.slope).abs() <= 0.06
}

fn same_size(a: &Pic, b: &Pic) -> bool {
    let (pa, pb) = (a.pixels() as f64, b.pixels() as f64);
    pa <= pb * 1.02 && pb <= pa * 1.02
}

fn by_path(a: &Pic, b: &Pic) -> std::cmp::Ordering {
    path_key(&a.path).cmp(&path_key(&b.path))
}

/// Ranks the copies of a group (indices into `pics`), best first; sets their rank data.
///  - enlargement: each copy is compared with the next smaller one; an enlarged copy has the detail of the smaller one;
///  - compression: the estimated quality;
///  - smoothing, overlays (watermarks), sharpening;
/// then the learned weights order them.
pub fn rank(pics: &mut [Pic], group: &[usize]) -> Vec<usize> {
    let mut asc: Vec<usize> = group.to_vec();
    // a fixed order for equal sizes
    asc.sort_by(|&a, &b| pics[a].pixels().cmp(&pics[b].pixels()).then_with(|| by_path(&pics[a], &pics[b])));
    let mut base_of: std::collections::HashMap<usize, usize> = Default::default();
    for i in 0..asc.len() {
        let vi = asc[i];
        {
            let v = &mut pics[vi];
            v.upscale = 1.0;
            v.upscaled = false;
            v.up_base.clear();
            v.up_t = 0.0;
            v.eff_pixels = v.pixels() as f64;
        }
        if pics[vi].fine <= 0.0 {
            continue;
        }
        // baseline: the largest copy that is clearly smaller (linear factor >= 1.15), big enough and not itself enlarged
        let mut m = None;
        for j in (0..i).rev() {
            let c = &pics[asc[j]];
            if c.fine > 0.0 && !c.upscaled && c.w.min(c.h) >= 48 && pics[vi].pixels() as f64 >= c.pixels() as f64 * 1.3225 {
                m = Some(asc[j]);
                break;
            }
        }
        let Some(mi) = m else { continue };
        let (vp, mp) = (pics[vi].pixels() as f64, pics[mi].pixels() as f64);
        let k = (vp / mp).sqrt();
        // the ratio of fine-detail ratios: about 1 for a native copy, falling with k for an enlarged one (boundary k^-0.75)
        let n = (pics[vi].fine / pics[mi].fine).ln() / k.powf(-0.75).ln();
        let mut t = ((n - 0.85) / 0.30).clamp(0.0, 1.0);
        // second witness: enlarging raises the slope of the larger copy above the smaller one's
        let (vs, ms) = (pics[vi].slope, pics[mi].slope);
        if vs != 0.0 && ms != 0.0 {
            t = ((vs - ms + 0.075 * (n - 1.0) - 0.22) / 0.16).clamp(0.0, 1.0);
            // a copy that is itself sharp is not an enlargement
            t = t.min(((vs - 1.15) / 0.15).clamp(0.0, 1.0));
        }
        let m_eff = pics[mi].eff_pixels;
        let m_name = pics[mi].name();
        let v = &mut pics[vi];
        v.upscaled = t >= 0.5;
        v.up_base = if t > 0.0 { m_name } else { String::new() };
        v.up_t = t;
        if v.upscaled {
            base_of.insert(vi, mi);
        }
        v.eff_pixels = (1.0 - t) * v.pixels() as f64 + t * m_eff;
        v.upscale = (v.pixels() as f64 / v.eff_pixels).sqrt();
    }
    // smoothing: about the same size and sharpness, clearly more flat blocks than another copy
    for &vi in group {
        let mut sm = false;
        if pics[vi].coef_flat >= 0.0 && !pics[vi].upscaled {
            for &ci in group {
                let (v, c) = (&pics[vi], &pics[ci]);
                if ci != vi && c.coef_flat >= 0.0 && !c.upscaled && same_size(v, c) && same_sharpness(v, c) && v.coef_flat - c.coef_flat >= 0.10 {
                    sm = true;
                    break;
                }
            }
        }
        pics[vi].smoothed = sm;
    }
    // overlays: compare the coarse maps of every two copies (the 40 largest)
    for &vi in group {
        pics[vi].overlay = 0.0;
    }
    {
        let mut mc: Vec<usize> = group.iter().copied().filter(|&i| pics[i].map.is_some()).collect();
        mc.sort_by(|&a, &b| pics[b].pixels().cmp(&pics[a].pixels()).then_with(|| by_path(&pics[a], &pics[b])));
        mc.truncate(40);
        let n = mc.len();
        let (mut mx, mut hit, mut cmp) = (vec![0f64; n], vec![0usize; n], vec![0usize; n]);
        for i in 0..n {
            for j in i + 1..n {
                let (a, b) = (&pics[mc[i]], &pics[mc[j]]);
                if (a.aspect() - b.aspect()).abs() > 0.04 * a.aspect().max(b.aspect()) {
                    continue;
                }
                let o = look::overlay(a.map.as_ref().unwrap(), b.map.as_ref().unwrap());
                cmp[i] += 1;
                cmp[j] += 1;
                if o > 0.0 {
                    mx[i] = mx[i].max(o);
                    hit[i] += 1;
                } else if o < 0.0 {
                    mx[j] = mx[j].max(-o);
                    hit[j] += 1;
                }
            }
        }
        // a real overlay shows against most of the other copies
        for i in 0..n {
            pics[mc[i]].overlay = if cmp[i] > 0 && hit[i] * 2 >= cmp[i] && (cmp[i] <= 2 || hit[i] >= 2) { mx[i] } else { 0.0 };
        }
    }
    let mut best = 0f64;
    for &vi in &asc {
        // smallest first: the baseline of an enlarged copy is scored before the copy
        let v = &pics[vi];
        let mut raw = v.eff_pixels * (0.5 + 0.5 * v.quality as f64 / 100.0) * if v.upscaled { 0.85 } else { 1.0 } * if v.smoothed { 0.9 } else { 1.0 } * if v.overlay >= 0.5 { 0.65 } else { 1.0 };
        if v.upscaled {
            if let Some(&m) = base_of.get(&vi) {
                raw = raw.min(pics[m].score * 0.97);
            }
        }
        pics[vi].score = raw;
        best = best.max(raw);
    }
    for &vi in group {
        let v = &mut pics[vi];
        v.score = if best > 0.0 { 100.0 * v.score / best } else { 0.0 };
        v.rule_score = v.score;
    }
    // sharpened: lower slope and higher fine-detail ratio than the other copies of about the same size (a note only)
    for &vi in group {
        let mut sharp = false;
        let v = &pics[vi];
        if !v.upscaled && v.slope != 0.0 && v.fine > 0.0 {
            let (mut sl, mut fr) = (Vec::new(), Vec::new());
            for &ci in group {
                let c = &pics[ci];
                if ci != vi && !c.upscaled && c.slope != 0.0 && c.fine > 0.0 && c.pixels() as f64 >= v.pixels() as f64 * 0.8 && c.pixels() as f64 <= v.pixels() as f64 * 1.25 {
                    sl.push(c.slope);
                    fr.push(c.fine);
                }
            }
            if !sl.is_empty() {
                sl.sort_by(|a, b| a.total_cmp(b));
                fr.sort_by(|a, b| a.total_cmp(b));
                sharp = v.slope <= sl[sl.len() / 2] - 0.07 && v.fine >= fr[fr.len() / 2] * 1.12;
            }
        }
        pics[vi].sharpened = sharp;
    }
    // the learned order: 100 × exp(utility − best utility)
    let u: Vec<f64> = group.iter().map(|&i| model::utility(&pics[i])).collect();
    let umax = u.iter().cloned().fold(f64::MIN, f64::max);
    for (k, &vi) in group.iter().enumerate() {
        pics[vi].score = 100.0 * (u[k] - umax).max(-6.0).exp();
    }
    let mut out = group.to_vec();
    out.sort_by(|&a, &b| {
        let (pa, pb) = (&pics[a], &pics[b]);
        let (sa, sb) = ((pa.score * 10.0).round(), (pb.score * 10.0).round());
        sb.total_cmp(&sa).then_with(|| pb.pixels().cmp(&pa.pixels())).then_with(|| pb.size.cmp(&pa.size)).then_with(|| by_path(pa, pb))
    });
    out
}

/// Groups pictures that look the same: Hamming distance of the hashes <= `threshold` bits of 64 (× 4 for 256),
/// mean grey within MEAN_TOLERANCE, long/short side ratio within `aspect_tol` percent. Every pair is compared
/// (on all cores). Each group is ranked, best first; groups with most copies first. None when stopped.
pub fn find_groups(pics: &mut [Pic], threshold: f64, aspect_tol: f64, ignored: &Ignored, stop: &std::sync::atomic::AtomicBool, progress: &(dyn Fn(usize) + Sync)) -> Option<Vec<Vec<usize>>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut cand: Vec<usize> = (0..pics.len()).filter(|&i| pics[i].hash.is_some()).collect();
    cand.sort_by(|&a, &b| pics[a].aspect().total_cmp(&pics[b].aspect()));
    let n = cand.len();
    let hs: Vec<[u64; HASH_WORDS]> = cand.iter().map(|&i| pics[i].hash.unwrap()).collect();
    let asp: Vec<f64> = cand.iter().map(|&i| pics[i].aspect()).collect();
    let mean: Vec<i32> = cand.iter().map(|&i| pics[i].mean).collect();
    let max_bits = (threshold * HASH_WORDS as f64 + 1e-9).floor() as u32;
    let tol = 1.0 + aspect_tol / 100.0;
    let threads = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4);
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let edges: Vec<(usize, usize)> = std::thread::scope(|s| {
        let hs = &hs;
        let (asp, mean, next, done) = (&asp, &mean, &next, &done);
        let hands: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        let a = hs[i];
                        let amax = asp[i] * tol;
                        for j in i + 1..n {
                            if asp[j] > amax {
                                break; // sorted by aspect: no later picture can match either
                            }
                            if (mean[i] - mean[j]).abs() > MEAN_TOLERANCE {
                                continue;
                            }
                            let mut d = 0;
                            let mut ok = true;
                            for w in 0..HASH_WORDS {
                                d += (a[w] ^ hs[j][w]).count_ones();
                                if d > max_bits {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                local.push((i, j));
                            }
                        }
                        let f = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if f & 63 == 0 {
                            progress(f);
                        }
                    }
                    local
                })
            })
            .collect();
        hands.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    progress(n);
    // union-find
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    let mut edges = edges;
    edges.sort_unstable();
    for (a, b) in edges {
        if ignored.contains(&pics[cand[a]], &pics[cand[b]]) {
            continue;
        }
        let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
        if ra != rb {
            parent[ra] = rb;
        }
    }
    let mut map: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for i in 0..n {
        let r = root(&mut parent, i);
        map.entry(r).or_default().push(cand[i]);
    }
    let mut groups: Vec<Vec<usize>> = map.into_values().filter(|g| g.len() >= 2).map(|g| rank(pics, &g)).collect();
    groups.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| pics[a[0]].name().to_lowercase().cmp(&pics[b[0]].name().to_lowercase())));
    Some(groups)
}
