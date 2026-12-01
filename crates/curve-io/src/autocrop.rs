//! Détection automatique du cadre utile d'un scan (recadrage à l'import).
//!
//! Principe : sur une miniature, on sépare la pellicule (tout ce qui n'est pas
//! le noir du porte-film) puis on cherche la plus longue bande de colonnes
//! puis de lignes où la pellicule est présente. Le résultat est rogné d'une
//! marge de sécurité pour exclure les bords flous et la base film.
//! Si le résultat n'est pas plausible, on renvoie `None` : on ne recadre pas.

use crate::{CropNorm, Rgb16};

/// Plus longue suite de valeurs « vraies » dans `on` (indices début, fin exclu).
fn longest_run(on: &[bool]) -> Option<(usize, usize)> {
    let (mut best, mut cur_start) = (None::<(usize, usize)>, None::<usize>);
    for (i, &v) in on.iter().enumerate() {
        match (v, cur_start) {
            (true, None) => cur_start = Some(i),
            (false, Some(s)) => {
                if best.map_or(true, |(a, b)| i - s > b - a) {
                    best = Some((s, i));
                }
                cur_start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = cur_start {
        if best.map_or(true, |(a, b)| on.len() - s > b - a) {
            best = Some((s, on.len()));
        }
    }
    best
}

/// Détecte le cadre utile. `None` si aucun cadre plausible n'est trouvé.
pub fn detect_frame(img: &Rgb16) -> Option<CropNorm> {
    let th = crate::thumbnail_rgb16(img, 480);
    let (w, h) = (th.w as usize, th.h as usize);
    if w < 40 || h < 40 {
        return None;
    }
    let lum: Vec<f32> = th
        .data
        .chunks_exact(3)
        .map(|c| (c[0] as f32 + c[1] as f32 + c[2] as f32) / (3.0 * 65535.0))
        .collect();

    // seuil du porte-film : le noir de la monture est très en dessous de la pellicule
    let mut sorted = lum.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p05 = sorted[sorted.len() / 20];
    let p50 = sorted[sorted.len() / 2];
    let t_dark = (p05 * 1.2).clamp(0.002, p50 * 0.3);
    let film: Vec<bool> = lum.iter().map(|&v| v > t_dark).collect();

    // bande de colonnes puis de lignes, affinées une fois
    let (mut x0, mut x1, mut y0, mut y1) = (0usize, w, 0usize, h);
    for _ in 0..2 {
        let cols: Vec<bool> = (0..w)
            .map(|x| {
                let n = (y0..y1).filter(|&y| film[y * w + x]).count();
                n * 10 >= (y1 - y0).max(1) * 7
            })
            .collect();
        let (a, b) = longest_run(&cols)?;
        x0 = a;
        x1 = b;
        let rows: Vec<bool> = (0..h)
            .map(|y| {
                let n = (x0..x1).filter(|&x| film[y * w + x]).count();
                n * 10 >= (x1 - x0).max(1) * 7
            })
            .collect();
        let (a, b) = longest_run(&rows)?;
        y0 = a;
        y1 = b;
    }

    // rognage des bandes de base : bord clair et uni, plus clair que le centre
    let lum_at = |x: usize, y: usize| lum[y * w + x];
    let trim = |vals_mean: &[f32], vals_std: &[f32]| -> (usize, usize) {
        let mut sm = vals_mean.to_vec();
        sm.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut ss = vals_std.to_vec();
        ss.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let (med_m, med_s) = (sm[sm.len() / 2], ss[ss.len() / 2]);
        let is_base = |m: f32, s: f32| m > med_m * 1.12 && s < med_s * 1.0;
        let n = vals_mean.len();
        let cap = n / 4; // on ne rogne jamais plus du quart d'un côté
        let (mut a, mut b) = (0usize, n);
        while a < cap && a + 4 < b && is_base(vals_mean[a], vals_std[a]) {
            a += 1;
        }
        while b > n - cap && b > a + 4 && is_base(vals_mean[b - 1], vals_std[b - 1]) {
            b -= 1;
        }
        (a, b)
    };
    for _ in 0..2 {
        let (mut m, mut sd) = (Vec::new(), Vec::new());
        for x in x0..x1 {
            let v: Vec<f32> = (y0..y1).map(|y| lum_at(x, y)).collect();
            let mu = v.iter().sum::<f32>() / v.len().max(1) as f32;
            m.push(mu);
            sd.push((v.iter().map(|q| (q - mu) * (q - mu)).sum::<f32>() / v.len().max(1) as f32).sqrt());
        }
        let (a, b) = trim(&m, &sd);
        x0 += a;
        x1 = x0 + (b - a).max(1);
        let (mut m, mut sd) = (Vec::new(), Vec::new());
        for y in y0..y1 {
            let v: Vec<f32> = (x0..x1).map(|x| lum_at(x, y)).collect();
            let mu = v.iter().sum::<f32>() / v.len().max(1) as f32;
            m.push(mu);
            sd.push((v.iter().map(|q| (q - mu) * (q - mu)).sum::<f32>() / v.len().max(1) as f32).sqrt());
        }
        let (a, b) = trim(&m, &sd);
        y0 += a;
        y1 = y0 + (b - a).max(1);
    }

    // plausibilité : assez grand, pas une bande étroite
    let (rw, rh) = ((x1 - x0) as f32, (y1 - y0) as f32);
    let area = (rw * rh) / (w * h) as f32;
    let ratio = rw / rh.max(1.0);
    if area < 0.2 || !(0.4..=2.6).contains(&ratio) {
        return None;
    }

    // marge de sécurité : 4 % de chaque côté du cadre détecté
    let (mx, my) = (rw * 0.04, rh * 0.04);
    Some(CropNorm {
        x0: (x0 as f32 + mx) / w as f32,
        y0: (y0 as f32 + my) / h as f32,
        x1: (x1 as f32 - mx) / w as f32,
        y1: (y1 as f32 - my) / h as f32,
    })
}
