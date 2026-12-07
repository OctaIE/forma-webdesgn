//! 2D outlines: paths made of lines and Bezier curves, flattened to polylines.

/// A 2D point.
pub type P2 = [f64; 2];

/// One drawing command, in absolute coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seg {
    MoveTo(P2),
    LineTo(P2),
    QuadTo(P2, P2),
    CubicTo(P2, P2, P2),
    Close,
}

/// How overlapping contours are filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    /// Fonts and most logos: a point is inside when the winding number is not zero.
    #[default]
    NonZero,
    /// Inside when an odd number of contours surround the point.
    EvenOdd,
}

/// A filled shape: closed contours (polylines, last point != first) plus its fill rule.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shape {
    pub contours: Vec<Vec<P2>>,
    pub fill: FillRule,
}

impl Shape {
    pub fn bbox(&self) -> Option<(P2, P2)> {
        let mut it = self.contours.iter().flatten();
        let first = *it.next()?;
        let mut mn = first;
        let mut mx = first;
        for p in it {
            mn = [mn[0].min(p[0]), mn[1].min(p[1])];
            mx = [mx[0].max(p[0]), mx[1].max(p[1])];
        }
        Some((mn, mx))
    }

    /// Apply `p -> (a*x + c*y + e, b*x + d*y + f)`.
    pub fn transform(&mut self, m: [f64; 6]) {
        for c in &mut self.contours {
            for p in c.iter_mut() {
                *p = apply(m, *p);
            }
        }
        if m[0] * m[3] - m[1] * m[2] < 0.0 {
            for c in &mut self.contours {
                c.reverse();
            }
        }
    }

    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.transform([1.0, 0.0, 0.0, 1.0, dx, dy]);
    }
}

pub fn apply(m: [f64; 6], p: P2) -> P2 {
    [m[0] * p[0] + m[2] * p[1] + m[4], m[1] * p[0] + m[3] * p[1] + m[5]]
}

/// Multiply affine matrices: result applies `b` first, then `a`.
pub fn mat_mul(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn dist_to_line(p: P2, a: P2, b: P2) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = (dx * dx + dy * dy).sqrt();
    if l < 1e-300 {
        return ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt();
    }
    ((p[0] - a[0]) * dy - (p[1] - a[1]) * dx).abs() / l
}

fn lerp(a: P2, b: P2, t: f64) -> P2 {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn flatten_cubic(out: &mut Vec<P2>, p0: P2, p1: P2, p2: P2, p3: P2, tol: f64, depth: u32) {
    let flat = dist_to_line(p1, p0, p3).max(dist_to_line(p2, p0, p3));
    if flat <= tol || depth >= 16 {
        out.push(p3);
        return;
    }
    let p01 = lerp(p0, p1, 0.5);
    let p12 = lerp(p1, p2, 0.5);
    let p23 = lerp(p2, p3, 0.5);
    let a = lerp(p01, p12, 0.5);
    let b = lerp(p12, p23, 0.5);
    let m = lerp(a, b, 0.5);
    flatten_cubic(out, p0, p01, a, m, tol, depth + 1);
    flatten_cubic(out, m, b, p23, p3, tol, depth + 1);
}

/// Flatten a path to closed polylines with at most `tol` deviation from the true curve.
/// Zero-length steps and degenerate contours (< 3 points) are dropped.
pub fn flatten(segs: &[Seg], tol: f64) -> Vec<Vec<P2>> {
    let tol = tol.max(1e-12);
    let mut out: Vec<Vec<P2>> = Vec::new();
    let mut cur: Vec<P2> = Vec::new();
    let mut start: P2 = [0.0, 0.0];
    let mut last: P2 = [0.0, 0.0];
    let finish = |cur: &mut Vec<P2>, out: &mut Vec<Vec<P2>>| {
        if cur.len() > 1 && cur.first() == cur.last() {
            cur.pop();
        }
        let mut c: Vec<P2> = Vec::with_capacity(cur.len());
        for &p in cur.iter() {
            if c.last().is_none_or(|q: &P2| (q[0] - p[0]).abs() + (q[1] - p[1]).abs() > tol * 1e-6) {
                c.push(p);
            }
        }
        while c.len() > 1 {
            let (f, l) = (c[0], c[c.len() - 1]);
            if (f[0] - l[0]).abs() + (f[1] - l[1]).abs() <= tol * 1e-6 {
                c.pop();
            } else {
                break;
            }
        }
        if c.len() >= 3 {
            out.push(c);
        }
        cur.clear();
    };
    for s in segs {
        match *s {
            Seg::MoveTo(p) => {
                finish(&mut cur, &mut out);
                cur.push(p);
                start = p;
                last = p;
            }
            Seg::LineTo(p) => {
                if cur.is_empty() {
                    cur.push(last);
                }
                cur.push(p);
                last = p;
            }
            Seg::QuadTo(c, p) => {
                if cur.is_empty() {
                    cur.push(last);
                }
                let c1 = lerp(last, c, 2.0 / 3.0);
                let c2 = lerp(p, c, 2.0 / 3.0);
                flatten_cubic(&mut cur, last, c1, c2, p, tol, 0);
                last = p;
            }
            Seg::CubicTo(c1, c2, p) => {
                if cur.is_empty() {
                    cur.push(last);
                }
                flatten_cubic(&mut cur, last, c1, c2, p, tol, 0);
                last = p;
            }
            Seg::Close => {
                finish(&mut cur, &mut out);
                last = start;
            }
        }
    }
    finish(&mut cur, &mut out);
    out
}

/// Signed area (positive = counter-clockwise in a y-up frame).
pub fn signed_area(c: &[P2]) -> f64 {
    let n = c.len();
    (0..n).map(|i| {
        let (a, b) = (c[i], c[(i + 1) % n]);
        a[0] * b[1] - b[0] * a[1]
    }).sum::<f64>() * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_quarter_circle_within_tolerance() {
        let k = 0.5522847498;
        let segs = [
            Seg::MoveTo([1.0, 0.0]),
            Seg::CubicTo([1.0, k], [k, 1.0], [0.0, 1.0]),
            Seg::LineTo([0.0, 0.0]),
            Seg::Close,
        ];
        let c = &flatten(&segs, 1e-3)[0];
        for p in &c[..c.len() - 1] {
            let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
            if r > 0.5 {
                assert!((r - 1.0).abs() < 2e-3, "{r}");
            }
        }
        assert!(c.len() > 6 && c.len() < 40, "{}", c.len());
        assert!(signed_area(c) > 0.0);
    }
}
