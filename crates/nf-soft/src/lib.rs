//! # nf-soft — Sculta NF soft shapes
//!
//! Turn clean 2D regions (outer boundary + holes, e.g. from `nf-type`) into watertight Sculta
//! meshes with a hand-made look:
//!
//! - [`puff`]: inflate an outline like a pillow or clay letter. The height comes from the
//!   Poisson "membrane" field (∇²u = -1, u = 0 on the outline), so every stroke swells in
//!   proportion to its own width and stems meet bowls without a crease.
//! - [`round_extrude`]: flat top and bottom with a true round (or chamfer, cove, ogee) of
//!   radius `r` on the edges, driven by the exact distance to the outline. Thin parts close
//!   early, so the radius is limited locally instead of everywhere.
//! - [`pillow`]: `round_extrude` whose top and bottom also bulge slightly (toast, soap).
//!
//! All three mesh each region with the same constrained Delaunay mesher ([`tri::Tri2`]):
//! the outline is kept exactly, boundary-aligned layers capture the steep edge, and an
//! interior lattice fills the rest.

pub mod field;
pub mod tri;

use field::{poisson, EdgeIndex};
use sculta_core::math::Vec3;
use sculta_core::mesh::PolyMesh;
use tri::{Tri2, P2};

/// A 2D region: counter-clockwise outer loop and clockwise holes (as `nf_type::Region`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Region2 {
    pub outer: Vec<P2>,
    pub holes: Vec<Vec<P2>>,
}

/// Cross-section shape of [`puff`].
#[derive(Debug, Clone, PartialEq)]
pub enum Profile {
    /// Circular cross-section on every stroke.
    Round,
    /// Fuller shoulders, like soft clay (superellipse, n = 3).
    Soft,
    /// Flatter top and steeper sides (superellipse, n = 4).
    Cushion,
    /// A single gentle peak (parabolic).
    Dome,
    /// Custom: (t, h) points, t = normalized distance in from the edge (0..1), h = 0..1.
    Points(Vec<(f64, f64)>),
}

impl Profile {
    pub fn parse(s: &str) -> Result<Profile, String> {
        match s {
            "round" | "circle" => Ok(Profile::Round),
            "soft" => Ok(Profile::Soft),
            "cushion" => Ok(Profile::Cushion),
            "dome" => Ok(Profile::Dome),
            _ => Err(format!("unknown puff profile `{s}` (use round, soft, cushion, dome or a list of (t, h) points)")),
        }
    }

    /// Height (0..1) at normalized membrane coordinate s = sqrt(u / u_max) (0 at the edge).
    pub fn eval(&self, s: f64) -> f64 {
        let s = s.clamp(0.0, 1.0);
        let superellipse = |n: f64| (1.0 - (1.0 - s * s).powf(n / 2.0)).max(0.0).powf(1.0 / n);
        match self {
            Profile::Round => s,
            Profile::Soft => superellipse(3.0),
            Profile::Cushion => superellipse(4.0),
            Profile::Dome => s * s,
            Profile::Points(pts) => {
                // t: distance in from the edge for a strip, 1 - |x/w| = 1 - sqrt(1 - s²)
                let t = 1.0 - (1.0 - s * s).max(0.0).sqrt();
                piecewise(pts, t)
            }
        }
    }
}

fn piecewise(pts: &[(f64, f64)], t: f64) -> f64 {
    if pts.is_empty() {
        return t;
    }
    if t <= pts[0].0 {
        return pts[0].1;
    }
    for w in pts.windows(2) {
        if t <= w[1].0 {
            let span = w[1].0 - w[0].0;
            return if span <= 0.0 { w[1].1 } else { w[0].1 + (w[1].1 - w[0].1) * (t - w[0].0) / span };
        }
    }
    pts[pts.len() - 1].1
}

/// Edge shape of [`round_extrude`].
#[derive(Debug, Clone, PartialEq)]
pub enum EdgeProfile {
    Circle,
    Chamfer,
    Cove,
    Ogee,
    /// (t, h) points: t = distance in from the edge / r, h = rise / r, both 0..1.
    Points(Vec<(f64, f64)>),
}

impl EdgeProfile {
    pub fn parse(s: &str) -> Result<EdgeProfile, String> {
        match s {
            "circle" | "round" => Ok(EdgeProfile::Circle),
            "chamfer" => Ok(EdgeProfile::Chamfer),
            "cove" => Ok(EdgeProfile::Cove),
            "ogee" => Ok(EdgeProfile::Ogee),
            _ => Err(format!("unknown edge profile `{s}` (use circle, chamfer, cove, ogee or a list of (t, h) points)")),
        }
    }
    /// Rise (0..1 of r) at distance d/r = t (0..1) in from the edge.
    pub fn eval(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            EdgeProfile::Circle => (1.0 - (1.0 - t) * (1.0 - t)).max(0.0).sqrt(),
            EdgeProfile::Chamfer => t,
            EdgeProfile::Cove => 1.0 - (1.0 - t * t).max(0.0).sqrt(),
            EdgeProfile::Ogee => 0.5 - 0.5 * (std::f64::consts::PI * t).cos(),
            EdgeProfile::Points(p) => piecewise(p, t),
        }
    }
    fn hard_edges(&self) -> bool {
        matches!(self, EdgeProfile::Chamfer)
    }
}

/// Which sides get the shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sides {
    /// Mirrored above and below z = 0.
    #[default]
    Both,
    /// Shaped top, flat back at z = 0 (things that sit on a wall or the floor).
    Top,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PuffOptions {
    /// Height of the swell at the thickest stroke, per side. Default: 0.4 × the shape's
    /// thickest stroke width (2 × max inscribed radius)... clamped to the shape size.
    pub depth: Option<f64>,
    /// Height of the straight side wall before the curve starts (per side). Default 0.1 × depth.
    pub edge: Option<f64>,
    pub profile: Profile,
    /// Mesh spacing in model units. Default: size / 80.
    pub res: Option<f64>,
    pub sides: Sides,
    /// Taubin smoothing passes on the heights. 0 by default: the exact fields need none, and
    /// umbrella smoothing over the stretched edge rows adds wrinkles rather than removing them.
    pub smooth: usize,
    /// Share the inflation scale across calls (e.g. all letters of a word): the membrane
    /// value that maps to full `depth`. `None` = this shape's own maximum.
    pub u_ref: Option<f64>,
}

impl Default for PuffOptions {
    fn default() -> Self {
        PuffOptions { depth: None, edge: None, profile: Profile::Round, res: None, sides: Sides::Both, smooth: 0, u_ref: None }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoundOptions {
    /// Total thickness.
    pub depth: f64,
    /// Edge radius (clamped to the half thickness, or the thickness when `top_only`).
    pub r: f64,
    /// Rings across the round.
    pub segs: usize,
    pub profile: EdgeProfile,
    /// Round only the top edge; the bottom is flat and the wall goes down to z = 0.
    pub top_only: bool,
    /// Mesh spacing away from the edges. Default: size / 40.
    pub res: Option<f64>,
    /// Extra bulge of the top (and bottom) faces: 0 for `round_extrude`.
    pub bulge: f64,
}

impl Default for RoundOptions {
    fn default() -> Self {
        RoundOptions { depth: 0.2, r: 0.04, segs: 5, profile: EdgeProfile::Circle, top_only: false, res: None, bulge: 0.0 }
    }
}

/// What a soft-shape build did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SoftReport {
    pub regions: usize,
    pub vertices: usize,
    pub triangles: usize,
    pub res: f64,
    /// Smallest triangle angle in the 2D mesh (quality; > 20° is good).
    pub min_angle_deg: f64,
    /// Largest membrane value (use as `u_ref` to match other shapes).
    pub u_max: f64,
    pub depth: f64,
    pub notes: Vec<String>,
}

/// One meshed region with its fields.
pub struct Field2 {
    pub tri: Tri2,
    /// Exact distance to the outline per vertex.
    pub dist: Vec<f64>,
    /// Membrane value per vertex (empty if not computed).
    pub u: Vec<f64>,
}

fn region_extent(regions: &[Region2]) -> (P2, P2) {
    let mut mn = [f64::MAX; 2];
    let mut mx = [f64::MIN; 2];
    for p in regions.iter().flat_map(|r| r.outer.iter()) {
        mn = [mn[0].min(p[0]), mn[1].min(p[1])];
        mx = [mx[0].max(p[0]), mx[1].max(p[1])];
    }
    (mn, mx)
}

fn signed_area(c: &[P2]) -> f64 {
    let n = c.len();
    (0..n).map(|i| c[i][0] * c[(i + 1) % n][1] - c[(i + 1) % n][0] * c[i][1]).sum::<f64>() * 0.5
}

/// Split long edges so no boundary edge is longer than `max_len`; drop near-duplicates.
fn resample(l: &[P2], max_len: f64, eps: f64) -> Vec<P2> {
    let n = l.len();
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let (a, b) = (l[i], l[(i + 1) % n]);
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if len <= eps {
            continue;
        }
        out.push(a);
        let k = (len / max_len).ceil() as usize;
        for j in 1..k {
            let t = j as f64 / k as f64;
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
        }
    }
    out
}

/// Mesh one region: boundary resampled to `bspace`, layers at `layers` offsets in from the
/// edge, then an interior hex lattice of spacing `inner` where the distance exceeds `inner_from`.
fn mesh_region(r: &Region2, bspace: f64, layers: &[f64], inner: f64, inner_from: f64, eps: f64) -> Result<Field2, String> {
    let mut loops: Vec<Vec<P2>> = Vec::new();
    let mut outer = resample(&r.outer, bspace, eps);
    if signed_area(&outer) < 0.0 {
        outer.reverse();
    }
    if outer.len() < 3 {
        return Err("outline is too small to mesh".into());
    }
    loops.push(outer);
    for h in &r.holes {
        let mut h = resample(h, bspace, eps);
        if h.len() < 3 {
            continue;
        }
        if signed_area(&h) > 0.0 {
            h.reverse();
        }
        loops.push(h);
    }
    let segs: Vec<(P2, P2)> = loops.iter().flat_map(|l| (0..l.len()).map(move |i| (l[i], l[(i + 1) % l.len()]))).collect();
    let index = EdgeIndex::new(segs);
    let mut tri = Tri2::from_region(&loops)?;
    // boundary-aligned layers
    let mut grid: std::collections::HashMap<(i64, i64, usize), Vec<P2>> = std::collections::HashMap::new();
    let cell = bspace.max(eps);
    for (li, &dk) in layers.iter().enumerate() {
        for l in &loops {
            let n = l.len();
            for i in 0..n {
                let (a, b, c) = (l[(i + n - 1) % n], l[i], l[(i + 1) % n]);
                let e1 = [b[0] - a[0], b[1] - a[1]];
                let e2 = [c[0] - b[0], c[1] - b[1]];
                let n1 = [-e1[1], e1[0]];
                let n2 = [-e2[1], e2[0]];
                let l1 = n1[0].hypot(n1[1]).max(1e-300);
                let l2 = n2[0].hypot(n2[1]).max(1e-300);
                let mut nv = [n1[0] / l1 + n2[0] / l2, n1[1] / l1 + n2[1] / l2];
                let ln = nv[0].hypot(nv[1]);
                if ln < 1e-9 {
                    continue;
                }
                nv = [nv[0] / ln, nv[1] / ln];
                let q = [b[0] + nv[0] * dk, b[1] + nv[1] * dk];
                let (d, _) = index.nearest(q);
                if (d - dk).abs() > 0.2 * dk {
                    continue; // too close to another part of the outline, or across it
                }
                let key = ((q[0] / cell).floor() as i64, (q[1] / cell).floor() as i64);
                let min_sep = 0.45 * bspace;
                let mut crowded = false;
                'look: for dy in -1..=1 {
                    for dx in -1..=1 {
                        if let Some(v) = grid.get(&(key.0 + dx, key.1 + dy, li)) {
                            if v.iter().any(|p| (p[0] - q[0]).hypot(p[1] - q[1]) < min_sep) {
                                crowded = true;
                                break 'look;
                            }
                        }
                    }
                }
                if crowded {
                    continue;
                }
                if tri.insert(q, 0.3 * dk.min(bspace)) {
                    grid.entry((key.0, key.1, li)).or_default().push(q);
                }
            }
        }
    }
    // interior lattice
    let (mn, mx) = region_extent(std::slice::from_ref(r));
    let dy = inner * 0.866_025_403_784;
    let rows = ((mx[1] - mn[1]) / dy).ceil() as i64 + 1;
    let cols = ((mx[0] - mn[0]) / inner).ceil() as i64 + 2;
    for j in 0..rows {
        let y = mn[1] + (j as f64 + 0.5) * dy;
        for i in 0..cols {
            let x = mn[0] + (i as f64 + if j % 2 == 0 { 0.25 } else { 0.75 }) * inner;
            let (d, _) = index.nearest([x, y]);
            if d >= inner_from && crate::field_inside(&loops, [x, y]) {
                tri.insert([x, y], 0.35 * inner);
            }
        }
    }
    let dist: Vec<f64> = tri.pts.iter().enumerate().map(|(i, &p)| if i < tri.n_boundary { 0.0 } else { index.nearest(p).0 }).collect();
    Ok(Field2 { tri, dist, u: Vec::new() })
}

fn field_inside(loops: &[Vec<P2>], p: P2) -> bool {
    let mut w = 0i32;
    for l in loops {
        let n = l.len();
        for i in 0..n {
            let (a, b) = (l[i], l[(i + 1) % n]);
            if a[1] <= p[1] {
                if b[1] > p[1] && tri::orient(a, b, p) > 0.0 {
                    w += 1;
                }
            } else if b[1] <= p[1] && tri::orient(a, b, p) < 0.0 {
                w -= 1;
            }
        }
    }
    w != 0
}

fn taubin(tri: &Tri2, z: &mut [f64], fixed: &[bool], passes: usize) {
    if passes == 0 {
        return;
    }
    let n = tri.pts.len();
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); n];
    for t in &tri.tris {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            if !adj[a as usize].contains(&b) {
                adj[a as usize].push(b);
            }
            if !adj[b as usize].contains(&a) {
                adj[b as usize].push(a);
            }
        }
    }
    for _ in 0..passes {
        for &f in &[0.5f64, -0.53] {
            let old = z.to_vec();
            for i in 0..n {
                if fixed[i] || adj[i].is_empty() {
                    continue;
                }
                let avg = adj[i].iter().map(|&j| old[j as usize]).sum::<f64>() / adj[i].len() as f64;
                z[i] = old[i] + f * (avg - old[i]);
            }
        }
    }
}

/// Mesh regions for [`puff`], returning the fields (so several shapes can share `u_ref`).
pub fn puff_fields(regions: &[Region2], opts: &PuffOptions) -> Result<(Vec<Field2>, f64), String> {
    let (mn, mx) = region_extent(regions);
    let size = (mx[0] - mn[0]).max(mx[1] - mn[1]);
    if !(size.is_finite() && size > 0.0) {
        return Err("puff: the outline is empty".into());
    }
    let res = opts.res.unwrap_or(size / 80.0).max(size * 1e-4);
    // rows packed toward the edge, where the swell is steepest
    let layers = [0.02 * res, 0.07 * res, 0.15 * res, 0.27 * res, 0.43 * res, 0.63 * res, 0.86 * res];
    let mut fields = Vec::new();
    for r in regions {
        let mut f = mesh_region(r, 0.5 * res, &layers, res, 1.15 * res, size * 1e-9)?;
        f.u = poisson(&f.tri);
        fields.push(f);
    }
    Ok((fields, res))
}

/// Inflate regions into a closed, smooth solid (z up, centred on z = 0 unless `sides=Top`).
pub fn puff(regions: &[Region2], opts: &PuffOptions, op_id: u32) -> Result<(PolyMesh, SoftReport), String> {
    let (fields, res) = puff_fields(regions, opts)?;
    puff_from_fields(&fields, res, opts, op_id)
}

/// Second half of [`puff`]: heights and mesh from prepared fields.
pub fn puff_from_fields(fields: &[Field2], res: f64, opts: &PuffOptions, op_id: u32) -> Result<(PolyMesh, SoftReport), String> {
    let u_max = fields.iter().flat_map(|f| f.u.iter().copied()).fold(0.0f64, f64::max);
    if u_max <= 0.0 {
        return Err("puff: the outline encloses no area".into());
    }
    let u_ref = opts.u_ref.unwrap_or(u_max).max(1e-300);
    // thickest stroke half-width ≈ sqrt(2 u_max) (exact for a long strip), disk: sqrt(4 u_max)
    let half_width = (2.0 * u_ref).sqrt();
    let depth = opts.depth.unwrap_or(0.8 * half_width);
    let edge = opts.edge.unwrap_or(0.1 * depth).max(0.0);
    if !(depth.is_finite() && depth >= 0.0) {
        return Err("puff: depth must be a positive number".into());
    }
    let mut report = SoftReport { regions: fields.len(), res, u_max, depth, min_angle_deg: 180.0, ..Default::default() };
    let mut parts = Vec::new();
    for f in fields {
        let n = f.tri.pts.len();
        let mut fixed = vec![false; n];
        for (a, b) in f.tri.boundary_edges() {
            fixed[a as usize] = true;
            fixed[b as usize] = true;
        }
        let mut top: Vec<f64> = (0..n).map(|i| if fixed[i] { edge } else { edge + depth * opts.profile.eval((f.u[i] / u_ref).sqrt()) }).collect();
        taubin(&f.tri, &mut top, &fixed, opts.smooth);
        let bottom: Vec<f64> = match opts.sides {
            Sides::Both => top.iter().map(|z| -z).collect(),
            Sides::Top => vec![0.0; n],
        };
        report.min_angle_deg = report.min_angle_deg.min(f.tri.min_angle_deg());
        parts.push((&f.tri, top, bottom));
    }
    if opts.u_ref.is_some_and(|r| u_max > r * 1.0001) {
        report.notes.push(format!("this shape is thicker than the shared reference; its top is clipped at depth {depth:.4}"));
    }
    let mesh = assemble(&parts, op_id, 75.0);
    report.vertices = mesh.verts.len();
    report.triangles = mesh.faces.len();
    Ok((mesh, report))
}

/// Extrude regions with rounded (or chamfered, coved, ogee) edges; see [`RoundOptions`].
pub fn round_extrude(regions: &[Region2], opts: &RoundOptions, op_id: u32) -> Result<(PolyMesh, SoftReport), String> {
    let (mn, mx) = region_extent(regions);
    let size = (mx[0] - mn[0]).max(mx[1] - mn[1]);
    if !(size.is_finite() && size > 0.0) {
        return Err("round_extrude: the outline is empty".into());
    }
    if !(opts.depth.is_finite() && opts.depth > 0.0) {
        return Err("round_extrude: depth must be a positive number".into());
    }
    let mut report = SoftReport { regions: regions.len(), depth: opts.depth, min_angle_deg: 180.0, ..Default::default() };
    let h = if opts.top_only { opts.depth } else { opts.depth / 2.0 } - opts.bulge.max(0.0);
    if h <= 0.0 {
        return Err("round_extrude: bulge must be smaller than the half depth".into());
    }
    let mut r = opts.r.max(0.0);
    if r > h {
        report.notes.push(format!("radius {r} is larger than the {} {h}; clamped", if opts.top_only { "depth" } else { "half depth" }));
        r = h;
    }
    let segs = opts.segs.clamp(1, 64);
    let res = opts.res.unwrap_or(size / 40.0).max(size * 1e-4);
    report.res = res;
    // boundary spacing follows the round so the ring quads are not too stretched
    let bspace = if r > 0.0 { res.min((r * 4.0 / segs as f64).max(res * 0.25)) } else { res };
    let mut layers: Vec<f64> = if r > 0.0 {
        (1..=segs).map(|k| r * (1.0 - (k as f64 / segs as f64 * std::f64::consts::FRAC_PI_2).cos())).collect()
    } else {
        Vec::new()
    };
    // one flat row just past the round, as wide as the last round row: the rim's smoothed
    // normals then blend into the flat face over a regular strip instead of the lattice
    if let [.., prev, last] = layers[..] {
        layers.push(last + (last - prev).max(0.25 * bspace));
    }
    let lattice_from = layers.last().copied().unwrap_or(0.0) + 0.5 * res;
    let mut parts_owned = Vec::new();
    let need_u = opts.bulge > 0.0;
    for reg in regions {
        let mut f = mesh_region(reg, bspace, &layers, res, lattice_from, size * 1e-9)?;
        if need_u {
            f.u = poisson(&f.tri);
        }
        parts_owned.push(f);
    }
    let u_max = parts_owned.iter().flat_map(|f| f.u.iter().copied()).fold(0.0f64, f64::max);
    report.u_max = u_max;
    let mut parts = Vec::new();
    for f in &parts_owned {
        let n = f.tri.pts.len();
        let rise = |i: usize| -> f64 {
            let d = f.dist[i];
            let base = if r > 0.0 { h - r + r * opts.profile.eval(d / r) } else { h };
            let b = if need_u && u_max > 0.0 { opts.bulge * (f.u[i] / u_max) } else { 0.0 };
            base + b
        };
        let top: Vec<f64> = (0..n).map(rise).collect();
        let bottom: Vec<f64> = if opts.top_only { vec![0.0; n] } else { top.iter().map(|z| -z).collect() };
        report.min_angle_deg = report.min_angle_deg.min(f.tri.min_angle_deg());
        parts.push((&f.tri, top, bottom));
    }
    let mesh = assemble(&parts, op_id, if opts.profile.hard_edges() { 30.0 } else { 75.0 });
    report.vertices = mesh.verts.len();
    report.triangles = mesh.faces.len();
    Ok((mesh, report))
}

/// A soft slab: `round_extrude` whose faces bulge by `bulge` (default 0.3 × r).
pub fn pillow(regions: &[Region2], depth: f64, r: f64, bulge: Option<f64>, op_id: u32) -> Result<(PolyMesh, SoftReport), String> {
    let bulge = bulge.unwrap_or(0.3 * r).max(0.0);
    let opts = RoundOptions { depth, r, segs: 6, profile: EdgeProfile::Circle, top_only: false, res: None, bulge };
    round_extrude(regions, &opts, op_id)
}

/// Build a closed mesh from per-vertex top and bottom heights over 2D triangulations.
/// Boundary vertices whose top and bottom coincide are welded; elsewhere a side wall joins them.
fn assemble(parts: &[(&Tri2, Vec<f64>, Vec<f64>)], op_id: u32, smooth_angle: f64) -> PolyMesh {
    let mut m = PolyMesh::new();
    m.smooth_angle_deg = Some(smooth_angle);
    for (tri, top, bot) in parts {
        let n = tri.pts.len();
        let ti: Vec<usize> = (0..n).map(|i| m.add_vert(Vec3::new(tri.pts[i][0], tri.pts[i][1], top[i]))).collect();
        let mut on_b = vec![false; n];
        let bedges = tri.boundary_edges();
        for &(a, b) in &bedges {
            on_b[a as usize] = true;
            on_b[b as usize] = true;
        }
        let tol = 1e-12 * (1.0 + top.iter().fold(0.0f64, |a, z| a.max(z.abs())));
        let bi: Vec<usize> = (0..n)
            .map(|i| if on_b[i] && (top[i] - bot[i]).abs() <= tol { ti[i] } else { m.add_vert(Vec3::new(tri.pts[i][0], tri.pts[i][1], bot[i])) })
            .collect();
        for t in &tri.tris {
            m.add_face(vec![ti[t[0] as usize], ti[t[1] as usize], ti[t[2] as usize]], op_id, Some("top"));
            m.add_face(vec![bi[t[0] as usize], bi[t[2] as usize], bi[t[1] as usize]], op_id, Some("bottom"));
        }
        for (a, b) in bedges {
            let (a, b) = (a as usize, b as usize);
            if ti[a] == bi[a] && ti[b] == bi[b] {
                continue;
            }
            if ti[a] == bi[a] {
                m.add_face(vec![bi[a], bi[b], ti[b]], op_id, Some("side"));
            } else if ti[b] == bi[b] {
                m.add_face(vec![bi[a], bi[b], ti[a]], op_id, Some("side"));
            } else {
                m.add_face(vec![bi[a], bi[b], ti[b], ti[a]], op_id, Some("side"));
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use sculta_core::invariants::MeshInvariants;

    fn disk(r: f64, n: usize) -> Region2 {
        Region2 { outer: (0..n).map(|i| {
            let a = i as f64 / n as f64 * std::f64::consts::TAU;
            [r * a.cos(), r * a.sin()]
        }).collect(), holes: Vec::new() }
    }

    fn rect(w: f64, h: f64) -> Region2 {
        Region2 { outer: vec![[-w / 2.0, -h / 2.0], [w / 2.0, -h / 2.0], [w / 2.0, h / 2.0], [-w / 2.0, h / 2.0]], holes: Vec::new() }
    }

    fn solid(m: &PolyMesh) -> MeshInvariants {
        let inv = MeshInvariants::compute(m);
        assert!(inv.watertight && inv.consistent_winding && inv.non_manifold_edges == 0 && inv.degenerate_faces == 0, "{}", inv.summary_line("t"));
        assert!(inv.signed_volume > 0.0, "inside out: {}", inv.signed_volume);
        inv
    }

    #[test]
    fn puffed_disk_is_a_watertight_ellipsoid() {
        let (m, rep) = puff(&[disk(1.0, 96)], &PuffOptions { depth: Some(0.5), edge: Some(0.0), smooth: 0, ..Default::default() }, 1).expect("puff");
        let inv = solid(&m);
        // round profile on a disk = ellipsoid with semi-axes 1, 1, 0.5: V = 4/3 π · 0.5
        let v = 4.0 / 3.0 * std::f64::consts::PI * 0.5;
        assert!((inv.volume - v).abs() / v < 0.02, "volume {} vs {v}", inv.volume);
        assert!((inv.size[2] - 1.0).abs() < 0.01, "{:?}", inv.size);
        assert!(rep.min_angle_deg > 1.0, "{}", rep.min_angle_deg);
    }

    #[test]
    fn puff_with_hole_and_edge_wall() {
        let mut ring = disk(1.0, 64);
        let mut hole = disk(0.4, 32).outer;
        hole.reverse();
        ring.holes.push(hole);
        let (m, _) = puff(&[ring], &PuffOptions { depth: Some(0.2), edge: Some(0.05), ..Default::default() }, 1).expect("puff");
        let inv = solid(&m);
        assert_eq!(inv.genus, 1);
        assert!((inv.size[2] - 0.5).abs() < 0.02, "{:?}", inv.size);
        let (m2, _) = puff(&[disk(1.0, 64)], &PuffOptions { sides: Sides::Top, ..Default::default() }, 1).expect("puff");
        let inv2 = solid(&m2);
        assert!(inv2.bbox_min[2].abs() < 1e-12);
    }

    #[test]
    fn strokes_swell_in_proportion_to_their_width() {
        // a thin bar and a thick bar: same shape of cross-section, heights in ratio of widths
        let (m, _) = puff(&[rect(4.0, 0.4), Region2 { outer: rect(4.0, 0.8).outer.iter().map(|p| [p[0], p[1] + 3.0]).collect(), holes: vec![] }], &PuffOptions { depth: Some(0.4), edge: Some(0.0), smooth: 0, ..Default::default() }, 1).expect("puff");
        let thin = m.verts.iter().filter(|v| v.y.abs() < 0.5).fold(0.0f64, |a, v| a.max(v.z));
        let thick = m.verts.iter().filter(|v| v.y > 2.0).fold(0.0f64, |a, v| a.max(v.z));
        assert!((thick - 0.4).abs() < 0.01, "{thick}");
        assert!((thin / thick - 0.5).abs() < 0.03, "{thin} / {thick}");
    }

    #[test]
    fn round_extrude_keeps_flat_top_and_full_radius() {
        let opts = RoundOptions { depth: 0.2, r: 0.04, segs: 5, ..Default::default() };
        let (m, rep) = round_extrude(&[rect(1.0, 0.6)], &opts, 1).expect("round");
        let inv = solid(&m);
        assert!((inv.size[2] - 0.2).abs() < 1e-9, "{:?}", inv.size);
        assert!((inv.size[0] - 1.0).abs() < 1e-9);
        // volume: box minus the rounded-off edges (4 · (1 - π/4) r² per unit length of edge, per side)
        let perim = 3.2;
        let lost = 2.0 * (1.0 - std::f64::consts::PI / 4.0) * 0.04 * 0.04 * perim;
        let v = 1.0 * 0.6 * 0.2 - lost;
        assert!((inv.volume - v).abs() / v < 0.01, "{} vs {v}", inv.volume);
        assert!(rep.triangles < 20_000, "{}", rep.triangles);
        // thin part: a bar narrower than 2r gets a lower, smaller round instead of failing
        let (m2, _) = round_extrude(&[rect(1.0, 0.05)], &opts, 1).expect("thin");
        let inv2 = solid(&m2);
        assert!(inv2.size[2] < 0.2 && inv2.size[2] > 0.12, "{:?}", inv2.size);
    }

    #[test]
    fn round_extrude_profiles_top_only_and_pillow() {
        for p in [EdgeProfile::Chamfer, EdgeProfile::Cove, EdgeProfile::Ogee] {
            let (m, _) = round_extrude(&[disk(0.5, 48)], &RoundOptions { profile: p, top_only: true, ..Default::default() }, 1).expect("round");
            let inv = solid(&m);
            assert!(inv.bbox_min[2].abs() < 1e-12 && (inv.bbox_max[2] - 0.2).abs() < 1e-9);
        }
        let (m, _) = pillow(&[rect(1.0, 0.8)], 0.2, 0.06, None, 1).expect("pillow");
        let inv = solid(&m);
        assert!((inv.size[2] - 0.2).abs() < 1e-3, "{:?}", inv.size);
    }
}
