//! CFF (PostScript) outlines: Type 2 charstrings, local/global subroutines, CID-keyed fonts.
//! Widths come from `hmtx`, so the charstring width is parsed and ignored. `seac` accents
//! (deprecated in Type 2) are not supported.

use crate::outline::Seg;
use crate::reader::{Res, R};

#[derive(Debug, Clone)]
struct Index {
    offs: Vec<usize>,
    data: usize,
}

impl Index {
    fn read(d: &[u8], at: usize) -> Res<(Index, usize)> {
        let mut r = R::at(d, at);
        let count = r.u16()? as usize;
        if count == 0 {
            return Ok((Index { offs: vec![1], data: at + 2 }, at + 2));
        }
        let os = r.u8()? as usize;
        if !(1..=4).contains(&os) {
            return Err("bad CFF INDEX offset size".into());
        }
        let mut offs = Vec::with_capacity(count + 1);
        for _ in 0..=count {
            let b = r.bytes(os)?;
            offs.push(b.iter().fold(0usize, |a, &x| (a << 8) | x as usize));
        }
        let data = r.p - 1;
        let end = data + offs[count];
        if end > d.len() {
            return Err("CFF INDEX runs past the table".into());
        }
        Ok((Index { offs, data }, end))
    }
    fn len(&self) -> usize {
        self.offs.len() - 1
    }
    fn get<'a>(&self, d: &'a [u8], i: usize) -> Option<&'a [u8]> {
        if i >= self.len() {
            return None;
        }
        d.get(self.data + self.offs[i]..self.data + self.offs[i + 1])
    }
}

#[derive(Debug, Clone)]
struct Private {
    subrs: Option<Index>,
}

/// A parsed CFF table (owns a copy of its bytes).
#[derive(Debug, Clone)]
pub struct Cff {
    d: Vec<u8>,
    charstrings: Index,
    gsubrs: Index,
    private: Private,
    fd_privates: Vec<Private>,
    fd_select: Option<usize>,
}

type Dict = Vec<(u16, Vec<f64>)>;

fn parse_dict(b: &[u8]) -> Res<Dict> {
    let mut out = Vec::new();
    let mut ops: Vec<f64> = Vec::new();
    let mut i = 0usize;
    let get = |i: usize| b.get(i).copied().ok_or_else(|| "CFF DICT truncated".to_string());
    while i < b.len() {
        let b0 = b[i];
        match b0 {
            0..=21 => {
                let op = if b0 == 12 {
                    i += 1;
                    1200 + get(i)? as u16
                } else {
                    b0 as u16
                };
                out.push((op, std::mem::take(&mut ops)));
                i += 1;
            }
            28 => {
                ops.push(i16::from_be_bytes([get(i + 1)?, get(i + 2)?]) as f64);
                i += 3;
            }
            29 => {
                ops.push(i32::from_be_bytes([get(i + 1)?, get(i + 2)?, get(i + 3)?, get(i + 4)?]) as f64);
                i += 5;
            }
            30 => {
                // real number: nibbles
                let mut s = String::new();
                i += 1;
                'outer: loop {
                    let byte = get(i)?;
                    i += 1;
                    for nib in [byte >> 4, byte & 15] {
                        match nib {
                            0..=9 => s.push((b'0' + nib) as char),
                            0xa => s.push('.'),
                            0xb => s.push('E'),
                            0xc => s.push_str("E-"),
                            0xe => s.push('-'),
                            0xf => break 'outer,
                            _ => {}
                        }
                    }
                }
                ops.push(s.parse::<f64>().unwrap_or(0.0));
            }
            32..=246 => {
                ops.push(b0 as f64 - 139.0);
                i += 1;
            }
            247..=250 => {
                ops.push((b0 as f64 - 247.0) * 256.0 + get(i + 1)? as f64 + 108.0);
                i += 2;
            }
            251..=254 => {
                ops.push(-(b0 as f64 - 251.0) * 256.0 - get(i + 1)? as f64 - 108.0);
                i += 2;
            }
            _ => i += 1,
        }
    }
    Ok(out)
}

fn dict_get(d: &Dict, op: u16) -> Option<&[f64]> {
    d.iter().find(|e| e.0 == op).map(|e| e.1.as_slice())
}

fn read_private(d: &[u8], top: &Dict) -> Res<Private> {
    let Some(p) = dict_get(top, 18) else { return Ok(Private { subrs: None }) };
    if p.len() < 2 {
        return Ok(Private { subrs: None });
    }
    let (size, off) = (p[0] as usize, p[1] as usize);
    let bytes = d.get(off..off + size).ok_or("CFF Private DICT outside the table")?;
    let pd = parse_dict(bytes)?;
    let subrs = match dict_get(&pd, 19).and_then(|v| v.first()) {
        Some(&so) => Some(Index::read(d, off + so as usize)?.0),
        None => None,
    };
    Ok(Private { subrs })
}

fn bias(n: usize) -> i32 {
    if n < 1240 {
        107
    } else if n < 33900 {
        1131
    } else {
        32768
    }
}

impl Cff {
    pub fn parse(tbl: &[u8]) -> Res<Cff> {
        let d = tbl.to_vec();
        let hdr = *d.get(2).ok_or("CFF header truncated")? as usize;
        let (_names, p) = Index::read(&d, hdr)?;
        let (tops, p) = Index::read(&d, p)?;
        let (_strings, p) = Index::read(&d, p)?;
        let (gsubrs, _) = Index::read(&d, p)?;
        let top = parse_dict(tops.get(&d, 0).ok_or("CFF has no Top DICT")?)?;
        let cs_off = dict_get(&top, 17).and_then(|v| v.first()).ok_or("CFF has no CharStrings")?;
        let (charstrings, _) = Index::read(&d, *cs_off as usize)?;
        let private = read_private(&d, &top)?;
        let mut fd_privates = Vec::new();
        let mut fd_select = None;
        if let Some(fa) = dict_get(&top, 1236).and_then(|v| v.first()) {
            let (fds, _) = Index::read(&d, *fa as usize)?;
            for i in 0..fds.len() {
                let fd = parse_dict(fds.get(&d, i).unwrap_or(&[]))?;
                fd_privates.push(read_private(&d, &fd)?);
            }
            fd_select = dict_get(&top, 1237).and_then(|v| v.first()).map(|&v| v as usize);
        }
        Ok(Cff { d, charstrings, gsubrs, private, fd_privates, fd_select })
    }

    fn fd_for(&self, gid: u16) -> Option<usize> {
        let at = self.fd_select?;
        let d = &self.d;
        let mut r = R::at(d, at);
        match r.u8().ok()? {
            0 => d.get(at + 1 + gid as usize).map(|&v| v as usize),
            3 => {
                let n = r.u16().ok()? as usize;
                for i in 0..n {
                    let mut q = R::at(d, at + 3 + 3 * i);
                    let first = q.u16().ok()?;
                    let fd = q.u8().ok()?;
                    let next = R::at(d, at + 3 + 3 * (i + 1)).u16().ok()?;
                    if gid >= first && gid < next {
                        return Some(fd as usize);
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub fn outline(&self, gid: u16) -> Res<Vec<Seg>> {
        let cs = self.charstrings.get(&self.d, gid as usize).ok_or("glyph has no charstring")?;
        let local = match self.fd_for(gid) {
            Some(i) => self.fd_privates.get(i).and_then(|p| p.subrs.as_ref()),
            None => self.private.subrs.as_ref(),
        };
        let mut st = Interp { out: Vec::new(), stack: Vec::new(), x: 0.0, y: 0.0, open: false, nstems: 0, width_done: false, depth: 0 };
        st.run(self, local, cs)?;
        if st.open {
            st.out.push(Seg::Close);
        }
        Ok(st.out)
    }
}

struct Interp {
    out: Vec<Seg>,
    stack: Vec<f64>,
    x: f64,
    y: f64,
    open: bool,
    nstems: usize,
    width_done: bool,
    depth: u32,
}

impl Interp {
    fn move_to(&mut self, dx: f64, dy: f64) {
        if self.open {
            self.out.push(Seg::Close);
        }
        self.x += dx;
        self.y += dy;
        self.out.push(Seg::MoveTo([self.x, self.y]));
        self.open = true;
    }
    fn line_to(&mut self, dx: f64, dy: f64) {
        self.x += dx;
        self.y += dy;
        self.out.push(Seg::LineTo([self.x, self.y]));
    }
    fn curve_to(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        let p1 = [self.x + a, self.y + b];
        let p2 = [p1[0] + c, p1[1] + d];
        let p3 = [p2[0] + e, p2[1] + f];
        self.x = p3[0];
        self.y = p3[1];
        self.out.push(Seg::CubicTo(p1, p2, p3));
    }
    /// Drop the optional leading width argument of the first stack-clearing operator.
    fn width(&mut self, expected_even: bool, n_args: usize) {
        if self.width_done {
            return;
        }
        self.width_done = true;
        let extra = if expected_even { self.stack.len() % 2 == 1 } else { self.stack.len() > n_args };
        if extra && !self.stack.is_empty() {
            self.stack.remove(0);
        }
    }

    fn run(&mut self, cff: &Cff, local: Option<&Index>, cs: &[u8]) -> Res<bool> {
        self.depth += 1;
        if self.depth > 12 {
            return Err("CFF subroutine nesting is too deep".into());
        }
        let d = &cff.d;
        let mut i = 0usize;
        let byte = |i: usize| cs.get(i).copied().ok_or_else(|| "charstring truncated".to_string());
        while i < cs.len() {
            let b0 = cs[i];
            i += 1;
            match b0 {
                32..=246 => self.stack.push(b0 as f64 - 139.0),
                247..=250 => {
                    self.stack.push((b0 as f64 - 247.0) * 256.0 + byte(i)? as f64 + 108.0);
                    i += 1;
                }
                251..=254 => {
                    self.stack.push(-(b0 as f64 - 251.0) * 256.0 - byte(i)? as f64 - 108.0);
                    i += 1;
                }
                28 => {
                    self.stack.push(i16::from_be_bytes([byte(i)?, byte(i + 1)?]) as f64);
                    i += 2;
                }
                255 => {
                    let v = i32::from_be_bytes([byte(i)?, byte(i + 1)?, byte(i + 2)?, byte(i + 3)?]);
                    self.stack.push(v as f64 / 65536.0);
                    i += 4;
                }
                1 | 3 | 18 | 23 => {
                    self.width(true, 0);
                    self.nstems += self.stack.len() / 2;
                    self.stack.clear();
                }
                19 | 20 => {
                    self.width(true, 0);
                    self.nstems += self.stack.len() / 2;
                    self.stack.clear();
                    i += self.nstems.div_ceil(8);
                }
                21 => {
                    self.width(false, 2);
                    let (dx, dy) = (self.arg(0), self.arg(1));
                    self.move_to(dx, dy);
                    self.stack.clear();
                }
                22 => {
                    self.width(false, 1);
                    let dx = self.arg(0);
                    self.move_to(dx, 0.0);
                    self.stack.clear();
                }
                4 => {
                    self.width(false, 1);
                    let dy = self.arg(0);
                    self.move_to(0.0, dy);
                    self.stack.clear();
                }
                5 => {
                    let s = std::mem::take(&mut self.stack);
                    for c in s.chunks_exact(2) {
                        self.line_to(c[0], c[1]);
                    }
                }
                6 | 7 => {
                    let s = std::mem::take(&mut self.stack);
                    let mut horiz = b0 == 6;
                    for &v in &s {
                        if horiz {
                            self.line_to(v, 0.0);
                        } else {
                            self.line_to(0.0, v);
                        }
                        horiz = !horiz;
                    }
                }
                8 => {
                    let s = std::mem::take(&mut self.stack);
                    for c in s.chunks_exact(6) {
                        self.curve_to(c[0], c[1], c[2], c[3], c[4], c[5]);
                    }
                }
                24 => {
                    let s = std::mem::take(&mut self.stack);
                    let nc = s.len().saturating_sub(2) / 6;
                    for c in s[..nc * 6].chunks_exact(6) {
                        self.curve_to(c[0], c[1], c[2], c[3], c[4], c[5]);
                    }
                    if s.len() >= nc * 6 + 2 {
                        self.line_to(s[nc * 6], s[nc * 6 + 1]);
                    }
                }
                25 => {
                    let s = std::mem::take(&mut self.stack);
                    let nl = s.len().saturating_sub(6) / 2;
                    for c in s[..nl * 2].chunks_exact(2) {
                        self.line_to(c[0], c[1]);
                    }
                    if let Some(c) = s.get(nl * 2..nl * 2 + 6) {
                        self.curve_to(c[0], c[1], c[2], c[3], c[4], c[5]);
                    }
                }
                26 => {
                    // vvcurveto: dx1? {dya dxb dyb dyc}+
                    let mut s = std::mem::take(&mut self.stack);
                    let mut dx1 = 0.0;
                    if s.len() % 4 == 1 {
                        dx1 = s.remove(0);
                    }
                    for c in s.chunks_exact(4) {
                        self.curve_to(dx1, c[0], c[1], c[2], 0.0, c[3]);
                        dx1 = 0.0;
                    }
                }
                27 => {
                    // hhcurveto: dy1? {dxa dxb dyb dxc}+
                    let mut s = std::mem::take(&mut self.stack);
                    let mut dy1 = 0.0;
                    if s.len() % 4 == 1 {
                        dy1 = s.remove(0);
                    }
                    for c in s.chunks_exact(4) {
                        self.curve_to(c[0], dy1, c[1], c[2], c[3], 0.0);
                        dy1 = 0.0;
                    }
                }
                30 | 31 => {
                    let s = std::mem::take(&mut self.stack);
                    let mut horiz = b0 == 31;
                    let mut k = 0usize;
                    while k + 4 <= s.len() {
                        let last = k + 4 >= s.len() - 1 && s.len() - (k + 4) == 1;
                        let extra = if last { s[k + 4] } else { 0.0 };
                        if horiz {
                            self.curve_to(s[k], 0.0, s[k + 1], s[k + 2], extra, s[k + 3]);
                        } else {
                            self.curve_to(0.0, s[k], s[k + 1], s[k + 2], s[k + 3], extra);
                        }
                        horiz = !horiz;
                        k += 4;
                    }
                }
                10 | 29 => {
                    let idx = self.stack.pop().ok_or("callsubr with empty stack")?;
                    let (index, bias_n) = if b0 == 10 {
                        let l = local.ok_or("callsubr without local subroutines")?;
                        (l, l.len())
                    } else {
                        (&cff.gsubrs, cff.gsubrs.len())
                    };
                    let n = (idx as i32 + bias(bias_n)) as usize;
                    let sub = index.get(d, n).ok_or("subroutine index out of range")?;
                    if self.run(cff, local, sub)? {
                        self.depth -= 1;
                        return Ok(true);
                    }
                }
                11 => {
                    self.depth -= 1;
                    return Ok(false);
                }
                14 => {
                    self.width(false, 0);
                    if self.stack.len() >= 4 {
                        return Err("CFF seac accents are not supported".into());
                    }
                    if self.open {
                        self.out.push(Seg::Close);
                        self.open = false;
                    }
                    self.stack.clear();
                    self.depth -= 1;
                    return Ok(true);
                }
                12 => {
                    let b1 = byte(i)?;
                    i += 1;
                    let s = std::mem::take(&mut self.stack);
                    let g = |k: usize| s.get(k).copied().unwrap_or(0.0);
                    match b1 {
                        35 => {
                            self.curve_to(g(0), g(1), g(2), g(3), g(4), g(5));
                            self.curve_to(g(6), g(7), g(8), g(9), g(10), g(11));
                        }
                        34 => {
                            // hflex: dx1 dx2 dy2 dx3 dx4 dx5 dx6
                            let y0 = self.y;
                            self.curve_to(g(0), 0.0, g(1), g(2), g(3), 0.0);
                            let dy = y0 - self.y;
                            self.curve_to(g(4), 0.0, g(5), dy, g(6), 0.0);
                        }
                        36 => {
                            // hflex1: dx1 dy1 dx2 dy2 dx3 dx4 dx5 dy5 dx6
                            let y0 = self.y;
                            self.curve_to(g(0), g(1), g(2), g(3), g(4), 0.0);
                            let dy6 = y0 - (self.y + g(7));
                            self.curve_to(g(5), 0.0, g(6), g(7), g(8), dy6);
                        }
                        37 => {
                            // flex1: dx1 dy1 dx2 dy2 dx3 dy3 dx4 dy4 dx5 dy5 d6
                            let (x0, y0) = (self.x, self.y);
                            let sx = g(0) + g(2) + g(4) + g(6) + g(8);
                            let sy = g(1) + g(3) + g(5) + g(7) + g(9);
                            self.curve_to(g(0), g(1), g(2), g(3), g(4), g(5));
                            let (d6x, d6y) = if sx.abs() > sy.abs() { (g(10), y0 - (self.y + g(7) + g(9))) } else { (x0 - (self.x + g(6) + g(8)), g(10)) };
                            self.curve_to(g(6), g(7), g(8), g(9), d6x, d6y);
                        }
                        _ => {
                            // arithmetic / storage operators are vanishingly rare in fonts; ignore
                        }
                    }
                }
                _ => {
                    self.stack.clear();
                }
            }
        }
        self.depth -= 1;
        Ok(false)
    }

    fn arg(&self, i: usize) -> f64 {
        self.stack.get(i).copied().unwrap_or(0.0)
    }
}
