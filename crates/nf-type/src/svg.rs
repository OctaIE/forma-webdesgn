//! SVG logos to 2D shapes: paths (all commands), basic shapes, transforms, groups, `<use>`,
//! `<style>` class rules, fill colours, fill rules and strokes (converted to outlines).
//!
//! Output is in SVG user units with **y flipped up** (y_out = -y_svg), one [`SvgShape`] per
//! painted element. Text elements, gradients, clip paths, masks and filters are ignored
//! (and reported in [`SvgDoc::skipped`]).

use crate::outline::{apply, flatten, mat_mul, signed_area, FillRule, Seg, Shape, P2};
use std::collections::HashMap;

// ------------------------------------------------------------------ path data

fn is_cmd(c: u8) -> bool {
    matches!(c, b'M' | b'm' | b'L' | b'l' | b'H' | b'h' | b'V' | b'v' | b'C' | b'c' | b'S' | b's' | b'Q' | b'q' | b'T' | b't' | b'A' | b'a' | b'Z' | b'z')
}

struct Lex<'a> {
    s: &'a [u8],
    p: usize,
}

impl Lex<'_> {
    fn ws(&mut self) {
        while self.p < self.s.len() && (self.s[self.p].is_ascii_whitespace() || self.s[self.p] == b',') {
            self.p += 1;
        }
    }
    fn number(&mut self) -> Option<f64> {
        self.ws();
        let st = self.p;
        let s = self.s;
        let mut p = self.p;
        if p < s.len() && (s[p] == b'+' || s[p] == b'-') {
            p += 1;
        }
        let mut digits = false;
        while p < s.len() && s[p].is_ascii_digit() {
            p += 1;
            digits = true;
        }
        if p < s.len() && s[p] == b'.' {
            p += 1;
            while p < s.len() && s[p].is_ascii_digit() {
                p += 1;
                digits = true;
            }
        }
        if !digits {
            return None;
        }
        if p < s.len() && (s[p] == b'e' || s[p] == b'E') {
            let mut q = p + 1;
            if q < s.len() && (s[q] == b'+' || s[q] == b'-') {
                q += 1;
            }
            if q < s.len() && s[q].is_ascii_digit() {
                while q < s.len() && s[q].is_ascii_digit() {
                    q += 1;
                }
                p = q;
            }
        }
        self.p = p;
        std::str::from_utf8(&s[st..p]).ok()?.parse().ok()
    }
    fn flag(&mut self) -> Option<bool> {
        self.ws();
        let c = *self.s.get(self.p)?;
        if c == b'0' || c == b'1' {
            self.p += 1;
            Some(c == b'1')
        } else {
            None
        }
    }
}

/// Parse SVG path data into absolute segments (y down, SVG units).
pub fn parse_path(d: &str) -> Result<Vec<Seg>, String> {
    let mut lx = Lex { s: d.as_bytes(), p: 0 };
    let mut out = Vec::new();
    let mut cur = [0.0f64; 2];
    let mut start = [0.0f64; 2];
    let mut last_ctrl: Option<(u8, P2)> = None;
    let mut cmd = 0u8;
    loop {
        lx.ws();
        if lx.p >= lx.s.len() {
            break;
        }
        let c = lx.s[lx.p];
        if is_cmd(c) {
            cmd = c;
            lx.p += 1;
        } else if cmd == 0 {
            return Err(format!("path data must start with a command, found `{}`", c as char));
        } else if cmd == b'Z' || cmd == b'z' {
            return Err("numbers after Z in path data".into());
        }
        let rel = cmd.is_ascii_lowercase();
        let base = if rel { cur } else { [0.0, 0.0] };
        let num = |lx: &mut Lex| lx.number().ok_or_else(|| format!("expected a number in path data near byte {}", lx.p));
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                if !out.is_empty() && !matches!(out.last(), Some(Seg::Close)) {
                    out.push(Seg::Close);
                }
                out.push(Seg::MoveTo(p));
                cur = p;
                start = p;
                cmd = if rel { b'l' } else { b'L' };
                last_ctrl = None;
            }
            b'L' => {
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                out.push(Seg::LineTo(p));
                cur = p;
                last_ctrl = None;
            }
            b'H' => {
                let x = num(&mut lx)? + if rel { cur[0] } else { 0.0 };
                cur = [x, cur[1]];
                out.push(Seg::LineTo(cur));
                last_ctrl = None;
            }
            b'V' => {
                let y = num(&mut lx)? + if rel { cur[1] } else { 0.0 };
                cur = [cur[0], y];
                out.push(Seg::LineTo(cur));
                last_ctrl = None;
            }
            b'C' => {
                let c1 = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                let c2 = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                out.push(Seg::CubicTo(c1, c2, p));
                cur = p;
                last_ctrl = Some((b'C', c2));
            }
            b'S' => {
                let c1 = match last_ctrl {
                    Some((b'C', c)) => [2.0 * cur[0] - c[0], 2.0 * cur[1] - c[1]],
                    _ => cur,
                };
                let c2 = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                out.push(Seg::CubicTo(c1, c2, p));
                cur = p;
                last_ctrl = Some((b'C', c2));
            }
            b'Q' => {
                let c1 = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                out.push(Seg::QuadTo(c1, p));
                cur = p;
                last_ctrl = Some((b'Q', c1));
            }
            b'T' => {
                let c1 = match last_ctrl {
                    Some((b'Q', c)) => [2.0 * cur[0] - c[0], 2.0 * cur[1] - c[1]],
                    _ => cur,
                };
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                out.push(Seg::QuadTo(c1, p));
                cur = p;
                last_ctrl = Some((b'Q', c1));
            }
            b'A' => {
                let rx = num(&mut lx)?;
                let ry = num(&mut lx)?;
                let rot = num(&mut lx)?;
                let large = lx.flag().ok_or("expected an arc flag (0 or 1)")?;
                let sweep = lx.flag().ok_or("expected an arc flag (0 or 1)")?;
                let p = [base[0] + num(&mut lx)?, base[1] + num(&mut lx)?];
                arc_to(&mut out, cur, rx, ry, rot, large, sweep, p);
                cur = p;
                last_ctrl = None;
            }
            b'Z' => {
                out.push(Seg::Close);
                cur = start;
                last_ctrl = None;
                // a command must follow Z; stay on Z so stray numbers are an error
            }
            _ => return Err(format!("unknown path command `{}`", cmd as char)),
        }
    }
    Ok(out)
}

/// Elliptical arc (SVG endpoint form) as cubic Beziers.
#[expect(clippy::too_many_arguments, reason = "mirrors the SVG arc parameters")]
fn arc_to(out: &mut Vec<Seg>, p0: P2, rx: f64, ry: f64, rot_deg: f64, large: bool, sweep: bool, p1: P2) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx == 0.0 || ry == 0.0 || (p0[0] == p1[0] && p0[1] == p1[1]) {
        if p0 != p1 {
            out.push(Seg::LineTo(p1));
        }
        return;
    }
    let phi = rot_deg.to_radians();
    let (sp, cp) = phi.sin_cos();
    let dx = (p0[0] - p1[0]) / 2.0;
    let dy = (p0[1] - p1[1]) / 2.0;
    let x1 = cp * dx + sp * dy;
    let y1 = -sp * dx + cp * dy;
    let lam = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lam > 1.0 {
        let s = lam.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = (rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1).max(0.0);
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut co = if den > 0.0 { (num / den).sqrt() } else { 0.0 };
    if large == sweep {
        co = -co;
    }
    let cx1 = co * rx * y1 / ry;
    let cy1 = -co * ry * x1 / rx;
    let cx = cp * cx1 - sp * cy1 + (p0[0] + p1[0]) / 2.0;
    let cy = sp * cx1 + cp * cy1 + (p0[1] + p1[1]) / 2.0;
    let ang = |ux: f64, uy: f64, vx: f64, vy: f64| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let t1 = ang(1.0, 0.0, (x1 - cx1) / rx, (y1 - cy1) / ry);
    let mut dt = ang((x1 - cx1) / rx, (y1 - cy1) / ry, (-x1 - cx1) / rx, (-y1 - cy1) / ry);
    if !sweep && dt > 0.0 {
        dt -= std::f64::consts::TAU;
    } else if sweep && dt < 0.0 {
        dt += std::f64::consts::TAU;
    }
    let n = (dt.abs() / (std::f64::consts::FRAC_PI_2 + 1e-9)).ceil().max(1.0) as usize;
    let step = dt / n as f64;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let pt = |t: f64| {
        let (s, c) = t.sin_cos();
        [cx + rx * c * cp - ry * s * sp, cy + rx * c * sp + ry * s * cp]
    };
    let der = |t: f64| {
        let (s, c) = t.sin_cos();
        [-rx * s * cp - ry * c * sp, -rx * s * sp + ry * c * cp]
    };
    let mut t = t1;
    for i in 0..n {
        let a = pt(t);
        let da = der(t);
        let t2 = t + step;
        let b = if i == n - 1 { p1 } else { pt(t2) };
        let db = der(t2);
        out.push(Seg::CubicTo([a[0] + k * da[0], a[1] + k * da[1]], [b[0] - k * db[0], b[1] - k * db[1]], b));
        t = t2;
    }
}

// ------------------------------------------------------------------ XML

#[derive(Debug, Clone, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<usize>,
    text: String,
}

impl Node {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.0 == k).map(|a| a.1.as_str())
    }
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';') else { break };
        let ent = &rest[1..j];
        let rep = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match rep {
            Some(c) => {
                out.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_xml(src: &str) -> Result<Vec<Node>, String> {
    let mut nodes = vec![Node { name: "#root".into(), ..Default::default() }];
    let mut stack = vec![0usize];
    let b = src.as_bytes();
    let mut p = 0usize;
    while p < b.len() {
        if b[p] != b'<' {
            let e = src[p..].find('<').map_or(b.len(), |i| p + i);
            if let Some(&top) = stack.last() {
                nodes[top].text.push_str(&src[p..e]);
            }
            p = e;
            continue;
        }
        let rest = &src[p..];
        if rest.starts_with("<!--") {
            p += rest.find("-->").map_or(rest.len(), |i| i + 3);
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let e = rest.find("]]>").unwrap_or(rest.len());
            if let Some(&top) = stack.last() {
                nodes[top].text.push_str(&rest[9..e.max(9)]);
            }
            p += (e + 3).min(rest.len());
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            // declarations; DOCTYPE may contain [ ... ]
            let mut depth = 0i32;
            let mut q = 0usize;
            for (i, c) in rest.char_indices() {
                match c {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    '>' if depth <= 0 => {
                        q = i + 1;
                        break;
                    }
                    _ => {}
                }
            }
            p += if q == 0 { rest.len() } else { q };
            continue;
        }
        if rest.starts_with("</") {
            let e = rest.find('>').ok_or("unclosed end tag")?;
            let name = rest[2..e].trim();
            // pop to the matching element (tolerant of sloppy files)
            if let Some(pos) = stack.iter().rposition(|&n| nodes[n].name == name) {
                if pos > 0 {
                    stack.truncate(pos);
                }
            }
            p += e + 1;
            continue;
        }
        // start tag
        let mut q = p + 1;
        while q < b.len() && !b[q].is_ascii_whitespace() && b[q] != b'>' && b[q] != b'/' {
            q += 1;
        }
        let name = src[p + 1..q].to_string();
        let mut attrs = Vec::new();
        let mut self_close = false;
        loop {
            while q < b.len() && b[q].is_ascii_whitespace() {
                q += 1;
            }
            if q >= b.len() {
                return Err(format!("unclosed <{name}> tag"));
            }
            if b[q] == b'>' {
                q += 1;
                break;
            }
            if b[q] == b'/' {
                self_close = true;
                q += 1;
                continue;
            }
            let ks = q;
            while q < b.len() && b[q] != b'=' && !b[q].is_ascii_whitespace() && b[q] != b'>' && b[q] != b'/' {
                q += 1;
            }
            let key = src[ks..q].to_string();
            while q < b.len() && b[q].is_ascii_whitespace() {
                q += 1;
            }
            if q < b.len() && b[q] == b'=' {
                q += 1;
                while q < b.len() && b[q].is_ascii_whitespace() {
                    q += 1;
                }
                if q < b.len() && (b[q] == b'"' || b[q] == b'\'') {
                    let quote = b[q];
                    let vs = q + 1;
                    let ve = src[vs..].find(quote as char).map_or(b.len(), |i| vs + i);
                    attrs.push((key, decode_entities(&src[vs..ve])));
                    q = (ve + 1).min(b.len());
                } else {
                    let vs = q;
                    while q < b.len() && !b[q].is_ascii_whitespace() && b[q] != b'>' {
                        q += 1;
                    }
                    attrs.push((key, decode_entities(&src[vs..q])));
                }
            } else if !key.is_empty() {
                attrs.push((key, String::new()));
            } else {
                q += 1;
            }
        }
        let id = nodes.len();
        nodes.push(Node { name, attrs, ..Default::default() });
        if let Some(&top) = stack.last() {
            nodes[top].children.push(id);
        }
        if !self_close {
            stack.push(id);
        }
        p = q;
    }
    Ok(nodes)
}

// ------------------------------------------------------------------ styles

/// RGBA colour, 0..1, sRGB.
pub type Rgba = [f64; 4];

fn named_color(n: &str) -> Option<[u8; 3]> {
    Some(match n {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "cyan" | "aqua" => [0, 255, 255],
        "magenta" | "fuchsia" => [255, 0, 255],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "maroon" => [128, 0, 0],
        "olive" => [128, 128, 0],
        "purple" => [128, 0, 128],
        "teal" => [0, 128, 128],
        "navy" => [0, 0, 128],
        "orange" => [255, 165, 0],
        "pink" => [255, 192, 203],
        "brown" => [165, 42, 42],
        "gold" => [255, 215, 0],
        _ => return None,
    })
}

/// Parse a CSS colour. `None` for `none`/`transparent`; `Some(None)`-like errors become black.
pub fn parse_color(s: &str) -> Option<Rgba> {
    let s = s.trim().to_ascii_lowercase();
    if s == "none" || s == "transparent" {
        return None;
    }
    let hex = |h: &str| u8::from_str_radix(h, 16).ok();
    if let Some(h) = s.strip_prefix('#') {
        let rgb = match h.len() {
            3 | 4 => {
                let c: Vec<u8> = h.chars().filter_map(|c| hex(&format!("{c}{c}"))).collect();
                (c.len() == h.len()).then(|| [c[0], c[1], c[2], *c.get(3).unwrap_or(&255)])
            }
            6 | 8 => {
                let c: Vec<u8> = (0..h.len() / 2).filter_map(|i| hex(&h[2 * i..2 * i + 2])).collect();
                (c.len() == h.len() / 2).then(|| [c[0], c[1], c[2], *c.get(3).unwrap_or(&255)])
            }
            _ => None,
        };
        return Some(rgb.map_or([0.0, 0.0, 0.0, 1.0], |c| [c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0, c[3] as f64 / 255.0]));
    }
    if let Some(inner) = s.strip_prefix("rgba(").or_else(|| s.strip_prefix("rgb(")).and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
        let comp = |p: &str, max: f64| -> f64 {
            if let Some(v) = p.strip_suffix('%') {
                v.parse::<f64>().unwrap_or(0.0) / 100.0
            } else {
                p.parse::<f64>().unwrap_or(0.0) / max
            }
        };
        if parts.len() >= 3 {
            let a = parts.get(3).map_or(1.0, |p| comp(p, 1.0));
            return Some([comp(parts[0], 255.0), comp(parts[1], 255.0), comp(parts[2], 255.0), a]);
        }
    }
    Some(named_color(&s).map_or([0.0, 0.0, 0.0, 1.0], |c| [c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0, 1.0]))
}

#[derive(Debug, Clone)]
struct Style {
    fill: Option<Rgba>,
    fill_rule: FillRule,
    stroke: Option<Rgba>,
    stroke_width: f64,
    linejoin: Join,
    linecap: Cap,
    miter: f64,
    opacity: f64,
    fill_opacity: f64,
    display: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            fill: Some([0.0, 0.0, 0.0, 1.0]),
            fill_rule: FillRule::NonZero,
            stroke: None,
            stroke_width: 1.0,
            linejoin: Join::Miter,
            linecap: Cap::Butt,
            miter: 4.0,
            opacity: 1.0,
            fill_opacity: 1.0,
            display: true,
        }
    }
}

/// Stroke join style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    Miter,
    Round,
    Bevel,
}

/// Stroke cap style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    Butt,
    Round,
    Square,
}

fn apply_prop(st: &mut Style, k: &str, v: &str) {
    let v = v.trim();
    if v == "inherit" {
        return;
    }
    match k.trim() {
        "fill" => st.fill = if v.starts_with("url(") { Some([0.5, 0.5, 0.5, 1.0]) } else { parse_color(v) },
        "fill-rule" => st.fill_rule = if v == "evenodd" { FillRule::EvenOdd } else { FillRule::NonZero },
        "stroke" => st.stroke = if v.starts_with("url(") { Some([0.5, 0.5, 0.5, 1.0]) } else { parse_color(v) },
        "stroke-width" => st.stroke_width = parse_len(v).unwrap_or(1.0),
        "stroke-linejoin" => {
            st.linejoin = match v {
                "round" => Join::Round,
                "bevel" => Join::Bevel,
                _ => Join::Miter,
            }
        }
        "stroke-linecap" => {
            st.linecap = match v {
                "round" => Cap::Round,
                "square" => Cap::Square,
                _ => Cap::Butt,
            }
        }
        "stroke-miterlimit" => st.miter = v.parse().unwrap_or(4.0),
        "opacity" => st.opacity *= v.parse::<f64>().unwrap_or(1.0),
        "fill-opacity" => st.fill_opacity = v.parse().unwrap_or(1.0),
        "display" => st.display = v != "none",
        "visibility" => st.display = st.display && v != "hidden" && v != "collapse",
        _ => {}
    }
}

fn parse_len(v: &str) -> Option<f64> {
    let v = v.trim();
    let num_end = v.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E')).unwrap_or(v.len());
    let n: f64 = v[..num_end].parse().ok()?;
    let unit = v[num_end..].trim();
    Some(match unit {
        "" | "px" => n,
        "pt" => n * 4.0 / 3.0,
        "pc" => n * 16.0,
        "mm" => n * 96.0 / 25.4,
        "cm" => n * 96.0 / 2.54,
        "in" => n * 96.0,
        _ => n,
    })
}

fn parse_transform(s: &str) -> [f64; 6] {
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let Some(close) = rest[open..].find(')') else { break };
        let args: Vec<f64> = rest[open + 1..open + close].split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()).filter_map(|t| t.parse().ok()).collect();
        let a = |i: usize| args.get(i).copied().unwrap_or(0.0);
        let t = match name {
            "matrix" if args.len() >= 6 => [a(0), a(1), a(2), a(3), a(4), a(5)],
            "translate" => [1.0, 0.0, 0.0, 1.0, a(0), a(1)],
            "scale" => {
                let sx = a(0);
                let sy = if args.len() > 1 { a(1) } else { sx };
                [sx, 0.0, 0.0, sy, 0.0, 0.0]
            }
            "rotate" => {
                let (s, c) = a(0).to_radians().sin_cos();
                let r = [c, s, -s, c, 0.0, 0.0];
                if args.len() >= 3 {
                    let (cx, cy) = (a(1), a(2));
                    mat_mul(mat_mul([1.0, 0.0, 0.0, 1.0, cx, cy], r), [1.0, 0.0, 0.0, 1.0, -cx, -cy])
                } else {
                    r
                }
            }
            "skewX" => [1.0, 0.0, a(0).to_radians().tan(), 1.0, 0.0, 0.0],
            "skewY" => [1.0, a(0).to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
            _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        };
        m = mat_mul(m, t);
        rest = &rest[open + close + 1..];
    }
    m
}

fn parse_css(text: &str, rules: &mut Vec<(String, Vec<(String, String)>)>) {
    let mut t = text.to_string();
    while let Some(a) = t.find("/*") {
        let b = t[a..].find("*/").map_or(t.len(), |i| a + i + 2);
        t.replace_range(a..b, "");
    }
    let mut rest = t.as_str();
    while let Some(open) = rest.find('{') {
        let sel = rest[..open].trim().to_string();
        let Some(close) = rest[open..].find('}') else { break };
        let body = &rest[open + 1..open + close];
        let props: Vec<(String, String)> = body
            .split(';')
            .filter_map(|d| d.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().trim_end_matches("!important").trim().to_string())))
            .collect();
        for s in sel.split(',') {
            rules.push((s.trim().to_string(), props.clone()));
        }
        rest = &rest[open + close + 1..];
    }
}

// ------------------------------------------------------------------ strokes

fn circle_poly(c: P2, r: f64, tol: f64) -> Vec<P2> {
    let n = segments_for_radius(r, tol);
    (0..n).map(|i| {
        let a = i as f64 / n as f64 * std::f64::consts::TAU;
        [c[0] + r * a.cos(), c[1] + r * a.sin()]
    }).collect()
}

fn segments_for_radius(r: f64, tol: f64) -> usize {
    if r <= tol {
        return 8;
    }
    let a = 2.0 * (1.0 - tol / r).clamp(-1.0, 1.0).acos();
    ((std::f64::consts::TAU / a.max(1e-3)).ceil() as usize).clamp(8, 256)
}

fn ccw(mut c: Vec<P2>) -> Vec<P2> {
    if signed_area(&c) < 0.0 {
        c.reverse();
    }
    c
}

/// Turn polylines into filled outlines (nonzero): one quad per segment plus join and cap
/// pieces, all counter-clockwise so that a nonzero union gives the stroke's area.
pub fn stroke_polylines(lines: &[(Vec<P2>, bool)], width: f64, join: Join, cap: Cap, miter_limit: f64, tol: f64) -> Vec<Vec<P2>> {
    let hw = width * 0.5;
    let mut out = Vec::new();
    if hw <= 0.0 {
        return out;
    }
    for (pts, closed) in lines {
        let n = pts.len();
        if n < 2 {
            if n == 1 && cap != Cap::Butt {
                out.push(circle_poly(pts[0], hw, tol));
            }
            continue;
        }
        let segs = if *closed { n } else { n - 1 };
        let dir = |i: usize| {
            let (a, b) = (pts[i % n], pts[(i + 1) % n]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l = (dx * dx + dy * dy).sqrt().max(1e-300);
            [dx / l, dy / l]
        };
        for i in 0..segs {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let d = dir(i);
            let nrm = [-d[1] * hw, d[0] * hw];
            out.push(ccw(vec![[a[0] + nrm[0], a[1] + nrm[1]], [a[0] - nrm[0], a[1] - nrm[1]], [b[0] - nrm[0], b[1] - nrm[1]], [b[0] + nrm[0], b[1] + nrm[1]]]));
        }
        // joins
        let joints: Vec<usize> = if *closed { (0..n).collect() } else { (1..n - 1).collect() };
        for j in joints {
            let d0 = dir((j + n - 1) % n);
            let d1 = dir(j);
            let p = pts[j];
            let cross = d0[0] * d1[1] - d0[1] * d1[0];
            if cross.abs() < 1e-12 && d0[0] * d1[0] + d0[1] * d1[1] > 0.0 {
                continue;
            }
            match join {
                Join::Round => out.push(circle_poly(p, hw, tol)),
                Join::Bevel | Join::Miter => {
                    // outer side is opposite the turn direction
                    let s = if cross > 0.0 { -1.0 } else { 1.0 };
                    let n0 = [-d0[1] * hw * s, d0[0] * hw * s];
                    let n1 = [-d1[1] * hw * s, d1[0] * hw * s];
                    let a = [p[0] + n0[0], p[1] + n0[1]];
                    let b = [p[0] + n1[0], p[1] + n1[1]];
                    let mut poly = vec![p, a];
                    if join == Join::Miter {
                        let cos_t = (d0[0] * d1[0] + d0[1] * d1[1]).clamp(-1.0, 1.0);
                        let ratio = 1.0 / ((1.0 + cos_t) / 2.0).sqrt().max(1e-12);
                        if ratio <= miter_limit {
                            let bis = [n0[0] + n1[0], n0[1] + n1[1]];
                            let bl = (bis[0] * bis[0] + bis[1] * bis[1]).sqrt().max(1e-300);
                            let len = hw * ratio;
                            poly.push([p[0] + bis[0] / bl * len, p[1] + bis[1] / bl * len]);
                        }
                    }
                    poly.push(b);
                    if signed_area(&poly).abs() > 1e-18 {
                        out.push(ccw(poly));
                    }
                }
            }
        }
        if !*closed {
            for (end, d) in [(pts[0], { let d = dir(0); [-d[0], -d[1]] }), (pts[n - 1], dir(n - 2))] {
                match cap {
                    Cap::Butt => {}
                    Cap::Round => out.push(circle_poly(end, hw, tol)),
                    Cap::Square => {
                        let nrm = [-d[1] * hw, d[0] * hw];
                        let f = [end[0] + d[0] * hw, end[1] + d[1] * hw];
                        out.push(ccw(vec![[end[0] + nrm[0], end[1] + nrm[1]], [end[0] - nrm[0], end[1] - nrm[1]], [f[0] - nrm[0], f[1] - nrm[1]], [f[0] + nrm[0], f[1] + nrm[1]]]));
                    }
                }
            }
        }
    }
    out
}

/// Flatten keeping open/closed information (for strokes).
fn flatten_open(segs: &[Seg], tol: f64) -> Vec<(Vec<P2>, bool)> {
    let mut out = Vec::new();
    let mut cur: Vec<Seg> = Vec::new();
    let flush = |cur: &mut Vec<Seg>, closed: bool, out: &mut Vec<(Vec<P2>, bool)>| {
        if cur.is_empty() {
            return;
        }
        let mut pts: Vec<P2> = Vec::new();
        let mut last = [0.0, 0.0];
        for s in cur.iter() {
            match *s {
                Seg::MoveTo(p) => {
                    pts.push(p);
                    last = p;
                }
                Seg::LineTo(p) => {
                    pts.push(p);
                    last = p;
                }
                Seg::QuadTo(..) | Seg::CubicTo(..) => {
                    let f = flatten(&[Seg::MoveTo(last), *s, Seg::LineTo(last)], tol);
                    // flatten closes the polygon; take its points after the start
                    if let Some(c) = f.first() {
                        pts.extend(c.iter().skip(1).copied());
                    }
                    last = match *s {
                        Seg::QuadTo(_, p) | Seg::CubicTo(_, _, p) => p,
                        _ => last,
                    };
                    if pts.last() != Some(&last) {
                        pts.push(last);
                    }
                }
                Seg::Close => {}
            }
        }
        pts.dedup_by(|a, b| (a[0] - b[0]).abs() + (a[1] - b[1]).abs() < 1e-12);
        if closed && pts.len() > 2 && pts.first() == pts.last() {
            pts.pop();
        }
        out.push((pts, closed));
        cur.clear();
    };
    for s in segs {
        match s {
            Seg::MoveTo(_) => {
                flush(&mut cur, false, &mut out);
                cur.push(*s);
            }
            Seg::Close => flush(&mut cur, true, &mut out),
            _ => cur.push(*s),
        }
    }
    flush(&mut cur, false, &mut out);
    out
}

// ------------------------------------------------------------------ document

/// One painted element.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgShape {
    /// The element's own id, or the nearest ancestor id ("" if none).
    pub id: String,
    /// All ancestor ids from the root, for `layer=` selection.
    pub path_ids: Vec<String>,
    pub color: Rgba,
    pub shape: Shape,
    /// True when this shape came from a stroke (always nonzero).
    pub from_stroke: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SvgDoc {
    pub shapes: Vec<SvgShape>,
    /// viewBox (x, y, w, h) in SVG units, if present.
    pub view_box: Option<[f64; 4]>,
    /// Elements that were ignored, with counts (e.g. "text" -> 2).
    pub skipped: Vec<(String, usize)>,
}

struct Walker<'a> {
    nodes: &'a [Node],
    ids: HashMap<&'a str, usize>,
    css: Vec<(String, Vec<(String, String)>)>,
    tol: f64,
    out: SvgDoc,
    skipped: HashMap<String, usize>,
    depth: u32,
}

impl Walker<'_> {
    fn style_for(&self, n: &Node, parent: &Style) -> Style {
        let mut st = parent.clone();
        st.opacity = parent.opacity;
        // presentation attributes < CSS rules < style attribute
        for (k, v) in &n.attrs {
            apply_prop(&mut st, k, v);
        }
        let classes: Vec<&str> = n.attr("class").map(|c| c.split_whitespace().collect()).unwrap_or_default();
        let id = n.attr("id");
        for (sel, props) in &self.css {
            let hit = if let Some(c) = sel.strip_prefix('.') {
                classes.contains(&c)
            } else if let Some(i) = sel.strip_prefix('#') {
                id == Some(i)
            } else {
                sel == &n.name || sel == "*"
            };
            if hit {
                for (k, v) in props {
                    apply_prop(&mut st, k, v);
                }
            }
        }
        if let Some(s) = n.attr("style") {
            for d in s.split(';') {
                if let Some((k, v)) = d.split_once(':') {
                    apply_prop(&mut st, k, v);
                }
            }
        }
        st
    }

    fn walk(&mut self, idx: usize, m: [f64; 6], parent: &Style, ids: &[String]) {
        self.depth += 1;
        if self.depth > 64 {
            self.depth -= 1;
            return;
        }
        let n = &self.nodes[idx];
        let name = n.name.rsplit(':').next().unwrap_or(&n.name).to_string();
        match name.as_str() {
            "defs" | "clipPath" | "mask" | "symbol" | "linearGradient" | "radialGradient" | "pattern" | "filter" | "marker" | "title" | "desc" | "metadata" | "style" | "script" => {
                self.depth -= 1;
                return;
            }
            "text" | "image" | "foreignObject" | "switch" => {
                *self.skipped.entry(name).or_insert(0) += 1;
                self.depth -= 1;
                return;
            }
            _ => {}
        }
        let st = self.style_for(n, parent);
        if !st.display {
            self.depth -= 1;
            return;
        }
        let mut m = m;
        if let Some(t) = n.attr("transform") {
            m = mat_mul(m, parse_transform(t));
        }
        let mut ids = ids.to_vec();
        if let Some(id) = n.attr("id") {
            ids.push(id.to_string());
        }
        let num = |k: &str| n.attr(k).and_then(parse_len).unwrap_or(0.0);
        let segs: Option<Vec<Seg>> = match name.as_str() {
            "path" => match parse_path(n.attr("d").unwrap_or("")) {
                Ok(s) => Some(s),
                Err(_) => {
                    *self.skipped.entry("path with bad data".into()).or_insert(0) += 1;
                    None
                }
            },
            "rect" => {
                let (x, y, w, h) = (num("x"), num("y"), num("width"), num("height"));
                let (mut rx, mut ry) = (n.attr("rx").and_then(parse_len), n.attr("ry").and_then(parse_len));
                if rx.is_none() {
                    rx = ry;
                }
                if ry.is_none() {
                    ry = rx;
                }
                let rx = rx.unwrap_or(0.0).min(w / 2.0).max(0.0);
                let ry = ry.unwrap_or(0.0).min(h / 2.0).max(0.0);
                (w > 0.0 && h > 0.0).then(|| {
                    if rx > 0.0 && ry > 0.0 {
                        let k = 0.552_284_749_8;
                        vec![
                            Seg::MoveTo([x + rx, y]),
                            Seg::LineTo([x + w - rx, y]),
                            Seg::CubicTo([x + w - rx + k * rx, y], [x + w, y + ry - k * ry], [x + w, y + ry]),
                            Seg::LineTo([x + w, y + h - ry]),
                            Seg::CubicTo([x + w, y + h - ry + k * ry], [x + w - rx + k * rx, y + h], [x + w - rx, y + h]),
                            Seg::LineTo([x + rx, y + h]),
                            Seg::CubicTo([x + rx - k * rx, y + h], [x, y + h - ry + k * ry], [x, y + h - ry]),
                            Seg::LineTo([x, y + ry]),
                            Seg::CubicTo([x, y + ry - k * ry], [x + rx - k * rx, y], [x + rx, y]),
                            Seg::Close,
                        ]
                    } else {
                        vec![Seg::MoveTo([x, y]), Seg::LineTo([x + w, y]), Seg::LineTo([x + w, y + h]), Seg::LineTo([x, y + h]), Seg::Close]
                    }
                })
            }
            "circle" | "ellipse" => {
                let (cx, cy) = (num("cx"), num("cy"));
                let (rx, ry) = if name == "circle" { (num("r"), num("r")) } else { (num("rx"), num("ry")) };
                (rx > 0.0 && ry > 0.0).then(|| {
                    let k = 0.552_284_749_8;
                    vec![
                        Seg::MoveTo([cx + rx, cy]),
                        Seg::CubicTo([cx + rx, cy + k * ry], [cx + k * rx, cy + ry], [cx, cy + ry]),
                        Seg::CubicTo([cx - k * rx, cy + ry], [cx - rx, cy + k * ry], [cx - rx, cy]),
                        Seg::CubicTo([cx - rx, cy - k * ry], [cx - k * rx, cy - ry], [cx, cy - ry]),
                        Seg::CubicTo([cx + k * rx, cy - ry], [cx + rx, cy - k * ry], [cx + rx, cy]),
                        Seg::Close,
                    ]
                })
            }
            "polygon" | "polyline" => {
                let mut lx = Lex { s: n.attr("points").unwrap_or("").as_bytes(), p: 0 };
                let mut pts = Vec::new();
                while let (Some(x), Some(y)) = (lx.number(), lx.number()) {
                    pts.push([x, y]);
                }
                (pts.len() >= 2).then(|| {
                    let mut s = vec![Seg::MoveTo(pts[0])];
                    s.extend(pts[1..].iter().map(|&p| Seg::LineTo(p)));
                    if name == "polygon" {
                        s.push(Seg::Close);
                    }
                    s
                })
            }
            "line" => Some(vec![Seg::MoveTo([num("x1"), num("y1")]), Seg::LineTo([num("x2"), num("y2")])]),
            "use" => {
                let href = n.attr("href").or_else(|| n.attr("xlink:href")).unwrap_or("");
                if let Some(&target) = href.strip_prefix('#').and_then(|h| self.ids.get(h)) {
                    let um = mat_mul(m, [1.0, 0.0, 0.0, 1.0, num("x"), num("y")]);
                    // walk the referenced element even if it lives in <defs>
                    let tn = &self.nodes[target];
                    let tname = tn.name.rsplit(':').next().unwrap_or(&tn.name);
                    if tname == "symbol" {
                        for &c in &tn.children.clone() {
                            self.walk(c, um, &st, &ids);
                        }
                    } else {
                        self.walk_forced(target, um, &st, &ids);
                    }
                }
                None
            }
            _ => None,
        };
        if let Some(segs) = segs {
            self.emit(&segs, m, &st, &ids, name == "line" || name == "polyline");
        }
        for &c in &self.nodes[idx].children.clone() {
            self.walk(c, m, &st, &ids);
        }
        self.depth -= 1;
    }

    /// Like `walk`, but allowed to enter elements that are normally skipped (from `<use>`).
    fn walk_forced(&mut self, idx: usize, m: [f64; 6], parent: &Style, ids: &[String]) {
        let n = &self.nodes[idx];
        let name = n.name.rsplit(':').next().unwrap_or(&n.name);
        if matches!(name, "g" | "defs") {
            let st = self.style_for(n, parent);
            let mut mm = m;
            if let Some(t) = n.attr("transform") {
                mm = mat_mul(m, parse_transform(t));
            }
            for &c in &n.children.clone() {
                self.walk(c, mm, &st, ids);
            }
        } else {
            self.walk(idx, m, parent, ids);
        }
    }

    fn emit(&mut self, segs: &[Seg], m: [f64; 6], st: &Style, ids: &[String], open_only: bool) {
        // to y-up output: flip after the element transform
        let flip = mat_mul([1.0, 0.0, 0.0, -1.0, 0.0, 0.0], m);
        let tsegs: Vec<Seg> = segs
            .iter()
            .map(|s| match *s {
                Seg::MoveTo(p) => Seg::MoveTo(apply(flip, p)),
                Seg::LineTo(p) => Seg::LineTo(apply(flip, p)),
                Seg::QuadTo(c, p) => Seg::QuadTo(apply(flip, c), apply(flip, p)),
                Seg::CubicTo(a, b, p) => Seg::CubicTo(apply(flip, a), apply(flip, b), apply(flip, p)),
                Seg::Close => Seg::Close,
            })
            .collect();
        let id = ids.last().cloned().unwrap_or_default();
        let alpha = st.opacity;
        if let (Some(c), false) = (st.fill, open_only) {
            let contours = flatten(&tsegs, self.tol);
            if !contours.is_empty() {
                self.out.shapes.push(SvgShape {
                    id: id.clone(),
                    path_ids: ids.to_vec(),
                    color: [c[0], c[1], c[2], c[3] * alpha * st.fill_opacity],
                    shape: Shape { contours, fill: st.fill_rule },
                    from_stroke: false,
                });
            }
        }
        if let Some(c) = st.stroke {
            let scale = (m[0] * m[3] - m[1] * m[2]).abs().sqrt();
            let w = st.stroke_width * scale;
            let lines = flatten_open(&tsegs, self.tol);
            let contours = stroke_polylines(&lines, w, st.linejoin, st.linecap, st.miter, self.tol);
            if !contours.is_empty() {
                self.out.shapes.push(SvgShape {
                    id,
                    path_ids: ids.to_vec(),
                    color: [c[0], c[1], c[2], c[3] * alpha],
                    shape: Shape { contours, fill: FillRule::NonZero },
                    from_stroke: true,
                });
            }
        }
    }
}

/// Parse an SVG document. `tol` is the curve flattening tolerance in SVG user units.
pub fn parse_svg(src: &str, tol: f64) -> Result<SvgDoc, String> {
    let nodes = parse_xml(src)?;
    let svg_idx = nodes.iter().position(|n| n.name == "svg" || n.name.ends_with(":svg")).ok_or("no <svg> element found")?;
    let mut ids = HashMap::new();
    let mut css = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if let Some(id) = n.attr("id") {
            ids.insert(id, i);
        }
        if n.name == "style" || n.name.ends_with(":style") {
            parse_css(&n.text, &mut css);
        }
    }
    let svg = &nodes[svg_idx];
    let view_box = svg.attr("viewBox").and_then(|v| {
        let p: Vec<f64> = v.split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()).filter_map(|t| t.parse().ok()).collect();
        (p.len() == 4).then(|| [p[0], p[1], p[2], p[3]])
    });
    let mut w = Walker { nodes: &nodes, ids, css, tol: tol.max(1e-9), out: SvgDoc { view_box, ..Default::default() }, skipped: HashMap::new(), depth: 0 };
    let root_style = Style::default();
    let root = w.style_for(svg, &root_style);
    for &c in &svg.children.clone() {
        w.walk(c, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], &root, &[]);
    }
    let mut skipped: Vec<(String, usize)> = w.skipped.into_iter().collect();
    skipped.sort();
    w.out.skipped = skipped;
    Ok(w.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_commands_relative_and_implicit() {
        let s = parse_path("m10 10 h5 v5 h-5 z M0,0L1-1 .5.5").expect("parse");
        assert_eq!(s[0], Seg::MoveTo([10.0, 10.0]));
        assert_eq!(s[1], Seg::LineTo([15.0, 10.0]));
        assert_eq!(s[3], Seg::LineTo([10.0, 15.0]));
        assert!(s.contains(&Seg::LineTo([1.0, -1.0])));
        assert!(s.contains(&Seg::LineTo([0.5, 0.5])));
    }

    #[test]
    fn arc_flags_without_separators() {
        let s = parse_path("M0 0a5 5 0 1010 0").expect("parse");
        let c = flatten(&s, 0.01);
        let area = signed_area(&c[0]).abs();
        // half disc of radius 5
        assert!((area - std::f64::consts::PI * 12.5).abs() < 0.2, "{area}");
    }

    #[test]
    fn document_shapes_styles_transforms() {
        let src = r##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
  <style>.st0{fill:#ff0000;fill-rule:evenodd}</style>
  <defs><rect id="r" width="10" height="10"/></defs>
  <g id="mark" transform="translate(10,20)">
    <rect class="st0" width="20" height="10"/>
    <circle cx="50" cy="50" r="5" fill="none" stroke="#00f" stroke-width="2"/>
  </g>
  <use href="#r" x="70"/>
  <text>hi</text>
</svg>"##;
        let d = parse_svg(src, 0.01).expect("svg");
        assert_eq!(d.view_box, Some([0.0, 0.0, 100.0, 100.0]));
        assert_eq!(d.shapes.len(), 3, "{:?}", d.shapes.iter().map(|s| &s.id).collect::<Vec<_>>());
        let red = &d.shapes[0];
        assert_eq!(red.color, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(red.shape.fill, FillRule::EvenOdd);
        assert_eq!(red.id, "mark");
        let (mn, mx) = red.shape.bbox().expect("bbox");
        assert_eq!((mn, mx), ([10.0, -30.0], [30.0, -20.0]));
        assert!(d.shapes[1].from_stroke);
        let ring: f64 = d.shapes[1].shape.contours.iter().map(|c| signed_area(c)).sum();
        assert!(ring > 0.0);
        let used = d.shapes[2].shape.bbox().expect("bbox");
        assert_eq!(used.0, [70.0, -10.0]);
        assert_eq!(d.skipped, vec![("text".to_string(), 1)]);
    }
}
