//! A small, dependency-free OpenType reader: just what is needed to turn text into outlines.
//!
//! Supported: TrueType (`glyf`) and CFF (`CFF `) outlines, TrueType collections, WOFF 1.0,
//! `cmap` formats 0/4/6/12, horizontal metrics, `kern` (format 0) and `GPOS` pair kerning
//! (formats 1 and 2, extension lookups), variable fonts (`fvar`, `avar`, `gvar` with IUP,
//! `HVAR`, and variable GPOS kerning through `GDEF`'s item variation store), font names and
//! the OS/2 embedding flags. Not supported: shaping (ligatures, complex scripts), `CFF2`,
//! WOFF2, bitmap or colour glyphs.

use crate::cff::Cff;
use crate::outline::Seg;
use crate::reader::{Res, R};
use std::collections::HashMap;

/// A variation axis from `fvar`.
#[derive(Debug, Clone, PartialEq)]
pub struct Axis {
    pub tag: String,
    pub name: String,
    pub min: f64,
    pub default: f64,
    pub max: f64,
    pub hidden: bool,
}

/// A named instance from `fvar` (for example "Bold" or "Condensed Black").
#[derive(Debug, Clone, PartialEq)]
pub struct NamedInstance {
    pub name: String,
    /// Design coordinates, one per axis.
    pub coords: Vec<f64>,
}

/// One pair adjustment in font units.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PairAdjust {
    /// Added to the first glyph's advance.
    pub first_advance: f64,
    /// Moves the first glyph (not the pen).
    pub first_offset: f64,
    /// Added to the second glyph's advance.
    pub second_advance: f64,
    /// Moves the second glyph (not the pen).
    pub second_offset: f64,
}

impl PairAdjust {
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
    fn add(&mut self, o: PairAdjust) {
        self.first_advance += o.first_advance;
        self.first_offset += o.first_offset;
        self.second_advance += o.second_advance;
        self.second_offset += o.second_offset;
    }
}

#[derive(Debug, Clone)]
struct Gvar {
    axis_count: usize,
    shared: Vec<Vec<f64>>,
    glyph_count: usize,
    long_offsets: bool,
    offsets_at: usize,
    data_at: usize,
}

/// A parsed font. Owns its bytes.
pub struct Font {
    data: Vec<u8>,
    tables: HashMap<[u8; 4], (usize, usize)>,
    pub units_per_em: f64,
    pub num_glyphs: u16,
    pub ascender: f64,
    pub descender: f64,
    pub line_gap: f64,
    pub cap_height: f64,
    pub x_height: f64,
    pub family: String,
    pub full_name: String,
    pub style_name: String,
    /// OS/2 `fsType` embedding flags (0 = installable; 2 = restricted license embedding).
    pub fs_type: u16,
    pub axes: Vec<Axis>,
    pub instances: Vec<NamedInstance>,
    loca_long: bool,
    n_hmetrics: usize,
    cmap: Option<(usize, u16)>,
    avar: Vec<Vec<(f64, f64)>>,
    coords: Vec<f64>,
    gvar: Option<Gvar>,
    hvar: Option<usize>,
    gdef_store: Option<usize>,
    gdef_classes: Option<usize>,
    gpos_lookups: Vec<usize>,
    rvrn_lookups: Vec<usize>,
    kern_pairs: HashMap<(u16, u16), f64>,
    cff: Option<Cff>,
}

impl std::fmt::Debug for Font {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Font")
            .field("family", &self.family)
            .field("style", &self.style_name)
            .field("units_per_em", &self.units_per_em)
            .field("num_glyphs", &self.num_glyphs)
            .field("axes", &self.axes.iter().map(|a| a.tag.as_str()).collect::<Vec<_>>())
            .field("cff", &self.cff.is_some())
            .finish_non_exhaustive()
    }
}

fn tag_str(t: [u8; 4]) -> String {
    t.iter().map(|&b| b as char).collect::<String>().trim_end().to_string()
}

fn f2dot14_round(v: f64) -> f64 {
    (v * 16384.0).round() / 16384.0
}

impl Font {
    /// Parse a font file (TTF, OTF, TTC with `index`, or WOFF).
    pub fn parse(data: Vec<u8>, index: u32) -> Res<Font> {
        let data = match data.get(0..4) {
            Some(b"wOFF") => crate::woff::decode_woff(&data)?,
            Some(b"wOF2") => {
                return Err("WOFF2 fonts are not supported: convert to TTF/OTF first (for example `fonttools ttLib.woff2 decompress`)".into())
            }
            Some(_) => data,
            None => return Err("not a font file (too short)".into()),
        };
        let mut r = R::new(&data);
        let mut dir = 0usize;
        if r.tag()? == *b"ttcf" {
            r.skip(4);
            let n = r.u32()?;
            if index >= n {
                return Err(format!("font collection has {n} fonts; index {index} is out of range"));
            }
            r.skip(4 * index as usize);
            dir = r.u32()? as usize;
        } else if index != 0 {
            return Err("font index is only valid for collections (.ttc)".into());
        }
        let mut r = R::at(&data, dir);
        let ver = r.u32()?;
        if ver != 0x0001_0000 && ver != u32::from_be_bytes(*b"OTTO") && ver != u32::from_be_bytes(*b"true") {
            return Err("not a TrueType/OpenType font".into());
        }
        let n = r.u16()? as usize;
        r.skip(6);
        let mut tables = HashMap::new();
        for _ in 0..n {
            let tag = r.tag()?;
            r.skip(4);
            let off = r.u32()? as usize;
            let len = r.u32()? as usize;
            if off.checked_add(len).is_none_or(|e| e > data.len()) {
                return Err(format!("table {} is outside the file", tag_str(tag)));
            }
            tables.insert(tag, (off, len));
        }
        let mut f = Font {
            data,
            tables,
            units_per_em: 1000.0,
            num_glyphs: 0,
            ascender: 0.0,
            descender: 0.0,
            line_gap: 0.0,
            cap_height: 0.0,
            x_height: 0.0,
            family: String::new(),
            full_name: String::new(),
            style_name: String::new(),
            fs_type: 0,
            axes: Vec::new(),
            instances: Vec::new(),
            loca_long: false,
            n_hmetrics: 0,
            cmap: None,
            avar: Vec::new(),
            coords: Vec::new(),
            gvar: None,
            hvar: None,
            gdef_store: None,
            gdef_classes: None,
            gpos_lookups: Vec::new(),
            rvrn_lookups: Vec::new(),
            kern_pairs: HashMap::new(),
            cff: None,
        };
        f.load()?;
        Ok(f)
    }

    fn table(&self, tag: &[u8; 4]) -> Option<usize> {
        self.tables.get(tag).map(|t| t.0)
    }

    fn table_slice(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        self.tables.get(tag).map(|&(o, l)| &self.data[o..o + l])
    }

    pub fn has_table(&self, tag: &str) -> bool {
        let mut t = [b' '; 4];
        for (i, b) in tag.bytes().take(4).enumerate() {
            t[i] = b;
        }
        self.tables.contains_key(&t)
    }

    fn load(&mut self) -> Res<()> {
        let d = &self.data;
        let head = self.table(b"head").ok_or("font has no head table")?;
        let upem = R::at(d, head + 18).u16()?;
        self.units_per_em = if upem == 0 { 1000.0 } else { upem as f64 };
        self.loca_long = R::at(d, head + 50).i16()? != 0;
        let maxp = self.table(b"maxp").ok_or("font has no maxp table")?;
        self.num_glyphs = R::at(d, maxp + 4).u16()?;
        if let Some(hh) = self.table(b"hhea") {
            self.ascender = R::at(d, hh + 4).i16()? as f64;
            self.descender = R::at(d, hh + 6).i16()? as f64;
            self.line_gap = R::at(d, hh + 8).i16()? as f64;
            self.n_hmetrics = R::at(d, hh + 34).u16()? as usize;
        }
        if let Some((os2, len)) = self.tables.get(b"OS/2").copied() {
            let mut r = R::at(d, os2);
            let ver = r.u16()?;
            self.fs_type = R::at(d, os2 + 8).u16()?;
            if len >= 78 {
                let sel = R::at(d, os2 + 62).u16()?;
                let ta = R::at(d, os2 + 68).i16()? as f64;
                let td = R::at(d, os2 + 70).i16()? as f64;
                let tg = R::at(d, os2 + 72).i16()? as f64;
                if sel & 0x80 != 0 || self.ascender == 0.0 {
                    self.ascender = ta;
                    self.descender = td;
                    self.line_gap = tg;
                }
            }
            if ver >= 2 && len >= 90 {
                self.x_height = R::at(d, os2 + 86).i16()? as f64;
                self.cap_height = R::at(d, os2 + 88).i16()? as f64;
            }
        }
        if self.ascender == 0.0 && self.descender == 0.0 {
            self.ascender = self.units_per_em * 0.8;
            self.descender = -self.units_per_em * 0.2;
        }
        self.load_names();
        self.load_cmap()?;
        if self.tables.contains_key(b"CFF ") {
            let s = self.table_slice(b"CFF ").ok_or("CFF table missing")?;
            self.cff = Some(Cff::parse(s)?);
        } else if self.tables.contains_key(b"CFF2") {
            return Err("CFF2 (variable PostScript) fonts are not supported yet: use the TrueType (glyf) version of the font".into());
        } else if !self.tables.contains_key(b"glyf") || !self.tables.contains_key(b"loca") {
            return Err("font has no glyf/loca or CFF outlines (bitmap-only fonts are not supported)".into());
        }
        self.load_fvar()?;
        self.load_kern()?;
        self.load_gpos()?;
        if self.cap_height == 0.0 {
            self.cap_height = self.glyph_bounds_y(self.glyph_index('H')).map_or(self.ascender * 0.9, |b| b.1);
        }
        if self.x_height == 0.0 {
            self.x_height = self.glyph_bounds_y(self.glyph_index('x')).map_or(self.ascender * 0.6, |b| b.1);
        }
        Ok(())
    }

    fn glyph_bounds_y(&self, gid: u16) -> Option<(f64, f64)> {
        if gid == 0 {
            return None;
        }
        let o = self.outline(gid).ok()?;
        let ys = crate::outline::flatten(&o, 1.0).into_iter().flatten().map(|p| p[1]);
        let (mut lo, mut hi) = (f64::MAX, f64::MIN);
        for y in ys {
            lo = lo.min(y);
            hi = hi.max(y);
        }
        (lo <= hi).then_some((lo, hi))
    }

    // ---------------------------------------------------------------- names

    fn load_names(&mut self) {
        let get = |id: u16| self.name(id);
        let fam = get(16).or_else(|| get(1)).unwrap_or_default();
        let sub = get(17).or_else(|| get(2)).unwrap_or_default();
        let full = get(4).unwrap_or_else(|| format!("{fam} {sub}"));
        self.family = fam;
        self.style_name = sub;
        self.full_name = full;
    }

    /// Read a string from the `name` table (Windows Unicode preferred, English first).
    pub fn name(&self, id: u16) -> Option<String> {
        let off = self.table(b"name")?;
        let d = &self.data;
        let mut r = R::at(d, off + 2);
        let count = r.u16().ok()?;
        let storage = off + r.u16().ok()? as usize;
        let mut best: Option<(i32, String)> = None;
        for _ in 0..count {
            let (pid, eid, lid, nid, len, so) =
                (r.u16().ok()?, r.u16().ok()?, r.u16().ok()?, r.u16().ok()?, r.u16().ok()? as usize, r.u16().ok()? as usize);
            if nid != id {
                continue;
            }
            let bytes = d.get(storage + so..storage + so + len)?;
            let (score, s) = match (pid, eid) {
                (3, 1) | (3, 10) | (0, _) => {
                    let u: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                    let s = String::from_utf16_lossy(&u);
                    (if pid == 3 && lid == 0x409 { 3 } else if pid == 3 { 2 } else { 1 }, s)
                }
                (1, 0) => (0, bytes.iter().map(|&b| if b < 128 { b as char } else { '?' }).collect()),
                _ => continue,
            };
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, s));
            }
        }
        best.map(|b| b.1)
    }

    // ---------------------------------------------------------------- cmap

    fn load_cmap(&mut self) -> Res<()> {
        let Some(off) = self.table(b"cmap") else {
            return Err("font has no cmap table".into());
        };
        let d = &self.data;
        let mut r = R::at(d, off + 2);
        let n = r.u16()?;
        let mut best: Option<(i32, usize, u16)> = None;
        for _ in 0..n {
            let pid = r.u16()?;
            let eid = r.u16()?;
            let so = off + r.u32()? as usize;
            let fmt = R::at(d, so).u16()?;
            if !matches!(fmt, 0 | 4 | 6 | 12) {
                continue;
            }
            let score = match (pid, eid, fmt) {
                (3, 10, 12) | (0, 4, 12) | (0, 6, 12) => 10,
                (0, _, 12) => 9,
                (3, 1, _) => 8,
                (0, _, _) => 7,
                (3, 0, _) => 5,
                (1, 0, _) => 2,
                _ => 1,
            };
            if best.is_none_or(|b| score > b.0) {
                best = Some((score, so, fmt));
            }
        }
        self.cmap = best.map(|b| (b.1, b.2));
        Ok(())
    }

    /// Glyph id for a character (0 = `.notdef`, i.e. missing), after the required variation
    /// alternates (`rvrn`) a variable font asks for at the current coordinates.
    pub fn glyph_index(&self, ch: char) -> u16 {
        let g = self.cmap_lookup(ch as u32).unwrap_or(0);
        if g == 0 || self.rvrn_lookups.is_empty() {
            return g;
        }
        self.rvrn_lookups.iter().fold(g, |g, &lo| single_subst(&self.data, lo, g).unwrap_or(g))
    }

    /// Glyph id straight from `cmap` (no substitutions).
    pub fn cmap_index(&self, ch: char) -> u16 {
        self.cmap_lookup(ch as u32).unwrap_or(0)
    }

    fn cmap_lookup(&self, c: u32) -> Option<u16> {
        let (so, fmt) = self.cmap?;
        let d = &self.data;
        match fmt {
            0 => (c < 256).then(|| d.get(so + 6 + c as usize).map(|&g| g as u16)).flatten(),
            6 => {
                let mut r = R::at(d, so + 6);
                let first = r.u16().ok()? as u32;
                let count = r.u16().ok()? as u32;
                (c >= first && c < first + count).then(|| R::at(d, so + 10 + 2 * (c - first) as usize).u16().ok()).flatten()
            }
            4 => {
                if c > 0xFFFF {
                    return None;
                }
                let segx2 = R::at(d, so + 6).u16().ok()? as usize;
                let seg = segx2 / 2;
                let ends = so + 14;
                let starts = ends + segx2 + 2;
                let deltas = starts + segx2;
                let ranges = deltas + segx2;
                // binary search on endCode
                let (mut lo, mut hi) = (0usize, seg);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if (R::at(d, ends + 2 * mid).u16().ok()? as u32) < c {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo >= seg {
                    return None;
                }
                let i = lo;
                let start = R::at(d, starts + 2 * i).u16().ok()? as u32;
                if c < start {
                    return None;
                }
                let delta = R::at(d, deltas + 2 * i).u16().ok()?;
                let ro = R::at(d, ranges + 2 * i).u16().ok()? as usize;
                if ro == 0 {
                    Some((c as u16).wrapping_add(delta))
                } else {
                    let at = ranges + 2 * i + ro + 2 * (c - start) as usize;
                    let g = R::at(d, at).u16().ok()?;
                    (g != 0).then(|| g.wrapping_add(delta))
                }
            }
            12 => {
                let n = R::at(d, so + 12).u32().ok()? as usize;
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let mut r = R::at(d, so + 16 + 12 * mid);
                    let (s, e, g) = (r.u32().ok()?, r.u32().ok()?, r.u32().ok()?);
                    if c < s {
                        hi = mid;
                    } else if c > e {
                        lo = mid + 1;
                    } else {
                        return u16::try_from(g + (c - s)).ok();
                    }
                }
                None
            }
            _ => None,
        }
    }

    // ---------------------------------------------------------------- variations

    fn load_fvar(&mut self) -> Res<()> {
        let Some(off) = self.table(b"fvar") else { return Ok(()) };
        let d = &self.data;
        let mut r = R::at(d, off + 4);
        let axes_at = off + r.u16()? as usize;
        r.skip(2);
        let axis_count = r.u16()? as usize;
        let axis_size = r.u16()? as usize;
        let inst_count = r.u16()? as usize;
        let inst_size = r.u16()? as usize;
        let mut axes = Vec::new();
        for i in 0..axis_count {
            let mut r = R::at(d, axes_at + i * axis_size);
            let tag = tag_str(r.tag()?);
            let min = r.fixed()?;
            let default = r.fixed()?;
            let max = r.fixed()?;
            let flags = r.u16()?;
            let nid = r.u16()?;
            let name = self.name(nid).unwrap_or_else(|| tag.clone());
            axes.push(Axis { tag, name, min, default, max, hidden: flags & 1 != 0 });
        }
        let inst_at = axes_at + axis_count * axis_size;
        let mut instances = Vec::new();
        for i in 0..inst_count {
            let mut r = R::at(d, inst_at + i * inst_size);
            let nid = r.u16()?;
            r.skip(2);
            let mut coords = Vec::with_capacity(axis_count);
            for _ in 0..axis_count {
                coords.push(r.fixed()?);
            }
            instances.push(NamedInstance { name: self.name(nid).unwrap_or_else(|| format!("instance {i}")), coords });
        }
        let mut avar = vec![Vec::new(); axis_count];
        if let Some(ao) = self.table(b"avar") {
            let mut r = R::at(d, ao + 6);
            let n = r.u16()? as usize;
            for map in avar.iter_mut().take(n) {
                let pairs = r.u16()?;
                for _ in 0..pairs {
                    map.push((r.f2dot14()?, r.f2dot14()?));
                }
            }
        }
        if let Some(go) = self.table(b"gvar") {
            let mut r = R::at(d, go + 4);
            let ac = r.u16()? as usize;
            let sc = r.u16()? as usize;
            let sat = go + r.u32()? as usize;
            let gc = r.u16()? as usize;
            let flags = r.u16()?;
            let data_at = go + r.u32()? as usize;
            let mut shared = Vec::with_capacity(sc);
            let mut sr = R::at(d, sat);
            for _ in 0..sc {
                let mut t = Vec::with_capacity(ac);
                for _ in 0..ac {
                    t.push(sr.f2dot14()?);
                }
                shared.push(t);
            }
            self.gvar = Some(Gvar { axis_count: ac, shared, glyph_count: gc, long_offsets: flags & 1 != 0, offsets_at: go + 20, data_at });
        }
        if let Some(ho) = self.table(b"HVAR") {
            self.hvar = Some(ho);
        }
        self.coords = vec![0.0; axis_count];
        self.axes = axes;
        self.instances = instances;
        self.avar = avar;
        Ok(())
    }

    pub fn is_variable(&self) -> bool {
        !self.axes.is_empty()
    }

    /// Current normalized coordinates (one per axis, -1..1).
    pub fn normalized_coords(&self) -> &[f64] {
        &self.coords
    }

    /// Set design-space coordinates by axis tag, e.g. `[("wght", 800.0)]`. Unset axes use
    /// their default; values are clamped to the axis range. Unknown tags are an error.
    pub fn set_variations(&mut self, settings: &[(String, f64)]) -> Res<()> {
        if settings.is_empty() {
            self.coords = vec![0.0; self.axes.len()];
            self.refresh_layout_lookups();
            return Ok(());
        }
        if self.axes.is_empty() {
            return Err("font is not variable (it has no fvar axes)".into());
        }
        let mut user: Vec<f64> = self.axes.iter().map(|a| a.default).collect();
        for (tag, v) in settings {
            let Some(i) = self.axes.iter().position(|a| a.tag == *tag) else {
                let tags: Vec<&str> = self.axes.iter().map(|a| a.tag.as_str()).collect();
                return Err(format!("unknown variation axis `{tag}` (this font has: {})", tags.join(", ")));
            };
            user[i] = *v;
        }
        self.set_design_coords(&user);
        Ok(())
    }

    /// Select a named instance such as "Bold" (case-insensitive; spaces ignored).
    pub fn set_instance(&mut self, name: &str) -> Res<()> {
        let key = |s: &str| s.to_ascii_lowercase().replace([' ', '-', '_'], "");
        let want = key(name);
        let Some(inst) = self.instances.iter().find(|i| key(&i.name) == want).cloned() else {
            let names: Vec<&str> = self.instances.iter().map(|i| i.name.as_str()).collect();
            return Err(if names.is_empty() {
                "font has no named instances".into()
            } else {
                format!("unknown instance `{name}` (this font has: {})", names.join(", "))
            });
        };
        self.set_design_coords(&inst.coords);
        Ok(())
    }

    fn set_design_coords(&mut self, user: &[f64]) {
        self.coords = self
            .axes
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let v = user.get(i).copied().unwrap_or(a.default).clamp(a.min, a.max);
                let mut n = if v < a.default {
                    if a.default > a.min { (v - a.default) / (a.default - a.min) } else { 0.0 }
                } else if a.max > a.default {
                    (v - a.default) / (a.max - a.default)
                } else {
                    0.0
                };
                n = f2dot14_round(n);
                if let Some(map) = self.avar.get(i).filter(|m| m.len() >= 2) {
                    n = f2dot14_round(piecewise(map, n));
                }
                n
            })
            .collect();
        self.refresh_layout_lookups();
    }

    fn varied(&self) -> bool {
        self.coords.iter().any(|&c| c != 0.0)
    }

    // ---------------------------------------------------------------- metrics

    fn hmtx(&self, gid: u16) -> (f64, f64) {
        let Some(off) = self.table(b"hmtx") else { return (self.units_per_em * 0.5, 0.0) };
        let d = &self.data;
        let n = self.n_hmetrics.max(1);
        let g = gid as usize;
        if g < n {
            let mut r = R::at(d, off + 4 * g);
            (r.u16().unwrap_or(0) as f64, r.i16().unwrap_or(0) as f64)
        } else {
            let adv = R::at(d, off + 4 * (n - 1)).u16().unwrap_or(0) as f64;
            let lsb = R::at(d, off + 4 * n + 2 * (g - n)).i16().unwrap_or(0) as f64;
            (adv, lsb)
        }
    }

    /// Horizontal advance in font units (with variations applied).
    pub fn advance(&self, gid: u16) -> f64 {
        let (adv, _) = self.hmtx(gid);
        if !self.varied() {
            return adv;
        }
        if let Some(h) = self.hvar {
            if let Some(dlt) = self.hvar_delta(h, gid) {
                return adv + dlt;
            }
        }
        if self.cff.is_none() {
            if let Ok(g) = self.glyf_glyph(gid, 0) {
                return g.phantom[1][0] - g.phantom[0][0];
            }
        }
        adv
    }

    fn hvar_delta(&self, h: usize, gid: u16) -> Option<f64> {
        let d = &self.data;
        let mut r = R::at(d, h + 4);
        let store = h + r.u32().ok()? as usize;
        let map = r.u32().ok()? as usize;
        let (outer, inner) = if map == 0 { (0u16, gid) } else { delta_set_index(d, h + map, gid as u32)? };
        Some(self.ivs_delta(store, outer, inner))
    }

    fn region_scalar(&self, coord: &[f64], start: f64, peak: f64, end: f64, i: usize) -> f64 {
        let v = coord.get(i).copied().unwrap_or(0.0);
        if peak == 0.0 || start > peak || peak > end || (start < 0.0 && end > 0.0) || v == peak {
            return 1.0;
        }
        if v <= start || v >= end {
            return 0.0;
        }
        if v < peak {
            (v - start) / (peak - start)
        } else {
            (end - v) / (end - peak)
        }
    }

    /// Delta from an ItemVariationStore at absolute offset `store`.
    fn ivs_delta(&self, store: usize, outer: u16, inner: u16) -> f64 {
        let d = &self.data;
        let run = || -> Res<f64> {
            let mut r = R::at(d, store + 2);
            let regions = store + r.u32()? as usize;
            let n_data = r.u16()?;
            if outer >= n_data {
                return Ok(0.0);
            }
            let ivd = store + R::at(d, store + 8 + 4 * outer as usize).u32()? as usize;
            let mut r = R::at(d, ivd);
            let item_count = r.u16()?;
            let wdc = r.u16()?;
            let long = wdc & 0x8000 != 0;
            let words = (wdc & 0x7FFF) as usize;
            let ric = r.u16()? as usize;
            if inner >= item_count {
                return Ok(0.0);
            }
            let mut ri = Vec::with_capacity(ric);
            for _ in 0..ric {
                ri.push(r.u16()? as usize);
            }
            let (wsize, ssize) = if long { (4, 2) } else { (2, 1) };
            let row = words * wsize + (ric - words.min(ric)) * ssize;
            let mut dr = R::at(d, r.p + row * inner as usize);
            let mut rr = R::at(d, regions);
            let axis_count = rr.u16()? as usize;
            let mut total = 0.0;
            for (k, &reg) in ri.iter().enumerate() {
                let delta = if k < words {
                    if long { dr.i32()? as f64 } else { dr.i16()? as f64 }
                } else if long {
                    dr.i16()? as f64
                } else {
                    dr.i8()? as f64
                };
                if delta == 0.0 {
                    continue;
                }
                let mut s = 1.0;
                let rb = regions + 4 + reg * axis_count * 6;
                for a in 0..axis_count {
                    let mut q = R::at(d, rb + a * 6);
                    let (st, pk, en) = (q.f2dot14()?, q.f2dot14()?, q.f2dot14()?);
                    s *= self.region_scalar(&self.coords, st, pk, en, a);
                    if s == 0.0 {
                        break;
                    }
                }
                total += s * delta;
            }
            Ok(total)
        };
        run().unwrap_or(0.0)
    }

    // ---------------------------------------------------------------- outlines

    /// Outline of a glyph in font units (y up), with variations applied.
    pub fn outline(&self, gid: u16) -> Res<Vec<Seg>> {
        if gid >= self.num_glyphs {
            return Ok(Vec::new());
        }
        if let Some(cff) = &self.cff {
            return cff.outline(gid);
        }
        let g = self.glyf_glyph(gid, 0)?;
        let shift = g.phantom[0][0];
        let mut segs = Vec::new();
        let mut start = 0usize;
        for &end in &g.ends {
            if end + 1 > g.pts.len() || end < start {
                start = end + 1;
                continue;
            }
            contour_segs(&g.pts[start..=end], &g.on[start..=end], shift, &mut segs);
            start = end + 1;
        }
        Ok(segs)
    }

    fn glyf_range(&self, gid: u16) -> Res<(usize, usize)> {
        let (loca, _) = *self.tables.get(b"loca").ok_or("no loca table")?;
        let (glyf, glen) = *self.tables.get(b"glyf").ok_or("no glyf table")?;
        let d = &self.data;
        let g = gid as usize;
        let (a, b) = if self.loca_long {
            (R::at(d, loca + 4 * g).u32()? as usize, R::at(d, loca + 4 * g + 4).u32()? as usize)
        } else {
            (R::at(d, loca + 2 * g).u16()? as usize * 2, R::at(d, loca + 2 * g + 2).u16()? as usize * 2)
        };
        if b < a || b > glen {
            return Err(format!("glyph {gid} has a bad loca entry"));
        }
        Ok((glyf + a, b - a))
    }

    fn glyf_glyph(&self, gid: u16, depth: u32) -> Res<GlyfGlyph> {
        if depth > 8 {
            return Err("composite glyph nesting is too deep".into());
        }
        let d = &self.data;
        let (at, len) = self.glyf_range(gid)?;
        let (adv, lsb) = self.hmtx(gid);
        let mut g = GlyfGlyph::default();
        let mut comps: Vec<Comp> = Vec::new();
        let mut x_min = 0.0;
        if len >= 10 {
            let mut r = R::at(d, at);
            let nc = r.i16()?;
            x_min = r.i16()? as f64;
            r.skip(6);
            if nc >= 0 {
                parse_simple(&mut r, nc as usize, &mut g)?;
            } else {
                comps = parse_composite(&mut r)?;
            }
        }
        // points the variation data addresses: outline points or component offsets, then phantoms
        let mut vpts: Vec<[f64; 2]> = if comps.is_empty() { g.pts.clone() } else { comps.iter().map(|c| [c.dx, c.dy]).collect() };
        let pp1 = x_min - lsb;
        vpts.extend_from_slice(&[[pp1, 0.0], [pp1 + adv, 0.0], [0.0, 0.0], [0.0, 0.0]]);
        if self.varied() {
            let ends: Vec<usize> = if comps.is_empty() { g.ends.clone() } else { (0..comps.len()).collect() };
            if let Some(deltas) = self.gvar_deltas(gid, &vpts, &ends)? {
                for (p, dl) in vpts.iter_mut().zip(deltas) {
                    p[0] += dl[0];
                    p[1] += dl[1];
                }
            }
        }
        let n = vpts.len();
        g.phantom = [vpts[n - 4], vpts[n - 3], vpts[n - 2], vpts[n - 1]];
        if comps.is_empty() {
            g.pts.copy_from_slice(&vpts[..n - 4]);
            return Ok(g);
        }
        for (ci, c) in comps.iter().enumerate() {
            let child = self.glyf_glyph(c.gid, depth + 1)?;
            let m = c.m;
            let mut pts: Vec<[f64; 2]> = child.pts.iter().map(|p| [m[0] * p[0] + m[2] * p[1], m[1] * p[0] + m[3] * p[1]]).collect();
            let (mut ox, mut oy) = (vpts[ci][0], vpts[ci][1]);
            if c.flags & 2 == 0 {
                // point matching: parent point `dx` meets child point `dy`
                let pa = g.pts.get(c.dx as usize).copied().unwrap_or([0.0, 0.0]);
                let pb = pts.get(c.dy as usize).copied().unwrap_or([0.0, 0.0]);
                ox = pa[0] - pb[0];
                oy = pa[1] - pb[1];
            } else if c.flags & 0x800 != 0 && c.flags & 0x1000 == 0 {
                let (x, y) = (ox, oy);
                ox = m[0] * x + m[2] * y;
                oy = m[1] * x + m[3] * y;
            }
            for p in &mut pts {
                p[0] += ox;
                p[1] += oy;
            }
            let base = g.pts.len();
            g.pts.extend(pts);
            g.on.extend(child.on.iter().copied());
            g.ends.extend(child.ends.iter().map(|e| e + base));
            if c.flags & 0x200 != 0 {
                // USE_MY_METRICS: the component's phantom points (untransformed, as HarfBuzz
                // does) become the glyph's metrics
                g.phantom = child.phantom;
            }
        }
        Ok(g)
    }

    fn gvar_deltas(&self, gid: u16, pts: &[[f64; 2]], ends: &[usize]) -> Res<Option<Vec<[f64; 2]>>> {
        let Some(gv) = &self.gvar else { return Ok(None) };
        if gid as usize >= gv.glyph_count {
            return Ok(None);
        }
        let d = &self.data;
        let (a, b) = if gv.long_offsets {
            let mut r = R::at(d, gv.offsets_at + 4 * gid as usize);
            (r.u32()? as usize, r.u32()? as usize)
        } else {
            let mut r = R::at(d, gv.offsets_at + 2 * gid as usize);
            (r.u16()? as usize * 2, r.u16()? as usize * 2)
        };
        if b <= a {
            return Ok(None);
        }
        let base = gv.data_at + a;
        let n = pts.len();
        let mut r = R::at(d, base);
        let tvc = r.u16()?;
        let count = (tvc & 0x0FFF) as usize;
        let mut data = base + r.u16()? as usize;
        let shared_points: Option<Vec<usize>> = if tvc & 0x8000 != 0 {
            let mut sr = R::at(d, data);
            let p = read_packed_points(&mut sr)?;
            data = sr.p;
            Some(p)
        } else {
            None
        };
        let mut out = vec![[0.0f64; 2]; n];
        let mut any = false;
        for _ in 0..count {
            let size = r.u16()? as usize;
            let ti = r.u16()?;
            let peak: Vec<f64> = if ti & 0x8000 != 0 {
                (0..gv.axis_count).map(|_| r.f2dot14()).collect::<Res<_>>()?
            } else {
                gv.shared.get((ti & 0x0FFF) as usize).cloned().ok_or("bad shared tuple index")?
            };
            let inter: Option<(Vec<f64>, Vec<f64>)> = if ti & 0x4000 != 0 {
                let s = (0..gv.axis_count).map(|_| r.f2dot14()).collect::<Res<Vec<_>>>()?;
                let e = (0..gv.axis_count).map(|_| r.f2dot14()).collect::<Res<Vec<_>>>()?;
                Some((s, e))
            } else {
                None
            };
            let this = data;
            data += size;
            let scalar = tuple_scalar(&self.coords, &peak, inter.as_ref());
            if scalar == 0.0 {
                continue;
            }
            let mut tr = R::at(d, this);
            let private;
            let points: Option<&Vec<usize>> = if ti & 0x2000 != 0 {
                private = read_packed_points(&mut tr)?;
                Some(&private)
            } else {
                shared_points.as_ref()
            };
            let all = points.is_none_or(|p| p.is_empty());
            let m = if all { n } else { points.map_or(n, |p| p.len()) };
            let dx = read_packed_deltas(&mut tr, m)?;
            let dy = read_packed_deltas(&mut tr, m)?;
            any = true;
            if all {
                for i in 0..n {
                    out[i][0] += dx[i] * scalar;
                    out[i][1] += dy[i] * scalar;
                }
            } else {
                let idx = points.map(|p| p.as_slice()).unwrap_or(&[]);
                let mut tdx = vec![0.0; n];
                let mut tdy = vec![0.0; n];
                let mut touched = vec![false; n];
                for (k, &pi) in idx.iter().enumerate() {
                    if pi < n {
                        tdx[pi] += dx[k];
                        tdy[pi] += dy[k];
                        touched[pi] = true;
                    }
                }
                iup(pts, ends, &mut tdx, &mut tdy, &touched);
                for i in 0..n {
                    out[i][0] += tdx[i] * scalar;
                    out[i][1] += tdy[i] * scalar;
                }
            }
        }
        Ok(any.then_some(out))
    }

    // ---------------------------------------------------------------- kerning

    fn load_kern(&mut self) -> Res<()> {
        let Some((off, len)) = self.tables.get(b"kern").copied() else { return Ok(()) };
        let d = &self.data;
        let end = off + len;
        let v = R::at(d, off).u16()?;
        let (mut p, n, apple) = if v == 0 {
            (off + 4, R::at(d, off + 2).u16()? as usize, false)
        } else {
            (off + 8, R::at(d, off + 4).u32()? as usize, true)
        };
        for _ in 0..n {
            if p + 6 > end {
                break;
            }
            let mut r = R::at(d, p);
            let (sub_len, format, horizontal, cross) = if apple {
                let l = r.u32()? as usize;
                let cov = r.u16()?;
                r.skip(2);
                (l, cov & 0xFF, cov & 0x8000 == 0, cov & 0x4000 != 0)
            } else {
                r.skip(2);
                let l = r.u16()? as usize;
                let cov = r.u16()?;
                (l, cov >> 8, cov & 1 != 0, cov & 4 != 0 || cov & 2 != 0)
            };
            if format == 0 && horizontal && !cross {
                let np = r.u16()? as usize;
                r.skip(6);
                for _ in 0..np {
                    let (a, b, val) = (r.u16()?, r.u16()?, r.i16()?);
                    *self.kern_pairs.entry((a, b)).or_insert(0.0) += val as f64;
                }
            }
            if sub_len == 0 {
                break;
            }
            p += sub_len;
        }
        Ok(())
    }

    fn load_gpos(&mut self) -> Res<()> {
        let d = &self.data;
        if let Some(g) = self.table(b"GDEF") {
            let mut r = R::at(d, g);
            let maj = r.u16()?;
            let min = r.u16()?;
            let cls = r.u16()? as usize;
            if cls != 0 {
                self.gdef_classes = Some(g + cls);
            }
            if maj == 1 && min >= 3 {
                let vs = R::at(d, g + 14).u32()? as usize;
                if vs != 0 {
                    self.gdef_store = Some(g + vs);
                }
            }
        }
        self.refresh_layout_lookups();
        Ok(())
    }

    /// Recompute the GPOS `kern` and GSUB `rvrn` lookups for the current coordinates (feature
    /// variations can swap which lookups a feature uses).
    fn refresh_layout_lookups(&mut self) {
        self.gpos_lookups = self.table(b"GPOS").and_then(|g| feature_lookups(&self.data, g, b"kern", &self.coords).ok()).unwrap_or_default();
        self.rvrn_lookups = self.table(b"GSUB").and_then(|g| feature_lookups(&self.data, g, b"rvrn", &self.coords).ok()).unwrap_or_default();
    }

    /// True when the font has any kerning data (GPOS `kern` feature or `kern` table).
    pub fn has_kerning(&self) -> bool {
        !self.gpos_lookups.is_empty() || !self.kern_pairs.is_empty()
    }

    fn is_mark(&self, gid: u16) -> bool {
        self.gdef_classes.is_some_and(|c| class_of(&self.data, c, gid) == 3)
    }

    /// Pair adjustment between two glyphs, in font units. GPOS is preferred; the legacy
    /// `kern` table is used only when the font has no GPOS kerning.
    pub fn pair_adjust(&self, a: u16, b: u16) -> PairAdjust {
        if self.gpos_lookups.is_empty() {
            let v = self.kern_pairs.get(&(a, b)).copied().unwrap_or(0.0);
            return PairAdjust { first_advance: v, ..Default::default() };
        }
        let mut total = PairAdjust::default();
        for &lo in &self.gpos_lookups {
            if let Ok(Some(v)) = self.apply_pair_lookup(lo, a, b) {
                total.add(v);
            }
        }
        total
    }

    fn apply_pair_lookup(&self, lo: usize, a: u16, b: u16) -> Res<Option<PairAdjust>> {
        let d = &self.data;
        let mut r = R::at(d, lo);
        let ty = r.u16()?;
        let flag = r.u16()?;
        if flag & 0x8 != 0 && (self.is_mark(a) || self.is_mark(b)) {
            return Ok(None);
        }
        let n = r.u16()?;
        for _ in 0..n {
            let mut st = lo + r.u16()? as usize;
            let mut t = ty;
            if t == 9 {
                let mut er = R::at(d, st + 2);
                t = er.u16()?;
                st += er.u32()? as usize;
            }
            if t != 2 {
                continue;
            }
            if let Some(v) = self.pair_pos(st, a, b)? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    fn pair_pos(&self, st: usize, a: u16, b: u16) -> Res<Option<PairAdjust>> {
        let d = &self.data;
        let mut r = R::at(d, st);
        let fmt = r.u16()?;
        let cov = st + r.u16()? as usize;
        let vf1 = r.u16()?;
        let vf2 = r.u16()?;
        let Some(ci) = coverage_index(d, cov, a) else { return Ok(None) };
        let s1 = value_size(vf1);
        let s2 = value_size(vf2);
        match fmt {
            1 => {
                let n = r.u16()? as usize;
                if ci >= n {
                    return Ok(None);
                }
                let ps = st + R::at(d, r.p + 2 * ci).u16()? as usize;
                let cnt = R::at(d, ps).u16()? as usize;
                let rec = 2 + s1 + s2;
                let (mut lo, mut hi) = (0usize, cnt);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let at = ps + 2 + mid * rec;
                    let g = R::at(d, at).u16()?;
                    match g.cmp(&b) {
                        std::cmp::Ordering::Less => lo = mid + 1,
                        std::cmp::Ordering::Greater => hi = mid,
                        std::cmp::Ordering::Equal => {
                            // device offsets in PairPos format 1 are relative to the PairSet
                            // (as HarfBuzz and fontTools read them)
                            return Ok(Some(self.pair_values(ps, at + 2, vf1, vf2)?));
                        }
                    }
                }
                Ok(None)
            }
            2 => {
                let cd1 = st + r.u16()? as usize;
                let cd2 = st + r.u16()? as usize;
                let c1n = r.u16()? as usize;
                let c2n = r.u16()? as usize;
                let c1 = class_of(d, cd1, a) as usize;
                let c2 = class_of(d, cd2, b) as usize;
                if c1 >= c1n || c2 >= c2n {
                    return Ok(None);
                }
                let at = r.p + (c1 * c2n + c2) * (s1 + s2);
                Ok(Some(self.pair_values(st, at, vf1, vf2)?))
            }
            _ => Ok(None),
        }
    }

    fn pair_values(&self, st: usize, at: usize, vf1: u16, vf2: u16) -> Res<PairAdjust> {
        let (fx, fa) = self.value_record(st, at, vf1)?;
        let (sx, sa) = self.value_record(st, at + value_size(vf1), vf2)?;
        Ok(PairAdjust { first_advance: fa, first_offset: fx, second_advance: sa, second_offset: sx })
    }

    /// Returns (x placement, x advance) of a ValueRecord, including variation deltas.
    fn value_record(&self, st: usize, at: usize, vf: u16) -> Res<(f64, f64)> {
        let d = &self.data;
        let mut r = R::at(d, at);
        let mut vals = [0i32; 8];
        for (bit, v) in vals.iter_mut().enumerate() {
            if vf & (1 << bit) != 0 {
                *v = if bit < 4 { r.i16()? as i32 } else { r.u16()? as i32 };
            }
        }
        let mut xp = vals[0] as f64;
        let mut xa = vals[2] as f64;
        if self.varied() {
            if let Some(store) = self.gdef_store {
                for (dev, target) in [(vals[4], &mut xp), (vals[6], &mut xa)] {
                    if dev != 0 {
                        let mut dr = R::at(d, st + dev as usize);
                        let (outer, inner, fmt) = (dr.u16()?, dr.u16()?, dr.u16()?);
                        if fmt == 0x8000 {
                            *target += self.ivs_delta(store, outer, inner);
                        }
                    }
                }
            }
        }
        Ok((xp, xa))
    }
}

/// Absolute offsets of the lookups that feature `want` uses in a GSUB/GPOS table, for the
/// preferred script (latn, DFLT, then the first) and its default language system, with
/// FeatureVariations applied for `coords`.
fn feature_lookups(d: &[u8], g: usize, want: &[u8; 4], coords: &[f64]) -> Res<Vec<usize>> {
    let mut r = R::at(d, g);
    let _maj = r.u16()?;
    let min = r.u16()?;
    let scripts = g + r.u16()? as usize;
    let features = g + r.u16()? as usize;
    let lookups = g + r.u16()? as usize;
    let fvars = if min >= 1 { R::at(d, g + 10).u32()? as usize } else { 0 };
    let mut r = R::at(d, scripts);
    let sc = r.u16()? as usize;
    let mut chosen: Option<(i32, usize)> = None;
    for _ in 0..sc {
        let tag = r.tag()?;
        let so = scripts + r.u16()? as usize;
        let score = match &tag {
            b"latn" => 3,
            b"DFLT" => 2,
            _ => 1,
        };
        if chosen.is_none_or(|c| score > c.0) {
            chosen = Some((score, so));
        }
    }
    let mut feature_idx: Vec<usize> = Vec::new();
    if let Some((_, so)) = chosen {
        let dl = R::at(d, so).u16()? as usize;
        let ls = if dl != 0 {
            Some(so + dl)
        } else {
            let n = R::at(d, so + 2).u16()?;
            (n > 0).then(|| R::at(d, so + 4 + 4).u16().ok().map(|o| so + o as usize)).flatten()
        };
        if let Some(ls) = ls {
            let mut r = R::at(d, ls + 2);
            let req = r.u16()?;
            let n = r.u16()?;
            if req != 0xFFFF {
                feature_idx.push(req as usize);
            }
            for _ in 0..n {
                feature_idx.push(r.u16()? as usize);
            }
        }
    }
    // feature table substitutions from the first matching FeatureVariations record
    let mut subst: HashMap<usize, usize> = HashMap::new();
    if fvars != 0 && coords.iter().any(|&c| c != 0.0) {
        let fv = g + fvars;
        let n = R::at(d, fv + 4).u32()? as usize;
        for i in 0..n {
            let mut rr = R::at(d, fv + 8 + 8 * i);
            let cs = rr.u32()? as usize;
            let fts = rr.u32()? as usize;
            let mut ok = true;
            if cs != 0 {
                let cs = fv + cs;
                let cn = R::at(d, cs).u16()? as usize;
                for k in 0..cn {
                    let co = cs + R::at(d, cs + 2 + 4 * k).u32()? as usize;
                    let mut cr = R::at(d, co);
                    if cr.u16()? != 1 {
                        ok = false;
                        break;
                    }
                    let axis = cr.u16()? as usize;
                    let (lo, hi) = (cr.f2dot14()?, cr.f2dot14()?);
                    let v = coords.get(axis).copied().unwrap_or(0.0);
                    if v < lo || v > hi {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                if fts != 0 {
                    let ft = fv + fts;
                    let sn = R::at(d, ft + 4).u16()? as usize;
                    for k in 0..sn {
                        let mut sr = R::at(d, ft + 6 + 6 * k);
                        let fi = sr.u16()? as usize;
                        subst.insert(fi, ft + sr.u32()? as usize);
                    }
                }
                break;
            }
        }
    }
    let fc = R::at(d, features).u16()? as usize;
    let mut lookup_idx: Vec<u16> = Vec::new();
    for fi in feature_idx {
        if fi >= fc {
            continue;
        }
        let mut r = R::at(d, features + 2 + 6 * fi);
        if &r.tag()? != want {
            continue;
        }
        let fo = match subst.get(&fi) {
            Some(&alt) => alt,
            None => features + r.u16()? as usize,
        };
        let mut r = R::at(d, fo + 2);
        let n = r.u16()?;
        for _ in 0..n {
            lookup_idx.push(r.u16()?);
        }
    }
    lookup_idx.sort_unstable();
    lookup_idx.dedup();
    let lc = R::at(d, lookups).u16()?;
    let mut out = Vec::new();
    for li in lookup_idx {
        if li < lc {
            out.push(lookups + R::at(d, lookups + 2 + 2 * li as usize).u16()? as usize);
        }
    }
    Ok(out)
}

/// Apply a GSUB single-substitution lookup (type 1, or 7 wrapping 1) to one glyph.
fn single_subst(d: &[u8], lo: usize, g: u16) -> Option<u16> {
    let mut r = R::at(d, lo);
    let ty = r.u16().ok()?;
    r.skip(2);
    let n = r.u16().ok()?;
    for _ in 0..n {
        let mut st = lo + r.u16().ok()? as usize;
        let mut t = ty;
        if t == 7 {
            let mut er = R::at(d, st + 2);
            t = er.u16().ok()?;
            st += er.u32().ok()? as usize;
        }
        if t != 1 {
            continue;
        }
        let mut sr = R::at(d, st);
        let fmt = sr.u16().ok()?;
        let cov = st + sr.u16().ok()? as usize;
        let Some(ci) = coverage_index(d, cov, g) else { continue };
        return match fmt {
            1 => Some(g.wrapping_add(sr.u16().ok()?)),
            2 => {
                let cnt = sr.u16().ok()? as usize;
                (ci < cnt).then(|| R::at(d, st + 6 + 2 * ci).u16().ok()).flatten()
            }
            _ => None,
        };
    }
    None
}

fn piecewise(map: &[(f64, f64)], v: f64) -> f64 {
    if v <= map[0].0 {
        return v + (map[0].1 - map[0].0);
    }
    for w in map.windows(2) {
        let (a, b) = (w[0], w[1]);
        if v <= b.0 {
            if b.0 == a.0 {
                return b.1;
            }
            return a.1 + (b.1 - a.1) * (v - a.0) / (b.0 - a.0);
        }
    }
    let l = map[map.len() - 1];
    v + (l.1 - l.0)
}

fn tuple_scalar(coords: &[f64], peak: &[f64], inter: Option<&(Vec<f64>, Vec<f64>)>) -> f64 {
    let mut s = 1.0;
    for (i, &p) in peak.iter().enumerate() {
        if p == 0.0 {
            continue;
        }
        let v = coords.get(i).copied().unwrap_or(0.0);
        if v == p {
            continue;
        }
        if let Some((st, en)) = inter {
            let (a, b) = (st[i], en[i]);
            if a > p || p > b || (a < 0.0 && b > 0.0) {
                continue;
            }
            if v < a || v > b {
                return 0.0;
            }
            if v < p {
                if p == a {
                    continue;
                }
                s *= (v - a) / (p - a);
            } else {
                if p == b {
                    continue;
                }
                s *= (b - v) / (b - p);
            }
        } else {
            if v == 0.0 || v < p.min(0.0) || v > p.max(0.0) {
                return 0.0;
            }
            s *= v / p;
        }
    }
    s
}

fn read_packed_points(r: &mut R) -> Res<Vec<usize>> {
    let b0 = r.u8()? as usize;
    let count = if b0 & 0x80 != 0 { ((b0 & 0x7F) << 8) | r.u8()? as usize } else { b0 };
    let mut out = Vec::with_capacity(count);
    let mut last = 0usize;
    while out.len() < count {
        let ctl = r.u8()?;
        let run = (ctl & 0x7F) as usize + 1;
        for _ in 0..run {
            if out.len() >= count {
                break;
            }
            let v = if ctl & 0x80 != 0 { r.u16()? as usize } else { r.u8()? as usize };
            last += v;
            out.push(last);
        }
    }
    Ok(out)
}

fn read_packed_deltas(r: &mut R, n: usize) -> Res<Vec<f64>> {
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let ctl = r.u8()?;
        let run = (ctl & 0x3F) as usize + 1;
        for _ in 0..run {
            if out.len() >= n {
                break;
            }
            let v = match ctl & 0xC0 {
                0x80 => 0.0,
                0x40 => r.i16()? as f64,
                0xC0 => r.i32()? as f64,
                _ => r.i8()? as f64,
            };
            out.push(v);
        }
    }
    Ok(out)
}

/// Interpolate untouched points (TrueType IUP) contour by contour. Phantom points (past the
/// last contour) keep their explicit delta or zero.
fn iup(pts: &[[f64; 2]], ends: &[usize], dx: &mut [f64], dy: &mut [f64], touched: &[bool]) {
    let mut cstart = 0usize;
    for &end in ends {
        if end < cstart || end >= pts.len() {
            break;
        }
        let idx: Vec<usize> = (cstart..=end).filter(|&i| touched[i]).collect();
        let n = end + 1 - cstart;
        let this_start = cstart;
        cstart = end + 1;
        if idx.is_empty() {
            continue;
        }
        let cstart = this_start;
        for (k, &a) in idx.iter().enumerate() {
            let b = idx[(k + 1) % idx.len()];
            // untouched points strictly between a and b (cyclic)
            let mut i = if a + 1 > end { cstart } else { a + 1 };
            let mut guard = 0;
            while i != b && guard < n {
                for (axis, dd) in [(0usize, &mut *dx), (1usize, &mut *dy)] {
                    let (x1, x2, d1, d2) = (pts[a][axis], pts[b][axis], dd[a], dd[b]);
                    let x = pts[i][axis];
                    dd[i] = if x1 == x2 {
                        if d1 == d2 { d1 } else { 0.0 }
                    } else {
                        let (lo_x, hi_x, lo_d, hi_d) = if x1 < x2 { (x1, x2, d1, d2) } else { (x2, x1, d2, d1) };
                        if x <= lo_x {
                            lo_d
                        } else if x >= hi_x {
                            hi_d
                        } else {
                            lo_d + (x - lo_x) * (hi_d - lo_d) / (hi_x - lo_x)
                        }
                    };
                }
                i = if i + 1 > end { cstart } else { i + 1 };
                guard += 1;
            }
        }
    }
}

fn delta_set_index(d: &[u8], at: usize, gid: u32) -> Option<(u16, u16)> {
    let mut r = R::at(d, at);
    let fmt = r.u8().ok()?;
    let ef = r.u8().ok()?;
    let count = if fmt == 0 { r.u16().ok()? as u32 } else { r.u32().ok()? };
    if count == 0 {
        return None;
    }
    let size = (((ef >> 4) & 3) + 1) as usize;
    let inner_bits = ((ef & 0xF) + 1) as u32;
    let i = gid.min(count - 1) as usize;
    let bytes = d.get(r.p + i * size..r.p + i * size + size)?;
    let mut v = 0u32;
    for &b in bytes {
        v = (v << 8) | b as u32;
    }
    Some(((v >> inner_bits) as u16, (v & ((1 << inner_bits) - 1)) as u16))
}

fn coverage_index(d: &[u8], cov: usize, g: u16) -> Option<usize> {
    let mut r = R::at(d, cov);
    let fmt = r.u16().ok()?;
    let n = r.u16().ok()? as usize;
    match fmt {
        1 => {
            let (mut lo, mut hi) = (0usize, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let v = R::at(d, cov + 4 + 2 * mid).u16().ok()?;
                match v.cmp(&g) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => return Some(mid),
                }
            }
            None
        }
        2 => {
            let (mut lo, mut hi) = (0usize, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let mut q = R::at(d, cov + 4 + 6 * mid);
                let (s, e, si) = (q.u16().ok()?, q.u16().ok()?, q.u16().ok()?);
                if g < s {
                    hi = mid;
                } else if g > e {
                    lo = mid + 1;
                } else {
                    return Some(si as usize + (g - s) as usize);
                }
            }
            None
        }
        _ => None,
    }
}

fn class_of(d: &[u8], cd: usize, g: u16) -> u16 {
    let f = || -> Option<u16> {
        let mut r = R::at(d, cd);
        match r.u16().ok()? {
            1 => {
                let start = r.u16().ok()?;
                let n = r.u16().ok()?;
                if g < start || g >= start.saturating_add(n) {
                    return Some(0);
                }
                R::at(d, cd + 6 + 2 * (g - start) as usize).u16().ok()
            }
            2 => {
                let n = r.u16().ok()? as usize;
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let mut q = R::at(d, cd + 4 + 6 * mid);
                    let (s, e, c) = (q.u16().ok()?, q.u16().ok()?, q.u16().ok()?);
                    if g < s {
                        hi = mid;
                    } else if g > e {
                        lo = mid + 1;
                    } else {
                        return Some(c);
                    }
                }
                Some(0)
            }
            _ => Some(0),
        }
    };
    f().unwrap_or(0)
}

fn value_size(vf: u16) -> usize {
    2 * (vf & 0xFF).count_ones() as usize
}

#[derive(Default, Debug, Clone)]
struct GlyfGlyph {
    pts: Vec<[f64; 2]>,
    on: Vec<bool>,
    ends: Vec<usize>,
    phantom: [[f64; 2]; 4],
}

struct Comp {
    gid: u16,
    flags: u16,
    dx: f64,
    dy: f64,
    m: [f64; 4],
}

fn parse_simple(r: &mut R, nc: usize, g: &mut GlyfGlyph) -> Res<()> {
    let mut ends = Vec::with_capacity(nc);
    for _ in 0..nc {
        ends.push(r.u16()? as usize);
    }
    let n = ends.last().map_or(0, |&e| e + 1);
    let il = r.u16()? as usize;
    r.skip(il);
    let mut flags = Vec::with_capacity(n);
    while flags.len() < n {
        let f = r.u8()?;
        flags.push(f);
        if f & 8 != 0 {
            let rep = r.u8()?;
            for _ in 0..rep {
                flags.push(f);
            }
        }
    }
    flags.truncate(n);
    let mut xs = Vec::with_capacity(n);
    let mut v = 0i32;
    for &f in &flags {
        if f & 2 != 0 {
            let dx = r.u8()? as i32;
            v += if f & 0x10 != 0 { dx } else { -dx };
        } else if f & 0x10 == 0 {
            v += r.i16()? as i32;
        }
        xs.push(v);
    }
    let mut v = 0i32;
    for (i, &f) in flags.iter().enumerate() {
        if f & 4 != 0 {
            let dy = r.u8()? as i32;
            v += if f & 0x20 != 0 { dy } else { -dy };
        } else if f & 0x20 == 0 {
            v += r.i16()? as i32;
        }
        g.pts.push([xs[i] as f64, v as f64]);
        g.on.push(f & 1 != 0);
    }
    g.ends = ends;
    Ok(())
}

fn parse_composite(r: &mut R) -> Res<Vec<Comp>> {
    let mut out = Vec::new();
    loop {
        let flags = r.u16()?;
        let gid = r.u16()?;
        let (a1, a2) = if flags & 1 != 0 {
            if flags & 2 != 0 { (r.i16()? as f64, r.i16()? as f64) } else { (r.u16()? as f64, r.u16()? as f64) }
        } else if flags & 2 != 0 {
            (r.i8()? as f64, r.i8()? as f64)
        } else {
            (r.u8()? as f64, r.u8()? as f64)
        };
        let m = if flags & 8 != 0 {
            let s = r.f2dot14()?;
            [s, 0.0, 0.0, s]
        } else if flags & 0x40 != 0 {
            let (sx, sy) = (r.f2dot14()?, r.f2dot14()?);
            [sx, 0.0, 0.0, sy]
        } else if flags & 0x80 != 0 {
            [r.f2dot14()?, r.f2dot14()?, r.f2dot14()?, r.f2dot14()?]
        } else {
            [1.0, 0.0, 0.0, 1.0]
        };
        out.push(Comp { gid, flags, dx: a1, dy: a2, m });
        if flags & 0x20 == 0 {
            break;
        }
    }
    Ok(out)
}

/// TrueType quadratic contour to segments (implied on-curve midpoints between off points).
fn contour_segs(pts: &[[f64; 2]], on: &[bool], shift: f64, out: &mut Vec<Seg>) {
    let n = pts.len();
    if n == 0 {
        return;
    }
    let p = |i: usize| [pts[i % n][0] - shift, pts[i % n][1]];
    let mid = |a: [f64; 2], b: [f64; 2]| [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
    let (start, first_idx) = match on.iter().position(|&o| o) {
        Some(i) => (p(i), i),
        None => (mid(p(0), p(1)), 0),
    };
    out.push(Seg::MoveTo(start));
    let all_off = !on.iter().any(|&o| o);
    let mut ctrl: Option<[f64; 2]> = None;
    let begin = if all_off { 1 } else { first_idx + 1 };
    for k in 0..n {
        let i = begin + k;
        if !all_off && k == n - 1 && i % n == first_idx {
            break;
        }
        let q = p(i);
        if on[i % n] {
            match ctrl.take() {
                Some(c) => out.push(Seg::QuadTo(c, q)),
                None => out.push(Seg::LineTo(q)),
            }
        } else {
            if let Some(c) = ctrl {
                out.push(Seg::QuadTo(c, mid(c, q)));
            }
            ctrl = Some(q);
        }
    }
    match ctrl {
        Some(c) => out.push(Seg::QuadTo(c, start)),
        None => out.push(Seg::LineTo(start)),
    }
    out.push(Seg::Close);
}
