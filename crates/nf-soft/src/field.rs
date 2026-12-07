//! Fields over a 2D region: exact distance to the outline, and the "inflation" field
//! (the Poisson membrane: ∇²u = -1 inside, u = 0 on the outline).

use crate::tri::{Tri2, P2};

/// Uniform-grid index over boundary segments for exact nearest-distance queries.
pub struct EdgeIndex {
    segs: Vec<(P2, P2)>,
    min: P2,
    cell: f64,
    nx: usize,
    ny: usize,
    cells: Vec<Vec<u32>>,
}

fn seg_dist2(p: P2, a: P2, b: P2) -> (f64, P2) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let q = [a[0] + t * dx, a[1] + t * dy];
    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2), q)
}

impl EdgeIndex {
    pub fn new(segs: Vec<(P2, P2)>) -> EdgeIndex {
        let mut mn = [f64::MAX; 2];
        let mut mx = [f64::MIN; 2];
        for s in &segs {
            for p in [s.0, s.1] {
                mn = [mn[0].min(p[0]), mn[1].min(p[1])];
                mx = [mx[0].max(p[0]), mx[1].max(p[1])];
            }
        }
        if segs.is_empty() {
            mn = [0.0, 0.0];
            mx = [1.0, 1.0];
        }
        let w = (mx[0] - mn[0]).max(1e-12);
        let h = (mx[1] - mn[1]).max(1e-12);
        let cell = ((w * h / segs.len().max(1) as f64).sqrt() * 2.0).max(w.max(h) / 512.0);
        let nx = ((w / cell).ceil() as usize).max(1);
        let ny = ((h / cell).ceil() as usize).max(1);
        let mut idx = EdgeIndex { segs, min: mn, cell, nx, ny, cells: vec![Vec::new(); nx * ny] };
        for (i, s) in idx.segs.iter().enumerate() {
            let (x0, y0) = idx.cell_of([s.0[0].min(s.1[0]), s.0[1].min(s.1[1])]);
            let (x1, y1) = idx.cell_of([s.0[0].max(s.1[0]), s.0[1].max(s.1[1])]);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    idx.cells[y * idx.nx + x].push(i as u32);
                }
            }
        }
        idx
    }

    fn cell_of(&self, p: P2) -> (usize, usize) {
        let x = (((p[0] - self.min[0]) / self.cell).floor().max(0.0) as usize).min(self.nx - 1);
        let y = (((p[1] - self.min[1]) / self.cell).floor().max(0.0) as usize).min(self.ny - 1);
        (x, y)
    }

    /// Exact distance from `p` to the nearest segment, and the nearest point on it.
    pub fn nearest(&self, p: P2) -> (f64, P2) {
        let mut best = (f64::MAX, p);
        if self.segs.is_empty() {
            return best;
        }
        let (cx, cy) = self.cell_of(p);
        // distance from p to the grid's box, so queries from outside still terminate
        let ox = (self.min[0] - p[0]).max(p[0] - (self.min[0] + self.nx as f64 * self.cell)).max(0.0);
        let oy = (self.min[1] - p[1]).max(p[1] - (self.min[1] + self.ny as f64 * self.cell)).max(0.0);
        let outside = ox.hypot(oy);
        let max_r = self.nx.max(self.ny);
        for r in 0..=max_r {
            // ring r: cells at Chebyshev distance r
            let x0 = cx as i64 - r as i64;
            let x1 = cx as i64 + r as i64;
            let y0 = cy as i64 - r as i64;
            let y1 = cy as i64 + r as i64;
            for y in y0..=y1 {
                if y < 0 || y >= self.ny as i64 {
                    continue;
                }
                for x in x0..=x1 {
                    if x < 0 || x >= self.nx as i64 {
                        continue;
                    }
                    if r > 0 && y != y0 && y != y1 && x != x0 && x != x1 {
                        continue;
                    }
                    for &si in &self.cells[y as usize * self.nx + x as usize] {
                        let (a, b) = self.segs[si as usize];
                        let (d2, q) = seg_dist2(p, a, b);
                        if d2 < best.0 {
                            best = (d2, q);
                        }
                    }
                }
            }
            // every unvisited cell is at least r * cell away (minus the in-cell offset)
            let reach = outside + r as f64 * self.cell;
            if best.0 < f64::MAX && best.0.sqrt() <= reach {
                break;
            }
        }
        (best.0.sqrt(), best.1)
    }
}

/// Solve ∇²u = -1 with u = 0 on boundary vertices (the first `tri.n_boundary` points and any
/// point on a boundary edge), using P1 finite elements (cotangent Laplacian) and Jacobi-
/// preconditioned conjugate gradients. Returns u per vertex (≥ 0).
pub fn poisson(tri: &Tri2) -> Vec<f64> {
    let n = tri.pts.len();
    let mut fixed = vec![false; n];
    for (a, b) in tri.boundary_edges() {
        fixed[a as usize] = true;
        fixed[b as usize] = true;
    }
    // assemble K (cotangent stiffness) and lumped load
    let mut rows: Vec<Vec<(u32, f64)>> = vec![Vec::new(); n];
    let mut diag = vec![0.0f64; n];
    let mut load = vec![0.0f64; n];
    let add = |rows: &mut Vec<Vec<(u32, f64)>>, i: u32, j: u32, w: f64| {
        let r = &mut rows[i as usize];
        match r.iter_mut().find(|e| e.0 == j) {
            Some(e) => e.1 += w,
            None => r.push((j, w)),
        }
    };
    for t in &tri.tris {
        let p = [tri.pts[t[0] as usize], tri.pts[t[1] as usize], tri.pts[t[2] as usize]];
        let area2 = crate::tri::orient(p[0], p[1], p[2]);
        if area2 <= 0.0 {
            continue;
        }
        for k in 0..3 {
            let (i, j) = (t[(k + 1) % 3], t[(k + 2) % 3]);
            let (a, b, c) = (p[k], p[(k + 1) % 3], p[(k + 2) % 3]);
            let u = [b[0] - a[0], b[1] - a[1]];
            let v = [c[0] - a[0], c[1] - a[1]];
            let cot = (u[0] * v[0] + u[1] * v[1]) / area2;
            let w = 0.5 * cot;
            diag[i as usize] += w;
            diag[j as usize] += w;
            add(&mut rows, i, j, -w);
            add(&mut rows, j, i, -w);
        }
        for &v in t {
            load[v as usize] += area2 / 6.0;
        }
    }
    let free: Vec<usize> = (0..n).filter(|&i| !fixed[i]).collect();
    let mut u = vec![0.0f64; n];
    if free.is_empty() {
        return u;
    }
    let apply = |x: &[f64], y: &mut [f64]| {
        for &i in &free {
            let mut s = diag[i] * x[i];
            for &(j, w) in &rows[i] {
                if !fixed[j as usize] {
                    s += w * x[j as usize];
                }
            }
            y[i] = s;
        }
    };
    let mut r = vec![0.0f64; n];
    for &i in &free {
        r[i] = load[i];
    }
    let inv: Vec<f64> = diag.iter().map(|&d| if d > 0.0 { 1.0 / d } else { 0.0 }).collect();
    let mut z = vec![0.0f64; n];
    for &i in &free {
        z[i] = r[i] * inv[i];
    }
    let mut p = z.clone();
    let mut rz: f64 = free.iter().map(|&i| r[i] * z[i]).sum();
    let r0: f64 = free.iter().map(|&i| r[i] * r[i]).sum::<f64>().sqrt();
    let mut ap = vec![0.0f64; n];
    for _ in 0..(4 * free.len() + 200).min(20_000) {
        apply(&p, &mut ap);
        let pap: f64 = free.iter().map(|&i| p[i] * ap[i]).sum();
        if pap <= 0.0 {
            break;
        }
        let alpha = rz / pap;
        for &i in &free {
            u[i] += alpha * p[i];
            r[i] -= alpha * ap[i];
        }
        let rn: f64 = free.iter().map(|&i| r[i] * r[i]).sum::<f64>().sqrt();
        if rn <= 1e-10 * r0 {
            break;
        }
        for &i in &free {
            z[i] = r[i] * inv[i];
        }
        let rz2: f64 = free.iter().map(|&i| r[i] * z[i]).sum();
        let beta = rz2 / rz;
        rz = rz2;
        for &i in &free {
            p[i] = z[i] + beta * p[i];
        }
    }
    for v in &mut u {
        *v = v.max(0.0);
    }
    u
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_is_exact() {
        let idx = EdgeIndex::new(vec![([0.0, 0.0], [10.0, 0.0]), ([10.0, 0.0], [10.0, 10.0])]);
        let (d, q) = idx.nearest([4.0, 3.0]);
        assert!((d - 3.0).abs() < 1e-12 && q == [4.0, 0.0]);
        let (d, _) = idx.nearest([13.0, 14.0]);
        assert!((d - 5.0).abs() < 1e-12);
        let (d, _) = idx.nearest([-30.0, 40.0]);
        assert!((d - 50.0).abs() < 1e-12);
    }

    #[test]
    fn poisson_on_a_disk_matches_the_exact_solution() {
        // u = (R² - r²) / 4 on a disk of radius R
        let n = 128;
        let r = 1.0;
        let outer: Vec<P2> = (0..n).map(|i| {
            let a = i as f64 / n as f64 * std::f64::consts::TAU;
            [r * a.cos(), r * a.sin()]
        }).collect();
        let mut t = Tri2::from_region(&[outer]).expect("tri");
        let h = 0.05;
        for i in -25..=25 {
            for j in -25..=25 {
                let p = [i as f64 * h + (j % 2) as f64 * 0.5 * h, j as f64 * h * 0.866];
                if p[0].hypot(p[1]) < r - 0.6 * h {
                    t.insert(p, 0.3 * h);
                }
            }
        }
        let u = poisson(&t);
        let mut worst = 0.0f64;
        for (i, p) in t.pts.iter().enumerate() {
            let exact = (r * r - p[0] * p[0] - p[1] * p[1]) / 4.0;
            worst = worst.max((u[i] - exact.max(0.0)).abs());
        }
        assert!(worst < 2e-3, "max error {worst}");
    }
}
