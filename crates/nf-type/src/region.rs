//! Fill-rule resolution: turn overlapping, self-intersecting contours (as fonts and logos
//! draw them) into clean, simple regions (one outer boundary plus holes each) that cover
//! exactly the filled area under the nonzero or even-odd rule.
//!
//! Method: split every edge at every crossing, merge shared edges, find the winding number
//! on each side of every edge by ray casting, keep edges where filled meets empty, and link
//! them into loops (taking the sharpest right turn at each vertex so loops that only touch
//! at a point stay separate).

use crate::outline::{signed_area, FillRule, Shape, P2};
use std::collections::HashMap;

/// A simple region: counter-clockwise outer boundary and clockwise holes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Region {
    pub outer: Vec<P2>,
    pub holes: Vec<Vec<P2>>,
}

impl Region {
    pub fn area(&self) -> f64 {
        signed_area(&self.outer) + self.holes.iter().map(|h| signed_area(h)).sum::<f64>()
    }
    pub fn bbox(&self) -> (P2, P2) {
        let mut mn = [f64::MAX, f64::MAX];
        let mut mx = [f64::MIN, f64::MIN];
        for p in &self.outer {
            mn = [mn[0].min(p[0]), mn[1].min(p[1])];
            mx = [mx[0].max(p[0]), mx[1].max(p[1])];
        }
        (mn, mx)
    }
    /// All boundary loops (outer first).
    pub fn loops(&self) -> impl Iterator<Item = &Vec<P2>> {
        std::iter::once(&self.outer).chain(self.holes.iter())
    }
}

fn inside(w: i32, rule: FillRule) -> bool {
    match rule {
        FillRule::NonZero => w != 0,
        FillRule::EvenOdd => w % 2 != 0,
    }
}

struct Grid {
    min: P2,
    cell: f64,
    nx: usize,
    ny: usize,
    cells: Vec<Vec<u32>>,
}

impl Grid {
    fn new(min: P2, max: P2, n_items: usize) -> Grid {
        let w = (max[0] - min[0]).max(1e-12);
        let h = (max[1] - min[1]).max(1e-12);
        let target = (n_items as f64).sqrt().clamp(1.0, 512.0);
        let cell = (w.max(h) / target).max(1e-12);
        let nx = ((w / cell).ceil() as usize).clamp(1, 1024);
        let ny = ((h / cell).ceil() as usize).clamp(1, 1024);
        Grid { min, cell, nx, ny, cells: vec![Vec::new(); nx * ny] }
    }
    fn range(&self, a: P2, b: P2) -> (usize, usize, usize, usize) {
        let f = |v: f64, o: f64, n: usize| (((v - o) / self.cell).floor().max(0.0) as usize).min(n - 1);
        (
            f(a[0].min(b[0]), self.min[0], self.nx),
            f(a[0].max(b[0]), self.min[0], self.nx),
            f(a[1].min(b[1]), self.min[1], self.ny),
            f(a[1].max(b[1]), self.min[1], self.ny),
        )
    }
    fn insert(&mut self, i: u32, a: P2, b: P2) {
        let (x0, x1, y0, y1) = self.range(a, b);
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.cells[y * self.nx + x].push(i);
            }
        }
    }
}

fn seg_intersect(a: P2, b: P2, c: P2, d: P2, eps: f64) -> Vec<(f64, f64)> {
    // returns (t on ab, u on cd) pairs, including collinear overlap endpoints
    let r = [b[0] - a[0], b[1] - a[1]];
    let s = [d[0] - c[0], d[1] - c[1]];
    let den = r[0] * s[1] - r[1] * s[0];
    let qp = [c[0] - a[0], c[1] - a[1]];
    let rl2 = r[0] * r[0] + r[1] * r[1];
    let sl2 = s[0] * s[0] + s[1] * s[1];
    if rl2 < 1e-300 || sl2 < 1e-300 {
        return Vec::new();
    }
    let par = den.abs() <= 1e-12 * rl2.sqrt() * sl2.sqrt();
    if par {
        // collinear?
        let dist = (qp[0] * r[1] - qp[1] * r[0]).abs() / rl2.sqrt();
        if dist > eps {
            return Vec::new();
        }
        let mut out = Vec::new();
        let proj = |p: P2| ((p[0] - a[0]) * r[0] + (p[1] - a[1]) * r[1]) / rl2;
        let projc = |p: P2| ((p[0] - c[0]) * s[0] + (p[1] - c[1]) * s[1]) / sl2;
        for (p, uv) in [(c, 0.0), (d, 1.0)] {
            let t = proj(p);
            if t > 0.0 && t < 1.0 {
                out.push((t, uv));
            }
        }
        for (p, tv) in [(a, 0.0), (b, 1.0)] {
            let u = projc(p);
            if u > 0.0 && u < 1.0 {
                out.push((tv, u));
            }
        }
        return out;
    }
    let t = (qp[0] * s[1] - qp[1] * s[0]) / den;
    let u = (qp[0] * r[1] - qp[1] * r[0]) / den;
    let et = eps / rl2.sqrt();
    let eu = eps / sl2.sqrt();
    if t < -et || t > 1.0 + et || u < -eu || u > 1.0 + eu {
        return Vec::new();
    }
    vec![(t.clamp(0.0, 1.0), u.clamp(0.0, 1.0))]
}

/// Resolve `shape` under its fill rule into simple regions. Loops with an absolute area
/// below `min_area` are dropped.
pub fn resolve(shape: &Shape, min_area: f64) -> Vec<Region> {
    resolve_rule(&shape.contours, shape.fill, min_area)
}

/// Resolve contours under an explicit fill rule.
pub fn resolve_rule(contours: &[Vec<P2>], rule: FillRule, min_area: f64) -> Vec<Region> {
    // ---- input edges
    let mut mn = [f64::MAX, f64::MAX];
    let mut mx = [f64::MIN, f64::MIN];
    let mut edges: Vec<(P2, P2)> = Vec::new();
    for c in contours {
        if c.len() < 3 {
            continue;
        }
        for i in 0..c.len() {
            let (a, b) = (c[i], c[(i + 1) % c.len()]);
            if a == b {
                continue;
            }
            mn = [mn[0].min(a[0]), mn[1].min(a[1])];
            mx = [mx[0].max(a[0]), mx[1].max(a[1])];
            edges.push((a, b));
        }
    }
    if edges.is_empty() {
        return Vec::new();
    }
    let extent = (mx[0] - mn[0]).max(mx[1] - mn[1]).max(1e-12);
    let eps = extent * 1e-10;
    let snap = extent * 1e-9;
    let q = |p: P2| -> (i64, i64) { ((p[0] / snap).round() as i64, (p[1] / snap).round() as i64) };

    // ---- split at intersections
    let mut grid = Grid::new(mn, mx, edges.len());
    for (i, e) in edges.iter().enumerate() {
        grid.insert(i as u32, e.0, e.1);
    }
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); edges.len()];
    let mut seen: HashMap<(u32, u32), ()> = HashMap::new();
    for cell in &grid.cells {
        for (k, &i) in cell.iter().enumerate() {
            for &j in &cell[k + 1..] {
                let key = if i < j { (i, j) } else { (j, i) };
                if seen.insert(key, ()).is_some() {
                    continue;
                }
                let (a, b) = edges[i as usize];
                let (c, d) = edges[j as usize];
                if a[0].max(b[0]) + eps < c[0].min(d[0]) || c[0].max(d[0]) + eps < a[0].min(b[0]) || a[1].max(b[1]) + eps < c[1].min(d[1]) || c[1].max(d[1]) + eps < a[1].min(b[1]) {
                    continue;
                }
                for (t, u) in seg_intersect(a, b, c, d, eps) {
                    if t > 0.0 && t < 1.0 {
                        splits[i as usize].push(t);
                    }
                    if u > 0.0 && u < 1.0 {
                        splits[j as usize].push(u);
                    }
                }
            }
        }
    }
    drop(seen);

    // ---- vertices and merged edges with signed multiplicity
    let mut vid: HashMap<(i64, i64), u32> = HashMap::new();
    let mut verts: Vec<P2> = Vec::new();
    let mut get_v = |p: P2, verts: &mut Vec<P2>| -> u32 {
        let k = q(p);
        *vid.entry(k).or_insert_with(|| {
            verts.push(p);
            (verts.len() - 1) as u32
        })
    };
    let mut emap: HashMap<(u32, u32), i32> = HashMap::new();
    for (i, &(a, b)) in edges.iter().enumerate() {
        let mut ts = std::mem::take(&mut splits[i]);
        ts.push(0.0);
        ts.push(1.0);
        ts.sort_by(f64::total_cmp);
        let mut prev = get_v(a, &mut verts);
        for &t in &ts[1..] {
            let p = if t >= 1.0 { b } else { [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t] };
            let v = get_v(p, &mut verts);
            if v != prev {
                let (k, s) = if prev < v { ((prev, v), 1) } else { ((v, prev), -1) };
                *emap.entry(k).or_insert(0) += s;
                prev = v;
            }
        }
    }
    let und: Vec<((u32, u32), i32)> = emap.into_iter().filter(|e| e.1 != 0).collect();
    if und.is_empty() {
        return Vec::new();
    }

    // ---- winding on each side by ray casting (half-open rule), with a y-band index
    let segs: Vec<(P2, P2, i32)> = und.iter().map(|&((u, v), m)| (verts[u as usize], verts[v as usize], m)).collect();
    let bands = (segs.len() as f64).sqrt().ceil().clamp(1.0, 2048.0) as usize;
    let (y0, y1) = (mn[1] - snap, mx[1] + snap);
    let bh = ((y1 - y0) / bands as f64).max(1e-300);
    let band_of = |y: f64| (((y - y0) / bh).floor().max(0.0) as usize).min(bands - 1);
    let mut band: Vec<Vec<u32>> = vec![Vec::new(); bands];
    let (x0, x1) = (mn[0] - snap, mx[0] + snap);
    let cw = ((x1 - x0) / bands as f64).max(1e-300);
    let col_of = |x: f64| (((x - x0) / cw).floor().max(0.0) as usize).min(bands - 1);
    let mut col: Vec<Vec<u32>> = vec![Vec::new(); bands];
    for (i, s) in segs.iter().enumerate() {
        for b in &mut band[band_of(s.0[1].min(s.1[1]))..=band_of(s.0[1].max(s.1[1]))] {
            b.push(i as u32);
        }
        for c in &mut col[col_of(s.0[0].min(s.1[0]))..=col_of(s.0[0].max(s.1[0]))] {
            c.push(i as u32);
        }
    }
    // winding number at p, ignoring segment `skip`, by a ray in +x (or +y if `vertical`)
    let wind = |p: P2, skip: usize, vertical: bool| -> i32 {
        let mut w = 0i32;
        let (list, ax, ay) = if vertical { (&col[col_of(p[0])], 1usize, 0usize) } else { (&band[band_of(p[1])], 0usize, 1usize) };
        for &si in list.iter() {
            let si = si as usize;
            if si == skip {
                continue;
            }
            let (a, b, m) = segs[si];
            let (ay_, by_) = (a[ay], b[ay]);
            let up = ay_ <= p[ay] && by_ > p[ay];
            let down = by_ <= p[ay] && ay_ > p[ay];
            if !(up || down) {
                continue;
            }
            let x = a[ax] + (p[ay] - ay_) * (b[ax] - a[ax]) / (by_ - ay_);
            if x > p[ax] {
                // a→b crossing upward in the ray frame contributes +m
                let s = if up { m } else { -m };
                w += if vertical { -s } else { s };
            }
        }
        w
    };
    // each undirected (u<v, multiplicity m means m net traversals u→v) edge:
    // left of u→v has winding = right + m.
    let mut bnd: Vec<(u32, u32)> = Vec::new();
    for (i, &((u, v), m)) in und.iter().enumerate() {
        let (a, b) = (verts[u as usize], verts[v as usize]);
        let mid = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let vertical = dy.abs() < dx.abs() * 1e-3; // nearly horizontal edge: cast a vertical ray
        let w_ray = wind(mid, i, vertical);
        // the ray side: +x for horizontal rays (right of an upward edge), +y for vertical rays
        let (w_left, w_right) = if !vertical {
            if dy > 0.0 {
                (w_ray + m, w_ray) // +x side is the right side of an upward edge
            } else {
                (w_ray, w_ray - m) // +x side is the left side of a downward edge
            }
        } else if dx > 0.0 {
            (w_ray, w_ray - m) // +y side is the left side of a rightward edge
        } else {
            (w_ray + m, w_ray)
        };
        let (li, ri) = (inside(w_left, rule), inside(w_right, rule));
        if li && !ri {
            bnd.push((u, v));
        } else if ri && !li {
            bnd.push((v, u));
        }
    }

    // ---- link boundary edges into loops (filled side on the left)
    let mut out_edges: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, &(u, _)) in bnd.iter().enumerate() {
        out_edges.entry(u).or_default().push(i);
    }
    let mut used = vec![false; bnd.len()];
    let mut loops: Vec<Vec<P2>> = Vec::new();
    for start in 0..bnd.len() {
        if used[start] {
            continue;
        }
        let mut lp: Vec<P2> = Vec::new();
        let mut e = start;
        let mut guard = 0usize;
        loop {
            used[e] = true;
            let (u, v) = bnd[e];
            lp.push(verts[u as usize]);
            if v == bnd[start].0 {
                break;
            }
            // choose the outgoing edge at v that turns most to the right (clockwise first)
            let pu = verts[u as usize];
            let pv = verts[v as usize];
            let back = (pu[1] - pv[1]).atan2(pu[0] - pv[0]);
            let mut best: Option<(f64, usize)> = None;
            if let Some(cands) = out_edges.get(&v) {
                for &c in cands {
                    if used[c] && c != start {
                        continue;
                    }
                    let pw = verts[bnd[c].1 as usize];
                    let ang = (pw[1] - pv[1]).atan2(pw[0] - pv[0]);
                    // clockwise angle from the reversed incoming direction to the candidate
                    let mut d = back - ang;
                    while d <= 0.0 {
                        d += std::f64::consts::TAU;
                    }
                    while d > std::f64::consts::TAU {
                        d -= std::f64::consts::TAU;
                    }
                    if best.is_none_or(|b| d < b.0) {
                        best = Some((d, c));
                    }
                }
            }
            match best {
                Some((_, c)) if c == start => break,
                Some((_, c)) => e = c,
                None => break,
            }
            guard += 1;
            if guard > bnd.len() {
                break;
            }
        }
        // drop collinear points
        let mut clean: Vec<P2> = Vec::with_capacity(lp.len());
        let n = lp.len();
        for i in 0..n {
            let (a, b, c) = (lp[(i + n - 1) % n], lp[i], lp[(i + 1) % n]);
            let cr = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
            let l = ((c[0] - a[0]).powi(2) + (c[1] - a[1]).powi(2)).sqrt();
            if cr.abs() > eps * l.max(eps) || (b[0] - a[0]) * (c[0] - b[0]) + (b[1] - a[1]) * (c[1] - b[1]) < 0.0 {
                clean.push(b);
            }
        }
        if clean.len() >= 3 && signed_area(&clean).abs() > min_area.max(0.0) {
            loops.push(clean);
        }
    }

    // ---- outers and holes
    let mut outers: Vec<(f64, Region)> = Vec::new();
    let mut holes: Vec<Vec<P2>> = Vec::new();
    for l in loops {
        let a = signed_area(&l);
        if a > 0.0 {
            outers.push((a, Region { outer: l, holes: Vec::new() }));
        } else {
            holes.push(l);
        }
    }
    outers.sort_by(|a, b| a.0.total_cmp(&b.0));
    for h in holes {
        // the smallest outer containing a sample point of the hole
        let probe = hole_probe(&h);
        let target = outers.iter_mut().find(|(_, r)| point_in_poly(probe, &r.outer));
        match target {
            Some((_, r)) => r.holes.push(h),
            None => {
                // numerical orphan: keep as a region of its own reversed (should not happen)
                let mut o = h;
                o.reverse();
                outers.push((signed_area(&o), Region { outer: o, holes: Vec::new() }));
            }
        }
    }
    let mut regions: Vec<Region> = outers.into_iter().map(|o| o.1).collect();
    regions.sort_by(|a, b| {
        let (pa, pb) = (a.bbox().0, b.bbox().0);
        pa[0].total_cmp(&pb[0]).then(pa[1].total_cmp(&pb[1]))
    });
    regions
}

/// A point just inside the hole loop's filled side (to the left of its first long edge).
fn hole_probe(h: &[P2]) -> P2 {
    let n = h.len();
    let mut best = (0.0, 0usize);
    for i in 0..n {
        let (a, b) = (h[i], h[(i + 1) % n]);
        let l = (b[0] - a[0]).hypot(b[1] - a[1]);
        if l > best.0 {
            best = (l, i);
        }
    }
    let (a, b) = (h[best.1], h[(best.1 + 1) % n]);
    let m = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
    // holes are clockwise; their filled side (the solid around them) is on the left
    let l = best.0.max(1e-300);
    let nrm = [-(b[1] - a[1]) / l, (b[0] - a[0]) / l];
    let off = (l * 1e-4).max(1e-9);
    [m[0] + nrm[0] * off, m[1] + nrm[1] * off]
}

/// Even-odd point in polygon.
pub fn point_in_poly(p: P2, poly: &[P2]) -> bool {
    let mut c = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
        j = i;
    }
    c
}

/// Total filled area under a rule (after resolution).
pub fn filled_area(contours: &[Vec<P2>], rule: FillRule) -> f64 {
    resolve_rule(contours, rule, 0.0).iter().map(Region::area).sum()
}

/// True when even-odd filling would differ from nonzero (overlapping same-direction
/// contours, like Fraunces' "p" stem and bowl). Returns the area that even-odd would lose.
pub fn evenodd_loss(contours: &[Vec<P2>]) -> f64 {
    let nz = filled_area(contours, FillRule::NonZero);
    let eo = filled_area(contours, FillRule::EvenOdd);
    (nz - eo).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sq(x: f64, y: f64, s: f64) -> Vec<P2> {
        vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]]
    }

    #[test]
    fn overlapping_squares_nonzero_vs_evenodd() {
        let c = vec![sq(0.0, 0.0, 2.0), sq(1.0, 1.0, 2.0)];
        let nz = resolve_rule(&c, FillRule::NonZero, 0.0);
        assert_eq!(nz.len(), 1);
        assert_eq!(nz[0].holes.len(), 0);
        assert!((nz[0].area() - 7.0).abs() < 1e-9, "{}", nz[0].area());
        assert_eq!(nz[0].outer.len(), 8);
        let eo = resolve_rule(&c, FillRule::EvenOdd, 0.0);
        let a: f64 = eo.iter().map(Region::area).sum();
        assert!((a - 6.0).abs() < 1e-9, "{a}");
        assert!((evenodd_loss(&c) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn hole_and_island() {
        let mut hole = sq(1.0, 1.0, 4.0);
        hole.reverse();
        let c = vec![sq(0.0, 0.0, 6.0), hole, sq(2.0, 2.0, 2.0)];
        let r = resolve_rule(&c, FillRule::NonZero, 0.0);
        assert_eq!(r.len(), 2);
        let big = r.iter().find(|x| x.holes.len() == 1).expect("ring");
        assert!((big.area() - 20.0).abs() < 1e-9);
        let total: f64 = r.iter().map(Region::area).sum();
        assert!((total - 24.0).abs() < 1e-9);
    }

    #[test]
    fn same_direction_nested_is_one_region_under_nonzero() {
        // a glyph drawn as an outer plus a same-direction inner (no hole under nonzero)
        let c = vec![sq(0.0, 0.0, 6.0), sq(1.0, 1.0, 4.0)];
        let r = resolve_rule(&c, FillRule::NonZero, 0.0);
        assert_eq!(r.len(), 1);
        assert!(r[0].holes.is_empty());
        let e = resolve_rule(&c, FillRule::EvenOdd, 0.0);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].holes.len(), 1);
    }

    #[test]
    fn touching_at_a_corner_stays_two_loops() {
        let c = vec![sq(0.0, 0.0, 1.0), sq(1.0, 1.0, 1.0)];
        let r = resolve_rule(&c, FillRule::NonZero, 0.0);
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|x| x.outer.len() == 4));
    }

    #[test]
    fn self_intersecting_bowtie() {
        let c = vec![vec![[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0]]];
        let r = resolve_rule(&c, FillRule::NonZero, 0.0);
        let a: f64 = r.iter().map(Region::area).sum();
        assert_eq!(r.len(), 2);
        assert!((a - 2.0).abs() < 1e-9, "{a}");
    }
}
