//! Text layout: kerning, tracking, lines, wrapping and alignment. Produces one positioned
//! outline per visible glyph, in model units with y up and the first baseline at y = 0.
//!
//! Shaping is "simple" (the book's light mode): one glyph per character, GPOS/`kern` pair
//! kerning, no ligatures and no complex-script shaping.

use crate::font::Font;
use crate::outline::{flatten, FillRule, Shape, P2};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

impl Align {
    pub fn parse(s: &str) -> Result<Align, String> {
        match s {
            "left" | "start" => Ok(Align::Left),
            "center" | "centre" | "middle" => Ok(Align::Center),
            "right" | "end" => Ok(Align::Right),
            _ => Err(format!("unknown align `{s}` (use left, center or right)")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Case {
    #[default]
    None,
    Upper,
    Lower,
}

/// How big the text is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Size {
    /// The em size (CSS `font-size`) in model units.
    Em(f64),
    /// The height of a capital letter (`H`) in model units.
    CapHeight(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub size: Size,
    /// Extra space after each glyph, in em (CSS `letter-spacing` / em). -0.02 is tight.
    pub tracking: f64,
    /// Baseline-to-baseline distance as a multiple of the em size. `None` = the font's own.
    pub leading: Option<f64>,
    pub align: Align,
    pub kerning: bool,
    /// Wrap lines at spaces to stay within this width (model units).
    pub max_width: Option<f64>,
    pub case: Case,
    /// Curve flattening tolerance in model units.
    pub tolerance: f64,
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle { size: Size::Em(1.0), tracking: 0.0, leading: None, align: Align::Left, kerning: true, max_width: None, case: Case::None, tolerance: 0.001 }
    }
}

/// One visible glyph.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedGlyph {
    pub ch: char,
    pub gid: u16,
    /// Index among visible glyphs (spaces excluded), counting from 0.
    pub index: usize,
    /// Index of the character in the (case-mapped) input text.
    pub char_index: usize,
    pub line: usize,
    /// Pen position (on the baseline).
    pub origin: P2,
    pub advance: f64,
    /// Outline in model units (already positioned). Fill rule: nonzero.
    pub shape: Shape,
    pub bbox: (P2, P2),
    /// Bottom centre of the glyph's box: a sensible pivot for bouncing letters.
    pub pivot: P2,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LineInfo {
    pub width: f64,
    pub baseline: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    pub glyphs: Vec<PlacedGlyph>,
    pub lines: Vec<LineInfo>,
    /// Characters the font has no glyph for (drawn as nothing, advanced by `.notdef`).
    pub missing: Vec<char>,
    /// Model units per font unit.
    pub scale: f64,
    pub em: f64,
    pub ascender: f64,
    pub descender: f64,
    pub cap_height: f64,
    /// Number of kerning pairs that changed spacing.
    pub kerned_pairs: usize,
}

impl TextLayout {
    /// All glyph outlines in one shape.
    pub fn shape(&self) -> Shape {
        Shape { contours: self.glyphs.iter().flat_map(|g| g.shape.contours.iter().cloned()).collect(), fill: FillRule::NonZero }
    }

    pub fn bbox(&self) -> Option<(P2, P2)> {
        let mut it = self.glyphs.iter().map(|g| g.bbox);
        let first = it.next()?;
        Some(it.fold(first, |a, b| ([a.0[0].min(b.0[0]), a.0[1].min(b.0[1])], [a.1[0].max(b.1[0]), a.1[1].max(b.1[1])])))
    }

    /// Move everything by (dx, dy).
    pub fn translate(&mut self, dx: f64, dy: f64) {
        for g in &mut self.glyphs {
            g.shape.translate(dx, dy);
            g.origin = [g.origin[0] + dx, g.origin[1] + dy];
            g.bbox = ([g.bbox.0[0] + dx, g.bbox.0[1] + dy], [g.bbox.1[0] + dx, g.bbox.1[1] + dy]);
            g.pivot = [g.pivot[0] + dx, g.pivot[1] + dy];
        }
        for l in &mut self.lines {
            l.baseline += dy;
        }
    }
}

struct Item {
    ch: char,
    char_index: usize,
    gid: u16,
    advance: f64,
    offset: f64,
}

/// Lay out `text` (lines separated by `\n`).
pub fn layout(font: &Font, text: &str, style: &TextStyle) -> Result<TextLayout, String> {
    let upem = font.units_per_em;
    let em = match style.size {
        Size::Em(e) => e,
        Size::CapHeight(h) => {
            let cap = if font.cap_height > 0.0 { font.cap_height } else { upem * 0.7 };
            h * upem / cap
        }
    };
    if !(em.is_finite() && em > 0.0) {
        return Err("text size must be a positive number".into());
    }
    let scale = em / upem;
    let text: String = match style.case {
        Case::None => text.to_string(),
        Case::Upper => text.to_uppercase(),
        Case::Lower => text.to_lowercase(),
    };
    let tracking = style.tracking * upem;
    let mut missing: Vec<char> = Vec::new();
    let mut kerned = 0usize;

    // shape each paragraph into items (font units)
    let mut char_base = 0usize;
    let mut lines_items: Vec<Vec<Item>> = Vec::new();
    for para in text.split('\n') {
        let para = para.strip_suffix('\r').unwrap_or(para);
        let mut items: Vec<Item> = Vec::new();
        for (k, ch) in para.chars().enumerate() {
            let ch = if ch == '\t' { ' ' } else { ch };
            let mut gid = font.glyph_index(ch);
            if gid == 0 && !ch.is_control() && !missing.contains(&ch) {
                missing.push(ch);
            }
            if ch.is_control() {
                gid = 0;
            }
            items.push(Item { ch, char_index: char_base + k, gid, advance: font.advance(gid) + tracking, offset: 0.0 });
        }
        if style.kerning {
            for i in 1..items.len() {
                let adj = font.pair_adjust(items[i - 1].gid, items[i].gid);
                if !adj.is_zero() {
                    kerned += 1;
                    items[i - 1].advance += adj.first_advance;
                    items[i - 1].offset += adj.first_offset;
                    items[i].advance += adj.second_advance;
                    items[i].offset += adj.second_offset;
                }
            }
        }
        char_base += para.chars().count() + 1;
        // wrap
        match style.max_width {
            Some(mw) if mw > 0.0 => {
                let limit = mw / scale;
                let mut line: Vec<Item> = Vec::new();
                let mut width = 0.0;
                let mut last_space: Option<usize> = None;
                for it in items {
                    let is_space = it.ch == ' ';
                    width += it.advance;
                    line.push(it);
                    if is_space {
                        last_space = Some(line.len() - 1);
                    } else if width - tracking > limit {
                        if let Some(sp) = last_space {
                            let rest = line.split_off(sp + 1);
                            line.pop(); // the space itself
                            lines_items.push(std::mem::take(&mut line));
                            line = rest;
                            width = line.iter().map(|i| i.advance).sum();
                            last_space = None;
                        }
                    }
                }
                lines_items.push(line);
            }
            _ => lines_items.push(items),
        }
    }

    let natural = (font.ascender - font.descender + font.line_gap) / upem;
    let leading = style.leading.unwrap_or(if natural > 0.0 { natural } else { 1.2 });
    let tol_fu = (style.tolerance / scale).max(1e-6);
    let mut glyphs = Vec::new();
    let mut lines = Vec::new();
    let mut index = 0usize;
    let widths: Vec<f64> = lines_items
        .iter()
        .map(|l| {
            let w: f64 = l.iter().map(|i| i.advance).sum();
            // trailing tracking is not part of the visible width
            (w - if l.is_empty() { 0.0 } else { tracking }) * scale
        })
        .collect();
    for (li, items) in lines_items.iter().enumerate() {
        let baseline = -(li as f64) * leading * em;
        let w = widths[li];
        let x0 = match style.align {
            Align::Left => 0.0,
            Align::Center => -w * 0.5,
            Align::Right => -w,
        };
        let mut pen = 0.0f64;
        for it in items {
            let ox = x0 + (pen + it.offset) * scale;
            if it.gid != 0 && it.ch != ' ' {
                let segs = font.outline(it.gid)?;
                let contours = flatten(&segs, tol_fu);
                if !contours.is_empty() {
                    let mut shape = Shape { contours, fill: FillRule::NonZero };
                    shape.transform([scale, 0.0, 0.0, scale, ox, baseline]);
                    let bbox = shape.bbox().unwrap_or(([ox, baseline], [ox, baseline]));
                    glyphs.push(PlacedGlyph {
                        ch: it.ch,
                        gid: it.gid,
                        index,
                        char_index: it.char_index,
                        line: li,
                        origin: [ox, baseline],
                        advance: it.advance * scale,
                        pivot: [(bbox.0[0] + bbox.1[0]) * 0.5, bbox.0[1]],
                        bbox,
                        shape,
                    });
                    index += 1;
                }
            }
            pen += it.advance;
        }
        lines.push(LineInfo { width: w, baseline, text: items.iter().map(|i| i.ch).collect() });
    }
    Ok(TextLayout {
        glyphs,
        lines,
        missing,
        scale,
        em,
        ascender: font.ascender * scale,
        descender: font.descender * scale,
        cap_height: font.cap_height * scale,
        kerned_pairs: kerned,
    })
}
