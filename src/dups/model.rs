// The order of the copies of a duplicate group, learned from the author's choices in Pixel Sorter AI (409 decided pairs:
// the model agrees with them 83 % of the time, the fixed rules 69 %). The weights are fixed here; the program
// does not learn. Utility = Σ weight × feature / spread; the copy with the highest utility is the best.
use super::Pic;

pub const NF: usize = 40;

/// Weights and spreads (standard deviation of the feature differences), in the order of `features`.
/// Fitted from the choices by the test `refit` (the same fit as Pixel Sorter AI 0.4).
const W: [f64; NF] = [
    2.6994971285672369, 0.30264413509622606, -0.36597035493321384, 0.36973731112995634, 0.39109785383347068, -1.1721811833378635, 0.0, 0.36896700577535935, -0.82078913266660236, -0.26501834830096316,
    0.089614106344563932, -0.72972662777839337, -0.16946694888039451, 0.51864712048985651, 0.032531586800537769, 0.20521373417630648, -0.20955441028242755, 0.0, 0.34443380062745782, 0.0,
    0.60238940956230425, 0.26314434586540997, -0.77655385578024916, -0.039714152741392096, -1.1368296929470727, 0.14824183799097565, 0.28884588162069319, 0.23307594872679346, -0.11611035618354265, 0.91866971161899758,
    0.12770310011847646, -0.59344559655775042, 0.0, -1.0082986963760705, 0.79961032997009562, -0.17461401619892022, 0.3835713464565273, -1.4559275160885865, 0.0, 0.0034972224798196947,
];
const SD: [f64; NF] = [
    1.6744839636848858, 1.2343831610609253, 0.16552206805204245, 0.096863210932442739, 0.33404362610568172, 0.073556482660133829, 1.0, 0.48447789052326007, 0.47437924007449556, 0.42247379513936967,
    0.12111947263081502, 1.2047297410261273, 0.0059318987975050565, 0.016343672152830391, 0.22113289104342324, 0.13985672025501311, 0.17128880086197548, 1.0, 0.56594469564879513, 1.0,
    2.1158974101049091, 0.031497302457673855, 0.026410014872055292, 0.0039923766439166081, 0.020430663634253173, 0.0065380766997630395, 0.28535019814288348, 0.32854515664458495, 0.4348585375559767, 0.074268274647058527,
    0.053683521245054676, 0.064472034307504908, 1.0, 0.43361987422661741, 0.13192271117400955, 0.18846135383229679, 0.0036772302171094846, 0.0083450793198585078, 1.0, 0.43300748868292749,
];

/// The measures of a copy the order is made from (the same as Pixel Sorter AI's, in its order).
pub fn features(v: &Pic) -> [f64; NF] {
    let mut f = [0f64; NF];
    let px = (v.pixels() as f64).max(1.0);
    f[0] = (px / 1e6).log2();
    f[1] = (v.eff_pixels.max(1.0) / 1e6).log2();
    f[2] = v.quality as f64 / 100.0;
    f[3] = v.fine;
    f[4] = v.slope;
    f[5] = v.coef_flat.max(0.0);
    f[6] = if v.coef_flat >= 0.0 { 1.0 } else { 0.0 };
    f[7] = v.upscaled as u8 as f64;
    f[8] = v.up_t;
    f[9] = v.sharpened as u8 as f64;
    f[10] = v.smoothed as u8 as f64;
    f[11] = (v.size as f64 * 8.0 / px).max(1.0).log2();
    f[12] = v.aspect().max(1.0).log2();
    f[13] = v.mean as f64 / 255.0;
    f[14] = (v.format == "JPEG") as u8 as f64;
    f[15] = (v.format == "PNG") as u8 as f64;
    f[16] = (v.format == "WEBP") as u8 as f64;
    f[17] = matches!(v.format, "BMP" | "TIFF" | "GIF") as u8 as f64;
    f[18] = v.note.contains("4:2:0") as u8 as f64;
    f[19] = v.note.contains("4:4:4") as u8 as f64;
    f[20] = (v.size as f64 / 1048576.0 * 16.0).max(1.0).log2();
    if let Some(l) = &v.look {
        f[21..32].copy_from_slice(l);
        f[32] = 1.0;
    }
    f[33] = v.overlay;
    if let Some(m) = v.map.as_deref().and_then(super::look::map_features) {
        f[34..38].copy_from_slice(&m);
        f[38] = 1.0;
    }
    f[39] = v.rule_score / 100.0;
    f
}

pub fn utility(v: &Pic) -> f64 {
    features(v).iter().zip(W.iter().zip(&SD)).map(|(f, (w, s))| w * f / s).sum()
}

#[cfg(test)]
mod tests {
    use super::NF;

    /// One choice: the measures of both copies and which was better (1 A, -1 B, 0 the same).
    struct Rec {
        a: [f64; NF],
        b: [f64; NF],
        label: i32,
        group: i64,
    }

    fn load(path: &str) -> Vec<Rec> {
        const OLD_NF: usize = 34;
        let mut v = Vec::new();
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let p: Vec<&str> = line.split(';').collect();
            let num = |s: &str| s.parse::<f64>().unwrap();
            let (nf, old) = if p.len() == 2 + 2 * NF + 8 {
                (NF, false)
            } else if p.len() == 2 + 2 * OLD_NF + 8 {
                (OLD_NF, true)
            } else {
                continue;
            };
            let mut r = Rec { a: [0.0; NF], b: [0.0; NF], label: p[0].parse().unwrap(), group: p[1].parse().unwrap() };
            for j in 0..nf {
                // choices of an older version: the last value is the rule score, the newer features are unknown (0)
                let to = if old && j == OLD_NF - 1 { NF - 1 } else { j };
                r.a[to] = num(p[2 + j]);
                r.b[to] = num(p[2 + nf + j]);
            }
            v.push(r);
        }
        v
    }

    fn solve(a: &mut Vec<Vec<f64>>, b: &[f64]) -> Option<Vec<f64>> {
        let n = b.len();
        let mut m: Vec<Vec<f64>> = (0..n).map(|i| a[i].iter().copied().chain([b[i]]).collect()).collect();
        for c in 0..n {
            let mut piv = c;
            for r in c + 1..n {
                if m[r][c].abs() > m[piv][c].abs() {
                    piv = r;
                }
            }
            if m[piv][c].abs() < 1e-12 {
                return None;
            }
            m.swap(c, piv);
            for r in 0..n {
                if r == c {
                    continue;
                }
                let f = m[r][c] / m[c][c];
                if f == 0.0 {
                    continue;
                }
                for j in c..=n {
                    m[r][j] -= f * m[c][j];
                }
            }
        }
        Some((0..n).map(|i| m[i][n] / m[i][i]).collect())
    }

    /// Ridge-regularized logistic regression without bias (Newton), as Pixel Sorter AI fits it.
    fn fit(x: &[[f64; NF]], y: &[i32], wt: &[f64], lambda: f64) -> [f64; NF] {
        let mut w0 = [0f64; NF];
        for _ in 0..30 {
            let mut g = [0f64; NF];
            let mut h = vec![vec![0f64; NF]; NF];
            for i in 0..NF {
                g[i] = lambda * w0[i];
                h[i][i] = lambda;
            }
            for r in 0..x.len() {
                let m = x[r].iter().zip(&w0).map(|(a, b)| a * b).sum::<f64>() * y[r] as f64;
                let p = 1.0 / (1.0 + m.min(50.0).exp());
                let (hh, pw) = (p * (1.0 - p) * wt[r], p * wt[r]);
                for j in 0..NF {
                    g[j] -= y[r] as f64 * x[r][j] * pw;
                    for k in 0..NF {
                        h[j][k] += hh * x[r][j] * x[r][k];
                    }
                }
            }
            let Some(step) = solve(&mut h, &g) else { break };
            let mut mx = 0f64;
            for j in 0..NF {
                w0[j] -= step[j];
                mx = mx.max(step[j].abs());
            }
            if mx < 1e-7 {
                break;
            }
        }
        w0
    }

    /// CHOICES=choices.v2.learn: fits the weights again and prints them (for the constants above)
    #[test]
    #[ignore]
    fn refit() {
        let recs = load(&std::env::var("CHOICES").unwrap());
        let l: Vec<&Rec> = recs.iter().filter(|r| r.label != 0).collect();
        let mut sd = [0f64; NF];
        for r in &l {
            for j in 0..NF {
                sd[j] += (r.a[j] - r.b[j]).powi(2);
            }
        }
        for s in sd.iter_mut() {
            *s = (*s / l.len() as f64).sqrt();
            if *s < 1e-9 {
                *s = 1.0;
            }
        }
        let mut gc: std::collections::HashMap<i64, usize> = Default::default();
        for r in &l {
            *gc.entry(r.group).or_default() += 1;
        }
        let x: Vec<[f64; NF]> = l.iter().map(|r| std::array::from_fn(|j| (r.a[j] - r.b[j]) / sd[j])).collect();
        let y: Vec<i32> = l.iter().map(|r| r.label).collect();
        let wt: Vec<f64> = l.iter().map(|r| 1.0 / gc[&r.group] as f64).collect();
        // how often the fixed rules and the model (5-fold cross validation) agree with the choices
        let rule: f64 = l.iter().map(|r| {
            let d = r.a[NF - 1] - r.b[NF - 1];
            if d.abs() < 1e-9 { 0.5 } else if (d > 0.0) == (r.label > 0) { 1.0 } else { 0.0 }
        }).sum();
        let mut model = 0f64;
        for fold in 0..5 {
            let idx: Vec<usize> = (0..l.len()).filter(|&i| l[i].group.rem_euclid(5) != fold).collect();
            let wf = fit(&idx.iter().map(|&i| x[i]).collect::<Vec<_>>(), &idx.iter().map(|&i| y[i]).collect::<Vec<_>>(), &idx.iter().map(|&i| wt[i]).collect::<Vec<_>>(), 1.0);
            for i in 0..l.len() {
                if l[i].group.rem_euclid(5) == fold {
                    let m: f64 = wf.iter().zip(&x[i]).map(|(a, b)| a * b).sum();
                    model += if m.abs() < 1e-12 { 0.5 } else if (m > 0.0) == (y[i] > 0) { 1.0 } else { 0.0 };
                }
            }
        }
        let w = fit(&x, &y, &wt, 1.0);
        println!("pairs {} model {:.3} rules {:.3}", l.len(), model / l.len() as f64, rule / l.len() as f64);
        println!("W {:?}", w);
        println!("SD {:?}", sd);
        for j in 0..NF {
            println!("{:2} {:>22} {:>22} | {:>22} {:>22}", j, w[j], super::W[j], sd[j], super::SD[j]);
        }
    }
}
