//! 2D constrained Delaunay triangulation of polygons with holes.
//!
//! Ear clipping (holes joined by bridges) gives a first valid triangulation; Lawson flips
//! that never touch boundary edges make it constrained-Delaunay; interior points are then
//! inserted one by one (walk, split, legalize). Boundary edges are never split or flipped,
//! so the outline the caller passes in is kept exactly.

pub type P2 = [f64; 2];
pub const NONE: u32 = u32::MAX;

#[inline]
pub fn orient(a: P2, b: P2, c: P2) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn in_circle(a: P2, b: P2, c: P2, d: P2) -> f64 {
    let (adx, ady) = (a[0] - d[0], a[1] - d[1]);
    let (bdx, bdy) = (b[0] - d[0], b[1] - d[1]);
    let (cdx, cdy) = (c[0] - d[0], c[1] - d[1]);
    let ad = adx * adx + ady * ady;
    let bd = bdx * bdx + bdy * bdy;
    let cd = cdx * cdx + cdy * cdy;
    adx * (bdy * cd - bd * cdy) - ady * (bdx * cd - bd * cdx) + ad * (bdx * cdy - bdy * cdx)
}

fn seg_cross(a: P2, b: P2, c: P2, d: P2) -> bool {
    // proper or touching intersection of segments ab and cd (shared endpoints excluded by caller)
    let o1 = orient(a, b, c);
    let o2 = orient(a, b, d);
    let o3 = orient(c, d, a);
    let o4 = orient(c, d, b);
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0)) && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0)) {
        return true;
    }
    let on = |p: P2, q: P2, r: P2, o: f64| o == 0.0 && r[0] >= p[0].min(q[0]) && r[0] <= p[0].max(q[0]) && r[1] >= p[1].min(q[1]) && r[1] <= p[1].max(q[1]);
    on(a, b, c, o1) || on(a, b, d, o2) || on(c, d, a, o3) || on(c, d, b, o4)
}

/// A triangulation. `nbr[t][i]` is the triangle across the edge opposite vertex `i`
/// (`NONE` on the boundary). The first `n_boundary` points are the boundary points.
#[derive(Debug, Clone, Default)]
pub struct Tri2 {
    pub pts: Vec<P2>,
    pub tris: Vec<[u32; 3]>,
    pub nbr: Vec<[u32; 3]>,
    pub n_boundary: usize,
    last: u32,
}

impl Tri2 {
    /// Triangulate a region: `loops[0]` counter-clockwise outer boundary, the rest clockwise
    /// holes. Consecutive duplicate points must already be removed.
    pub fn from_region(loops: &[Vec<P2>]) -> Result<Tri2, String> {
        let mut pts: Vec<P2> = Vec::new();
        let mut rings: Vec<Vec<u32>> = Vec::new();
        for l in loops {
            if l.len() < 3 {
                continue;
            }
            let start = pts.len() as u32;
            pts.extend_from_slice(l);
            rings.push((start..start + l.len() as u32).collect());
        }
        if rings.is_empty() {
            return Err("region has no boundary".into());
        }
        let n_boundary = pts.len();
        let outer = rings.remove(0);
        let mut dup_of: Vec<u32> = (0..pts.len() as u32).collect();
        let poly = bridge_holes(&mut pts, &mut dup_of, outer, rings)?;
        let tris = ear_clip(&pts, &poly);
        // merge bridge duplicates back
        let tris: Vec<[u32; 3]> = tris.into_iter().map(|t| [dup_of[t[0] as usize], dup_of[t[1] as usize], dup_of[t[2] as usize]]).collect();
        pts.truncate(n_boundary);
        let mut tr = Tri2 { pts, tris, nbr: Vec::new(), n_boundary, last: 0 };
        tr.build_neighbours()?;
        tr.make_delaunay();
        Ok(tr)
    }

    fn build_neighbours(&mut self) -> Result<(), String> {
        let mut map: std::collections::HashMap<(u32, u32), (u32, u8)> = std::collections::HashMap::with_capacity(self.tris.len() * 3);
        self.nbr = vec![[NONE; 3]; self.tris.len()];
        for (t, tri) in self.tris.iter().enumerate() {
            for i in 0..3 {
                let (a, b) = (tri[(i + 1) % 3], tri[(i + 2) % 3]);
                if let Some(&(u, j)) = map.get(&(b, a)) {
                    self.nbr[t][i] = u;
                    self.nbr[u as usize][j as usize] = t as u32;
                } else if map.insert((a, b), (t as u32, i as u8)).is_some() {
                    return Err("triangulation produced a repeated edge (the outline touches itself)".into());
                }
            }
        }
        Ok(())
    }

    /// Flip every non-boundary edge that is not locally Delaunay, until none are left.
    pub fn make_delaunay(&mut self) {
        let mut stack: Vec<(u32, u8)> = Vec::new();
        for t in 0..self.tris.len() as u32 {
            for i in 0..3u8 {
                stack.push((t, i));
            }
        }
        let mut guard = 0usize;
        let limit = self.tris.len() * 60 + 1000;
        while let Some((t, i)) = stack.pop() {
            guard += 1;
            if guard > limit {
                break;
            }
            if let Some((t2, u2)) = self.flip_if_needed(t, i as usize) {
                for (tt, k) in [(t2, 0u8), (t2, 1), (t2, 2), (u2, 0), (u2, 1), (u2, 2)] {
                    stack.push((tt, k));
                }
            }
        }
    }

    /// Flip the edge opposite vertex `i` of `t` if it is not Delaunay and the quad is convex.
    fn flip_if_needed(&mut self, t: u32, i: usize) -> Option<(u32, u32)> {
        let u = self.nbr[t as usize][i];
        if u == NONE {
            return None;
        }
        let tv = self.tris[t as usize];
        let (p, a, b) = (tv[i], tv[(i + 1) % 3], tv[(i + 2) % 3]);
        let uv = self.tris[u as usize];
        let j = (0..3).find(|&k| self.nbr[u as usize][k] == t)?;
        let q = uv[j];
        let (pp, pa, pb, pq) = (self.pts[p as usize], self.pts[a as usize], self.pts[b as usize], self.pts[q as usize]);
        // degenerate (zero-area) triangles are always flipped away when the quad allows it
        let degenerate = orient(pp, pa, pb).abs() <= 1e-18 * (1.0 + pp[0].abs() + pp[1].abs()).powi(2);
        if !degenerate && in_circle(pp, pa, pb, pq) <= 0.0 {
            return None;
        }
        if orient(pp, pa, pq) <= 0.0 || orient(pp, pq, pb) <= 0.0 {
            return None;
        }
        self.flip(t, i, u, j);
        Some((t, u))
    }

    fn flip(&mut self, t: u32, i: usize, u: u32, j: usize) {
        let tv = self.tris[t as usize];
        let (p, a, b) = (tv[i], tv[(i + 1) % 3], tv[(i + 2) % 3]);
        let uv = self.tris[u as usize];
        let q = uv[j];
        let tn = self.nbr[t as usize];
        let un = self.nbr[u as usize];
        let t_opp_a = tn[(i + 1) % 3]; // across (b, p)
        let t_opp_b = tn[(i + 2) % 3]; // across (p, a)
        let u_opp_b = un[(j + 1) % 3]; // u = (q, b, a): across (a, q)
        let u_opp_a = un[(j + 2) % 3]; // across (q, b)
        // t' = (p, a, q), u' = (p, q, b)
        self.tris[t as usize] = [p, a, q];
        self.nbr[t as usize] = [u_opp_b, u, t_opp_b];
        self.tris[u as usize] = [p, q, b];
        self.nbr[u as usize] = [u_opp_a, t_opp_a, t];
        self.relink(u_opp_b, u, t);
        self.relink(t_opp_a, t, u);
    }

    fn relink(&mut self, x: u32, from: u32, to: u32) {
        if x == NONE {
            return;
        }
        for k in 0..3 {
            if self.nbr[x as usize][k] == from {
                self.nbr[x as usize][k] = to;
                return;
            }
        }
    }

    /// Find the triangle containing `p` by walking. `None` if `p` is outside.
    pub fn locate(&mut self, p: P2) -> Option<u32> {
        if self.tris.is_empty() {
            return None;
        }
        let mut t = self.last.min(self.tris.len() as u32 - 1);
        let mut steps = 0usize;
        let max_steps = self.tris.len() * 2 + 16;
        'walk: loop {
            steps += 1;
            if steps > max_steps {
                break;
            }
            let tv = self.tris[t as usize];
            for i in 0..3 {
                let a = self.pts[tv[(i + 1) % 3] as usize];
                let b = self.pts[tv[(i + 2) % 3] as usize];
                if orient(a, b, p) < 0.0 {
                    let n = self.nbr[t as usize][i];
                    if n == NONE {
                        break 'walk;
                    }
                    t = n;
                    continue 'walk;
                }
            }
            self.last = t;
            return Some(t);
        }
        // fallback: brute force (walks can fail across boundary notches)
        for (k, tv) in self.tris.iter().enumerate() {
            let (a, b, c) = (self.pts[tv[0] as usize], self.pts[tv[1] as usize], self.pts[tv[2] as usize]);
            if orient(a, b, p) >= 0.0 && orient(b, c, p) >= 0.0 && orient(c, a, p) >= 0.0 {
                self.last = k as u32;
                return Some(k as u32);
            }
        }
        None
    }

    /// Insert an interior point. Skipped (returns false) when it falls outside, on an edge,
    /// or closer than `min_dist` to an existing corner of its triangle.
    pub fn insert(&mut self, p: P2, min_dist: f64) -> bool {
        let Some(t) = self.locate(p) else { return false };
        let tv = self.tris[t as usize];
        let md2 = min_dist * min_dist;
        for &v in &tv {
            let q = self.pts[v as usize];
            if (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) < md2 {
                return false;
            }
        }
        let (a, b, c) = (tv[0], tv[1], tv[2]);
        let (pa, pb, pc) = (self.pts[a as usize], self.pts[b as usize], self.pts[c as usize]);
        let area = orient(pa, pb, pc);
        // refuse points that would make (near) zero-area triangles
        let eps = area.abs() * 1e-6;
        if orient(pa, pb, p) <= eps || orient(pb, pc, p) <= eps || orient(pc, pa, p) <= eps {
            return false;
        }
        let pi = self.pts.len() as u32;
        self.pts.push(p);
        let n = self.nbr[t as usize];
        let t1 = self.tris.len() as u32;
        let t2 = t1 + 1;
        self.tris[t as usize] = [a, b, pi];
        self.nbr[t as usize] = [t1, t2, n[2]];
        self.tris.push([b, c, pi]);
        self.nbr.push([t2, t, n[0]]);
        self.tris.push([c, a, pi]);
        self.nbr.push([t, t1, n[1]]);
        self.relink(n[0], t, t1);
        self.relink(n[1], t, t2);
        let mut stack = vec![(t, 2usize), (t1, 2), (t2, 2)];
        let mut guard = 0;
        while let Some((tt, i)) = stack.pop() {
            guard += 1;
            if guard > 10_000 {
                break;
            }
            // the new point is vertex i of tt; legalize the edge opposite it
            if let Some((x, y)) = self.flip_if_needed(tt, i) {
                // after flip both triangles start with the new point: legalize their far edges
                stack.push((x, 0));
                stack.push((y, 0));
            }
        }
        true
    }

    /// Edges on the boundary, oriented with the region on their left.
    pub fn boundary_edges(&self) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for (t, tv) in self.tris.iter().enumerate() {
            for i in 0..3 {
                if self.nbr[t][i] == NONE {
                    out.push((tv[(i + 1) % 3], tv[(i + 2) % 3]));
                }
            }
        }
        out
    }

    pub fn area(&self) -> f64 {
        self.tris.iter().map(|t| 0.5 * orient(self.pts[t[0] as usize], self.pts[t[1] as usize], self.pts[t[2] as usize])).sum()
    }

    pub fn min_angle_deg(&self) -> f64 {
        let mut m = 180.0f64;
        for t in &self.tris {
            let p = [self.pts[t[0] as usize], self.pts[t[1] as usize], self.pts[t[2] as usize]];
            for i in 0..3 {
                let (a, b, c) = (p[i], p[(i + 1) % 3], p[(i + 2) % 3]);
                let u = [b[0] - a[0], b[1] - a[1]];
                let v = [c[0] - a[0], c[1] - a[1]];
                let cos = (u[0] * v[0] + u[1] * v[1]) / ((u[0].hypot(u[1]) * v[0].hypot(v[1])).max(1e-300));
                m = m.min(cos.clamp(-1.0, 1.0).acos().to_degrees());
            }
        }
        m
    }
}

/// Join holes into the outer ring with zero-width bridges to the nearest visible vertex.
fn bridge_holes(pts: &mut Vec<P2>, dup_of: &mut Vec<u32>, outer: Vec<u32>, mut holes: Vec<Vec<u32>>) -> Result<Vec<u32>, String> {
    let mut poly = outer;
    // rightmost holes first
    let max_x = |h: &Vec<u32>, pts: &Vec<P2>| h.iter().map(|&i| pts[i as usize][0]).fold(f64::MIN, f64::max);
    holes.sort_by(|a, b| max_x(b, pts).total_cmp(&max_x(a, pts)));
    for hi in 0..holes.len() {
        let hole = holes[hi].clone();
        // hole vertex with the largest x (ties: largest y)
        let mpos = (0..hole.len())
            .max_by(|&a, &b| {
                let (pa, pb) = (pts[hole[a] as usize], pts[hole[b] as usize]);
                pa[0].total_cmp(&pb[0]).then(pa[1].total_cmp(&pb[1]))
            })
            .unwrap_or(0);
        let m = hole[mpos];
        let pm = pts[m as usize];
        // candidate polygon vertices sorted by distance, preferring those to the right
        let mut cand: Vec<(bool, f64, usize)> = poly
            .iter()
            .enumerate()
            .map(|(k, &v)| {
                let p = pts[v as usize];
                (p[0] < pm[0], (p[0] - pm[0]).powi(2) + (p[1] - pm[1]).powi(2), k)
            })
            .collect();
        cand.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut chosen: Option<usize> = None;
        let n = poly.len();
        for &(_, _, k) in &cand {
            let v = poly[k];
            let pv = pts[v as usize];
            if pv == pm {
                continue;
            }
            // locally inside the polygon at v
            let prev = pts[poly[(k + n - 1) % n] as usize];
            let next = pts[poly[(k + 1) % n] as usize];
            let inside = if orient(prev, pv, next) >= 0.0 {
                orient(prev, pv, pm) >= 0.0 && orient(pv, next, pm) >= 0.0
            } else {
                orient(prev, pv, pm) >= 0.0 || orient(pv, next, pm) >= 0.0
            };
            if !inside {
                continue;
            }
            // locally outside the hole at m (holes are clockwise: solid is on their left)
            let hp = pts[hole[(mpos + hole.len() - 1) % hole.len()] as usize];
            let hn = pts[hole[(mpos + 1) % hole.len()] as usize];
            let outside = if orient(hp, pm, hn) >= 0.0 {
                orient(hp, pm, pv) >= 0.0 && orient(pm, hn, pv) >= 0.0
            } else {
                orient(hp, pm, pv) >= 0.0 || orient(pm, hn, pv) >= 0.0
            };
            if !outside {
                continue;
            }
            // the bridge must not cross the polygon, this hole or any hole not yet joined
            let crosses_ring = |ring: &[u32], skip: u32| -> bool {
                let rn = ring.len();
                for e in 0..rn {
                    let (a, b) = (ring[e], ring[(e + 1) % rn]);
                    let (qa, qb) = (pts[a as usize], pts[b as usize]);
                    if a == skip || b == skip || qa == pv || qb == pv || qa == pm || qb == pm {
                        continue;
                    }
                    if seg_cross(pm, pv, qa, qb) {
                        return true;
                    }
                }
                false
            };
            if crosses_ring(&poly, v) || crosses_ring(&hole, m) || holes[hi + 1..].iter().any(|h| crosses_ring(h, NONE)) {
                continue;
            }
            chosen = Some(k);
            break;
        }
        let k = chosen.ok_or("could not connect a hole to its outline (overlapping or touching contours?)")?;
        let v = poly[k];
        // splice: ..., v, m, hole..., m', v', ...
        let mut seq: Vec<u32> = Vec::with_capacity(hole.len() + 2);
        for s in 0..hole.len() {
            seq.push(hole[(mpos + s) % hole.len()]);
        }
        let m2 = pts.len() as u32;
        pts.push(pm);
        dup_of.push(m);
        let v2 = pts.len() as u32;
        pts.push(pts[v as usize]);
        dup_of.push(dup_of[v as usize]);
        seq.push(m2);
        seq.push(v2);
        let mut np = Vec::with_capacity(poly.len() + seq.len());
        np.extend_from_slice(&poly[..=k]);
        np.extend_from_slice(&seq);
        np.extend_from_slice(&poly[k + 1..]);
        poly = np;
    }
    Ok(poly)
}

/// Ear clipping of a simple counter-clockwise polygon (may contain zero-width bridges).
fn ear_clip(pts: &[P2], poly: &[u32]) -> Vec<[u32; 3]> {
    let n = poly.len();
    let mut out = Vec::with_capacity(n.saturating_sub(2));
    if n < 3 {
        return out;
    }
    let mut prev: Vec<usize> = (0..n).map(|i| (i + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|i| (i + 1) % n).collect();
    let mut alive = n;
    let p = |k: usize| pts[poly[k] as usize];
    let is_ear = |k: usize, prev: &[usize], next: &[usize], strict: bool| -> bool {
        let (a, b, c) = (p(prev[k]), p(k), p(next[k]));
        let o = orient(a, b, c);
        if o <= 0.0 {
            return false;
        }
        if !strict {
            return true;
        }
        let (minx, maxx) = (a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
        let (miny, maxy) = (a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]));
        let mut q = next[next[k]];
        while q != prev[k] {
            let x = p(q);
            if x[0] >= minx && x[0] <= maxx && x[1] >= miny && x[1] <= maxy && x != a && x != b && x != c {
                // reflex-or-not, any vertex inside or on the triangle blocks the ear
                if orient(a, b, x) >= 0.0 && orient(b, c, x) >= 0.0 && orient(c, a, x) >= 0.0 {
                    return false;
                }
            }
            q = next[q];
        }
        true
    };
    let mut k = 0usize;
    let mut since = 0usize;
    let mut strict = true;
    while alive > 3 {
        if is_ear(k, &prev, &next, strict) {
            out.push([poly[prev[k]], poly[k], poly[next[k]]]);
            let (pk, nk) = (prev[k], next[k]);
            next[pk] = nk;
            prev[nk] = pk;
            alive -= 1;
            k = nk;
            since = 0;
            strict = true;
            continue;
        }
        k = next[k];
        since += 1;
        if since > alive {
            if strict {
                strict = false;
                since = 0;
            } else {
                // only degenerate (collinear) vertices remain: drop one into a flat triangle,
                // which the Delaunay flips then remove
                out.push([poly[prev[k]], poly[k], poly[next[k]]]);
                let (pk, nk) = (prev[k], next[k]);
                next[pk] = nk;
                prev[nk] = pk;
                alive -= 1;
                k = nk;
                since = 0;
                strict = true;
            }
        }
    }
    out.push([poly[prev[k]], poly[k], poly[next[k]]]);
    out
}

#[cfg(test)]
pub fn poly_area(p: &[P2]) -> f64 {
    let n = p.len();
    (0..n).map(|i| p[i][0] * p[(i + 1) % n][1] - p[(i + 1) % n][0] * p[i][1]).sum::<f64>() * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f64, y: f64, s: f64, ccw: bool) -> Vec<P2> {
        let mut v = vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]];
        if !ccw {
            v.reverse();
        }
        v
    }

    fn check(t: &Tri2, expected_area: f64) {
        assert!((t.area() - expected_area).abs() < 1e-9 * expected_area.max(1.0), "area {} vs {}", t.area(), expected_area);
        for tv in &t.tris {
            let a = orient(t.pts[tv[0] as usize], t.pts[tv[1] as usize], t.pts[tv[2] as usize]);
            assert!(a > 0.0, "non-positive triangle {tv:?} {a}");
        }
        // every interior edge appears twice in opposite directions; boundary length matches
        for (ti, n) in t.nbr.iter().enumerate() {
            for (i, &u) in n.iter().enumerate() {
                if u != NONE {
                    assert!(t.nbr[u as usize].contains(&(ti as u32)), "asymmetric neighbours");
                    let tv = t.tris[ti];
                    let (a, b) = (tv[(i + 1) % 3], tv[(i + 2) % 3]);
                    let uv = t.tris[u as usize];
                    assert!(uv.contains(&a) && uv.contains(&b));
                }
            }
        }
    }

    #[test]
    fn square_with_two_holes_and_points() {
        let loops = vec![square(0.0, 0.0, 10.0, true), square(2.0, 2.0, 2.0, false), square(6.0, 5.0, 2.0, false)];
        let mut t = Tri2::from_region(&loops).expect("tri");
        check(&t, 100.0 - 8.0);
        assert_eq!(t.boundary_edges().len(), 12);
        let mut inserted = 0;
        for i in 0..20 {
            for j in 0..20 {
                if t.insert([0.25 + i as f64 * 0.5, 0.25 + j as f64 * 0.5], 0.1) {
                    inserted += 1;
                }
            }
        }
        assert!(inserted > 250, "{inserted}");
        check(&t, 92.0);
        assert_eq!(t.boundary_edges().len(), 12);
        // long unsplit boundary edges make thin triangles here; callers resample the outline first
        assert!(t.min_angle_deg() > 0.0);
    }

    #[test]
    fn collinear_boundary_points_and_concave_comb() {
        // a comb with many collinear points along its base
        let mut outer: Vec<P2> = (0..=20).map(|i| [i as f64, 0.0]).collect();
        for k in (0..5).rev() {
            let x = k as f64 * 4.0;
            outer.push([x + 4.0, 5.0]);
            outer.push([x + 3.0, 5.0]);
            outer.push([x + 3.0, 1.0]);
            outer.push([x + 1.0, 1.0]);
            outer.push([x + 1.0, 5.0]);
            outer.push([x, 5.0]);
        }
        outer.dedup();
        if outer.first() == outer.last() {
            outer.pop();
        }
        let area = crate::tri::poly_area(&outer);
        assert!(area > 0.0);
        let t = Tri2::from_region(&[outer]).expect("tri");
        check(&t, area);
    }
}
