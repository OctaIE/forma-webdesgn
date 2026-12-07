//! Sculta NF operations for Sculta-Pipe (book chapters 4 and 5).
//!
//! Call [`register`] once (it is idempotent) before evaluating scripts. It adds:
//!
//! - `font(path, wght=, opsz=, ..., axes="TAG=v,...", instance=, index=)`: a font handle.
//! - `text_outline(text, font=, height=, size=, tracking=, leading=, align=, max_width=, case=, kerning=)`:
//!   laid-out glyph outlines (kerned, nonzero-filled), one entry per glyph.
//! - `svg_outline(path, height=, width=, layer=, fill_rule=, merge=, flatten=)`: SVG fills and
//!   strokes as outlines, one entry per colour.
//! - `puff(outline, ...)`, `round_extrude(outline, ...)`, `pillow(outline, ...)`: soft solids
//!   from any outline. `parts="name"` makes one part per glyph (`name_0`, `name_1`, ... in group
//!   `name`), so pages can animate letters one by one.
//!
//! Built-in Sculta names always win; nothing here changes how an existing script behaves.

use sculta_core::math::Vec3;
use sculta_core::{Material, PolyMesh, Scene};
use sculta_lang::registry::{self, ExtCtx, ExtOp};
use sculta_lang::Value;
use nf_soft::{EdgeProfile, Profile, PuffOptions, Region2, RoundOptions, Sides};
use nf_type::{FillRule, Font};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

type Kw = HashMap<String, Value>;

/// Marker at the head of outline values made by `text_outline` / `svg_outline`.
const OUTLINE_TAG: &str = "nf-outline";
const FONT_TAG: &str = "nf-font|";
const MAX_FONT_BYTES: u64 = 64 << 20;
const MAX_SVG_BYTES: u64 = 16 << 20;

/// Axis tags accepted directly as keywords by `font(...)`. Any other axis goes in `axes="TAG=v"`.
const AXIS_KW: &[&str] = &[
    "wght", "wdth", "opsz", "slnt", "ital", "GRAD", "SOFT", "WONK", "XTRA", "XOPQ", "YOPQ", "YTLC", "YTUC", "YTAS",
    "YTDE", "YTFI", "ROND", "CASL", "MONO", "CRSV", "FILL", "SPAC",
];
const FONT_KW: &[&str] = &[
    "path", "axes", "instance", "index", "wght", "wdth", "opsz", "slnt", "ital", "GRAD", "SOFT", "WONK", "XTRA", "XOPQ",
    "YOPQ", "YTLC", "YTUC", "YTAS", "YTDE", "YTFI", "ROND", "CASL", "MONO", "CRSV", "FILL", "SPAC",
];
const TEXT_KW: &[&str] =
    &["text", "font", "height", "size", "tracking", "leading", "align", "max_width", "case", "kerning", "tolerance"];
const SVG_KW: &[&str] = &["path", "height", "width", "layer", "id", "fill_rule", "merge", "flatten", "min_area"];
const PUFF_KW: &[&str] =
    &["outline", "holes", "depth", "edge", "profile", "res", "sides", "smooth", "plane", "parts", "color"];
const ROUND_KW: &[&str] =
    &["outline", "holes", "depth", "r", "segs", "profile", "top_only", "res", "plane", "parts", "color"];
const PILLOW_KW: &[&str] = &["outline", "holes", "depth", "r", "bulge", "res", "plane", "parts", "color"];

pub const TOPIC_TYPE: &str = "Sculta NF type (nf eval): fonts, text and SVG as 2D outlines, then any soft op makes the solid.\n\
f = font(\"fonts/Fraunces.ttf\", wght=900, opsz=144, SOFT=100, WONK=1)  [axes=\"TAG=v,..\" for other axes; instance=\"Bold\"; index= for .ttc]\n\
  .ttf/.otf/.ttc/.woff (TrueType + CFF, variable fvar/gvar/HVAR/avar, GPOS/kern kerning). Not yet: WOFF2, CFF2, ligatures/complex shaping.\n\
w = text_outline(\"pips\", font=f, height=2.32, tracking=-0.02)  [height = cap height; size= em size instead; leading= (x em),\n\
  align=left|center|right, max_width= (wraps at spaces), case=upper|lower, kerning=true; \"\\n\" = new line]\n\
  Baseline-left of the first line at (0,0); lines stack down. Overlapping contours are filled nonzero (like browsers).\n\
logo = svg_outline(\"brand/logo.svg\", height=1.0, layer=\"mark\", fill_rule=\"auto\")  [one entry per colour; merge=false keeps\n\
  each element; width= instead of height; strokes become fills; auto warns when evenodd would cut overlaps]\n\
  Bottom-left at (0,0).\n\
Then: letters = puff(w, depth=0.46, edge=0.1, profile=\"soft\", parts=\"toy\")  -> parts toy_0.. in group toy (svg colours kept).\n\
Text/SVG outlines stand up in the XZ plane facing -Y (front view); raw point lists lie flat in XY. Override with plane=.\n\
Files obey --no-fs / --fs-root like load(). Fonts whose licence forbids embedding raise a warning.";

pub const TOPIC_SOFT: &str = "Sculta NF soft shapes: outline -> closed watertight solid (outline = text_outline/svg_outline value, [(x,y),...] with holes=[[...]], or [outer, hole, ...]).\n\
puff(o, depth=auto, edge=0.1*depth, profile=round|soft|cushion|dome|[(t,h),...], res=size/80, sides=both|top, smooth=0)\n\
  Inflates like a pillow (Poisson membrane), so thin strokes stay proportionally thin; all glyphs of one call share one scale.\n\
round_extrude(o, depth=0.2, r=0.04, segs=5, profile=circle|chamfer|cove|ogee|[(t,h),...], top_only=false, res=size/40)\n\
  Flat faces with a rounded edge of radius r (tiles, signage, stamped logos).\n\
pillow(o, depth, r, bulge=0.3*r): round_extrude whose faces bulge (toast, soap, cushions).\n\
Common: plane=xy|xz, parts=\"name\" (one part per glyph: name_0.. in group name; returns the count), color=(r,g,b), at=, rot=.\n\
Tags: top bottom side. Lint: WT=ok NM=0 B=0 expected for every result.";

/// Register the NF ops and spec topics into Sculta-Pipe. Safe to call more than once.
pub fn register() -> Result<(), String> {
    static DONE: OnceLock<Result<(), String>> = OnceLock::new();
    DONE.get_or_init(|| {
        registry::register(ExtOp::call("font", FONT_KW, 1, "font(\"path.ttf\", wght=900, axes=\"TAG=v\", instance=, index=)", op_font))?;
        registry::register(ExtOp::call(
            "text_outline",
            TEXT_KW,
            2,
            "text_outline(\"text\", font=f, height=1, tracking=0, leading=, align=left|center|right, max_width=, case=, kerning=true)",
            op_text_outline,
        ))?;
        registry::register(ExtOp::call(
            "svg_outline",
            SVG_KW,
            1,
            "svg_outline(\"file.svg\", height=1, width=, layer=\"id\", fill_rule=auto|nonzero|evenodd, merge=true, flatten=0.25)",
            op_svg_outline,
        ))?;
        registry::register(ExtOp::call(
            "puff",
            PUFF_KW,
            2,
            "puff(outline, depth=, edge=, profile=round|soft|cushion|dome, res=, sides=both|top, plane=xy|xz, parts=\"name\")",
            op_puff,
        ))?;
        registry::register(ExtOp::call(
            "round_extrude",
            ROUND_KW,
            4,
            "round_extrude(outline, depth=0.2, r=0.04, segs=5, profile=circle|chamfer|cove|ogee, top_only=false, plane=, parts=)",
            op_round,
        ))?;
        registry::register(ExtOp::call("pillow", PILLOW_KW, 3, "pillow(outline, depth, r, bulge=0.3*r, plane=, parts=)", op_pillow))?;
        registry::register_topic("type", TOPIC_TYPE);
        registry::register_topic("soft", TOPIC_SOFT);
        Ok(())
    })
    .clone()
}

// ------------------------------------------------------------------ argument helpers

fn arg<'a>(pos: &'a [Value], kw: &'a Kw, i: usize, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|n| kw.get(*n)).or_else(|| pos.get(i))
}

fn opt_num(v: Option<&Value>, ctx: &str, what: &str) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(v) => {
            let n = v.as_num(&format!("{ctx}: {what}"))?;
            if n.is_finite() {
                Ok(Some(n))
            } else {
                Err(format!("{ctx}: {what} must be a finite number"))
            }
        }
    }
}

fn opt_str<'a>(v: Option<&'a Value>, ctx: &str, what: &str) -> Result<Option<&'a str>, String> {
    v.map(|v| v.as_str(&format!("{ctx}: {what}"))).transpose()
}

fn opt_bool(v: Option<&Value>, ctx: &str, what: &str) -> Result<Option<bool>, String> {
    v.map(|v| v.as_bool(&format!("{ctx}: {what}"))).transpose()
}

fn positive(v: Option<f64>, ctx: &str, what: &str) -> Result<Option<f64>, String> {
    match v {
        Some(x) if x <= 0.0 => Err(format!("{ctx}: {what} must be > 0 (got {x})")),
        other => Ok(other),
    }
}

// ------------------------------------------------------------------ files

/// Read a file the way `load()` does: request assets first, then disk if allowed, inside
/// `fs_import_root` when one is set.
fn read_bytes(scene: &Scene, path: &str, max: u64) -> Result<(Vec<u8>, String), String> {
    if let Some(b) = scene.assets.get(path) {
        return Ok((b.clone(), format!("asset:{path}:{}", b.len())));
    }
    if !scene.allow_fs_import {
        return Err(format!("filesystem import disabled in sandboxed mode; upload '{path}' in request assets"));
    }
    let canon = std::fs::canonicalize(Path::new(path)).map_err(|e| format!("cannot open '{path}': {e}"))?;
    if let Some(root) = &scene.fs_import_root {
        let canon_root = std::fs::canonicalize(root)
            .map_err(|e| format!("invalid filesystem import root '{}': {e}", root.display()))?;
        if !canon.starts_with(&canon_root) {
            return Err(format!("filesystem import path '{path}' escapes allowed directory '{}'", root.display()));
        }
    }
    let meta = std::fs::metadata(&canon).map_err(|e| format!("cannot open '{path}': {e}"))?;
    if meta.len() > max {
        return Err(format!("'{path}' is {} bytes; the limit is {max}", meta.len()));
    }
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let bytes = std::fs::read(&canon).map_err(|e| format!("cannot read '{path}': {e}"))?;
    Ok((bytes, format!("{}:{}:{mtime}", canon.display(), meta.len())))
}

// ------------------------------------------------------------------ fonts

struct FontSpec {
    path: String,
    index: u32,
    axes: Vec<(String, f64)>,
    instance: Option<String>,
}

impl FontSpec {
    fn handle(&self) -> String {
        let axes: Vec<String> = self.axes.iter().map(|(t, v)| format!("{t}={v}")).collect();
        format!("{FONT_TAG}{}|{}|{}|{}", self.path, self.index, axes.join(","), self.instance.as_deref().unwrap_or(""))
    }

    fn from_handle(s: &str) -> Option<FontSpec> {
        let rest = s.strip_prefix(FONT_TAG)?;
        let mut it = rest.rsplitn(4, '|');
        let instance = it.next()?;
        let axes = it.next()?;
        let index = it.next()?.parse().ok()?;
        let path = it.next()?.to_string();
        let axes = parse_axes(axes).ok()?;
        Some(FontSpec { path, index, axes, instance: (!instance.is_empty()).then(|| instance.to_string()) })
    }
}

fn parse_axes(s: &str) -> Result<Vec<(String, f64)>, String> {
    let mut out = Vec::new();
    for item in s.split([',', ' ', ';']).filter(|t| !t.is_empty()) {
        let (t, v) = item.split_once('=').ok_or_else(|| format!("axes: expected TAG=value, got '{item}'"))?;
        let v: f64 = v.trim().parse().map_err(|_| format!("axes: bad value in '{item}'"))?;
        out.push((t.trim().to_string(), v));
    }
    Ok(out)
}

/// Parse (and cache) the font a handle or plain path names, with its variation settings applied.
fn load_font(scene: &Scene, spec: &FontSpec) -> Result<Arc<Font>, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Font>>>> = OnceLock::new();
    let (bytes, file_key) = read_bytes(scene, &spec.path, MAX_FONT_BYTES)?;
    let key = format!("{file_key}|{}", spec.handle());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(f) = cache.lock().map_err(|_| "font cache poisoned")?.get(&key) {
        return Ok(Arc::clone(f));
    }
    let mut font = Font::parse(bytes, spec.index).map_err(|e| format!("font '{}': {e}", spec.path))?;
    if let Some(inst) = &spec.instance {
        font.set_instance(inst).map_err(|e| format!("font '{}': {e}", spec.path))?;
    }
    if !spec.axes.is_empty() {
        font.set_variations(&spec.axes).map_err(|e| format!("font '{}': {e}", spec.path))?;
    }
    let font = Arc::new(font);
    let mut c = cache.lock().map_err(|_| "font cache poisoned")?;
    if c.len() > 32 {
        c.clear();
    }
    c.insert(key, Arc::clone(&font));
    Ok(font)
}

fn op_font(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let path = opt_str(arg(pos, kw, 0, &["path"]), &ctx, "path")?.ok_or(format!("{ctx}: missing font path"))?;
    if path.contains('|') {
        return Err(format!("{ctx}: font paths may not contain '|'"));
    }
    let mut axes = Vec::new();
    for tag in AXIS_KW {
        if let Some(v) = opt_num(kw.get(*tag), &ctx, tag)? {
            axes.push((tag.to_string(), v));
        }
    }
    if let Some(s) = opt_str(kw.get("axes"), &ctx, "axes")? {
        axes.extend(parse_axes(s).map_err(|e| format!("{ctx}: {e}"))?);
    }
    let index = opt_num(kw.get("index"), &ctx, "index")?.unwrap_or(0.0);
    if index < 0.0 || index.fract() != 0.0 {
        return Err(format!("{ctx}: index must be a whole number >= 0"));
    }
    let instance = opt_str(kw.get("instance"), &ctx, "instance")?.map(str::to_string);
    let spec = FontSpec { path: path.to_string(), index: index as u32, axes, instance };
    // load now so a bad path or axis fails on this line, not later
    load_font(cx.scene, &spec).map_err(|e| format!("{ctx}: {e}"))?;
    Ok(Value::Str(spec.handle()))
}

// ------------------------------------------------------------------ outlines as values

/// One outline entry: a glyph, or one colour of an SVG.
#[derive(Debug, Clone)]
struct Glyph {
    label: String,
    pivot: [f64; 2],
    color: Option<[f64; 4]>,
    regions: Vec<Region2>,
}

fn pt(p: [f64; 2]) -> Value {
    Value::List(vec![Value::Num(p[0]), Value::Num(p[1])])
}

fn loop_val(l: &[[f64; 2]]) -> Value {
    Value::List(l.iter().map(|p| pt(*p)).collect())
}

fn outline_val(kind: &str, glyphs: &[Glyph]) -> Value {
    let mut items = vec![Value::Str(OUTLINE_TAG.into()), Value::Str(kind.into())];
    for g in glyphs {
        let c = g.color.unwrap_or([-1.0, -1.0, -1.0, -1.0]);
        let meta = Value::List([g.pivot[0], g.pivot[1], c[0], c[1], c[2], c[3]].into_iter().map(Value::Num).collect());
        let mut gv = vec![Value::Str(g.label.clone()), meta];
        for r in &g.regions {
            let mut loops = vec![loop_val(&r.outer)];
            loops.extend(r.holes.iter().map(|h| loop_val(h)));
            gv.push(Value::List(loops));
        }
        items.push(Value::List(gv));
    }
    Value::List(items)
}

fn as_pt(v: &Value) -> Option<[f64; 2]> {
    match v {
        Value::List(p) if p.len() == 2 => match (&p[0], &p[1]) {
            (Value::Num(x), Value::Num(y)) => Some([*x, *y]),
            _ => None,
        },
        _ => None,
    }
}

fn as_loop(v: &Value, ctx: &str) -> Result<Vec<[f64; 2]>, String> {
    match v {
        Value::List(items) => items.iter().map(|p| as_pt(p).ok_or_else(|| format!("{ctx}: expected (x, y) points"))).collect(),
        _ => Err(format!("{ctx}: expected a list of (x, y) points")),
    }
}

/// Nesting depth of a raw outline value: 1 = loop of points, 2 = [outer, holes...], 3 = list of those.
fn depth_of(v: &Value) -> usize {
    match v {
        _ if as_pt(v).is_some() => 0,
        Value::List(items) => items.first().map_or(1, |f| 1 + depth_of(f)),
        _ => 0,
    }
}

fn region_val(v: &Value, ctx: &str) -> Result<Region2, String> {
    match v {
        Value::List(loops) if !loops.is_empty() => {
            let outer = as_loop(&loops[0], ctx)?;
            let holes = loops[1..].iter().map(|l| as_loop(l, ctx)).collect::<Result<_, _>>()?;
            Ok(Region2 { outer, holes })
        }
        _ => Err(format!("{ctx}: expected [outer, hole, ...]")),
    }
}

/// Clean a user-drawn region set: orient outers CCW and holes CW, then fill nonzero, so
/// self-overlapping or doubled input still becomes valid regions.
fn normalize(regions: Vec<Region2>, ctx: &str) -> Result<Vec<Region2>, String> {
    let mut contours = Vec::new();
    for r in regions {
        if r.outer.len() < 3 {
            return Err(format!("{ctx}: an outline needs at least 3 points"));
        }
        let mut o = r.outer;
        if nf_type::signed_area(&o) < 0.0 {
            o.reverse();
        }
        contours.push(o);
        for mut h in r.holes {
            if h.len() < 3 {
                continue;
            }
            if nf_type::signed_area(&h) > 0.0 {
                h.reverse();
            }
            contours.push(h);
        }
    }
    let out: Vec<Region2> = nf_type::resolve_rule(&contours, FillRule::NonZero, 0.0)
        .into_iter()
        .map(|r| Region2 { outer: r.outer, holes: r.holes })
        .collect();
    if out.is_empty() {
        return Err(format!("{ctx}: the outline encloses no area"));
    }
    Ok(out)
}

/// Read the outline argument of a soft op. Returns the glyphs and the outline kind
/// ("text", "svg" or "points").
fn read_outline(v: &Value, holes: Option<&Value>, ctx: &str) -> Result<(Vec<Glyph>, String), String> {
    if let Value::List(items) = v {
        if matches!(items.first(), Some(Value::Str(t)) if t == OUTLINE_TAG) {
            if holes.is_some() {
                return Err(format!("{ctx}: holes= only applies to point lists; text/svg outlines carry their own holes"));
            }
            let kind = match items.get(1) {
                Some(Value::Str(k)) => k.clone(),
                _ => return Err(format!("{ctx}: malformed outline value")),
            };
            let mut glyphs = Vec::new();
            for g in &items[2..] {
                let Value::List(gv) = g else { return Err(format!("{ctx}: malformed outline value")) };
                let label = match gv.first() {
                    Some(Value::Str(s)) => s.clone(),
                    _ => return Err(format!("{ctx}: malformed outline value")),
                };
                let meta: Vec<f64> = match gv.get(1) {
                    Some(Value::List(m)) => m.iter().map(|x| x.as_num(ctx)).collect::<Result<_, _>>()?,
                    _ => return Err(format!("{ctx}: malformed outline value")),
                };
                if meta.len() != 6 {
                    return Err(format!("{ctx}: malformed outline value"));
                }
                let color = (meta[2] >= 0.0).then(|| [meta[2], meta[3], meta[4], meta[5]]);
                let regions = gv[2..].iter().map(|r| region_val(r, ctx)).collect::<Result<_, _>>()?;
                glyphs.push(Glyph { label, pivot: [meta[0], meta[1]], color, regions });
            }
            if glyphs.is_empty() {
                return Err(format!("{ctx}: the outline is empty (no visible glyphs or shapes)"));
            }
            return Ok((glyphs, kind));
        }
    }
    let regions = match depth_of(v) {
        1 => {
            let outer = as_loop(v, ctx)?;
            let holes = match holes {
                None => Vec::new(),
                Some(Value::List(hs)) if depth_of(&hs[..].first().cloned().unwrap_or(Value::List(vec![]))) == 1 => {
                    hs.iter().map(|h| as_loop(h, ctx)).collect::<Result<_, _>>()?
                }
                Some(h) if depth_of(h) == 1 => vec![as_loop(h, ctx)?],
                Some(Value::List(hs)) if hs.is_empty() => Vec::new(),
                Some(_) => return Err(format!("{ctx}: holes= expects [[(x,y),...], ...]")),
            };
            vec![Region2 { outer, holes }]
        }
        2 => vec![region_val(v, ctx)?],
        3 => match v {
            Value::List(rs) => rs.iter().map(|r| region_val(r, ctx)).collect::<Result<_, _>>()?,
            _ => unreachable!(),
        },
        _ => {
            return Err(format!(
                "{ctx}: expected an outline: text_outline(...), svg_outline(...), [(x,y),...] (with holes=), or [outer, hole, ...]"
            ))
        }
    };
    if holes.is_some() && depth_of(v) != 1 {
        return Err(format!("{ctx}: holes= only applies to a plain [(x,y),...] outline"));
    }
    let regions = normalize(regions, ctx)?;
    let (mn, mx) = extent(&regions);
    Ok((vec![Glyph { label: "outline".into(), pivot: [(mn[0] + mx[0]) / 2.0, mn[1]], color: None, regions }], "points".into()))
}

fn extent(regions: &[Region2]) -> ([f64; 2], [f64; 2]) {
    let mut mn = [f64::MAX; 2];
    let mut mx = [f64::MIN; 2];
    for p in regions.iter().flat_map(|r| r.outer.iter()) {
        mn = [mn[0].min(p[0]), mn[1].min(p[1])];
        mx = [mx[0].max(p[0]), mx[1].max(p[1])];
    }
    (mn, mx)
}

// ------------------------------------------------------------------ text_outline

fn op_text_outline(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let text = opt_str(arg(pos, kw, 0, &["text"]), &ctx, "text")?.ok_or(format!("{ctx}: missing text"))?;
    let text = text.replace("\\n", "\n");
    let font_s = opt_str(arg(pos, kw, 1, &["font"]), &ctx, "font")?
        .ok_or(format!("{ctx}: missing font= (a font(...) handle or a font file path)"))?;
    let spec = FontSpec::from_handle(font_s).unwrap_or(FontSpec { path: font_s.to_string(), index: 0, axes: vec![], instance: None });
    let font = load_font(cx.scene, &spec).map_err(|e| format!("{ctx}: {e}"))?;
    let height = positive(opt_num(kw.get("height"), &ctx, "height")?, &ctx, "height")?;
    let size = positive(opt_num(kw.get("size"), &ctx, "size")?, &ctx, "size")?;
    let size = match (height, size) {
        (Some(_), Some(_)) => return Err(format!("{ctx}: give height= (cap height) or size= (em size), not both")),
        (_, Some(s)) => nf_type::Size::Em(s),
        (h, None) => nf_type::Size::CapHeight(h.unwrap_or(1.0)),
    };
    let scale_hint = match size {
        nf_type::Size::Em(s) => s,
        nf_type::Size::CapHeight(h) => h,
    };
    let case = match opt_str(kw.get("case"), &ctx, "case")?.unwrap_or("none") {
        "none" => nf_type::Case::None,
        "upper" => nf_type::Case::Upper,
        "lower" => nf_type::Case::Lower,
        other => return Err(format!("{ctx}: case must be none, upper or lower (got '{other}')")),
    };
    let style = nf_type::TextStyle {
        size,
        tracking: opt_num(kw.get("tracking"), &ctx, "tracking")?.unwrap_or(0.0),
        leading: positive(opt_num(kw.get("leading"), &ctx, "leading")?, &ctx, "leading")?,
        align: nf_type::Align::parse(opt_str(kw.get("align"), &ctx, "align")?.unwrap_or("left")).map_err(|e| format!("{ctx}: {e}"))?,
        kerning: opt_bool(kw.get("kerning"), &ctx, "kerning")?.unwrap_or(true),
        max_width: positive(opt_num(kw.get("max_width"), &ctx, "max_width")?, &ctx, "max_width")?,
        case,
        tolerance: positive(opt_num(kw.get("tolerance"), &ctx, "tolerance")?, &ctx, "tolerance")?.unwrap_or(scale_hint * 0.001),
    };
    let lay = nf_type::layout(&font, &text, &style).map_err(|e| format!("{ctx}: {e}"))?;
    if !lay.missing.is_empty() {
        let list: Vec<String> = lay.missing.iter().map(|c| format!("'{c}' (U+{:04X})", *c as u32)).collect();
        cx.scene.push_warning(format!("{ctx}: font '{}' has no glyph for {}; drawn as nothing", font.full_name, list.join(", ")));
    }
    if font.fs_type & 0x000E == 0x0002 || font.fs_type & 0x0004 != 0 {
        cx.scene.push_warning(format!("{ctx}: font '{}' licence: {}", font.full_name, nf_type::embedding_note(font.fs_type)));
    }
    let min_area = (scale_hint * 1e-4).powi(2);
    let mut glyphs = Vec::new();
    for g in &lay.glyphs {
        let regions: Vec<Region2> =
            nf_type::resolve(&g.shape, min_area).into_iter().map(|r| Region2 { outer: r.outer, holes: r.holes }).collect();
        if regions.is_empty() {
            continue;
        }
        glyphs.push(Glyph { label: g.ch.to_string(), pivot: g.pivot, color: None, regions });
    }
    if glyphs.is_empty() {
        return Err(format!("{ctx}: '{text}' has no visible glyphs in this font"));
    }
    Ok(outline_val("text", &glyphs))
}

// ------------------------------------------------------------------ svg_outline

fn op_svg_outline(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let path = opt_str(arg(pos, kw, 0, &["path"]), &ctx, "path")?.ok_or(format!("{ctx}: missing SVG path"))?;
    let (bytes, _) = read_bytes(cx.scene, path, MAX_SVG_BYTES).map_err(|e| format!("{ctx}: {e}"))?;
    let src = String::from_utf8(bytes).map_err(|_| format!("{ctx}: '{path}' is not UTF-8 text"))?;
    let flatten = positive(opt_num(kw.get("flatten"), &ctx, "flatten")?, &ctx, "flatten")?.unwrap_or(0.25);
    let doc = nf_type::parse_svg(&src, flatten).map_err(|e| format!("{ctx}: {e}"))?;
    let layer = opt_str(kw.get("layer").or_else(|| kw.get("id")), &ctx, "layer")?;
    let shapes: Vec<&nf_type::SvgShape> = doc
        .shapes
        .iter()
        .filter(|s| layer.is_none_or(|l| s.id == l || s.path_ids.iter().any(|p| p == l)))
        .collect();
    if shapes.is_empty() {
        let mut ids: Vec<&str> = doc.shapes.iter().flat_map(|s| s.path_ids.iter().map(String::as_str).chain([s.id.as_str()])).filter(|s| !s.is_empty()).collect();
        ids.sort_unstable();
        ids.dedup();
        return Err(match layer {
            Some(l) => format!("{ctx}: no painted shapes under id '{l}' (ids: {})", if ids.is_empty() { "none".into() } else { ids.join(", ") }),
            None => format!("{ctx}: '{path}' has no painted shapes"),
        });
    }
    let rule_s = opt_str(kw.get("fill_rule"), &ctx, "fill_rule")?.unwrap_or("auto");
    let forced = match rule_s {
        "auto" => None,
        "nonzero" => Some(FillRule::NonZero),
        "evenodd" => Some(FillRule::EvenOdd),
        other => return Err(format!("{ctx}: fill_rule must be auto, nonzero or evenodd (got '{other}')")),
    };
    // scale: fit the selection's box to height= (or width=), bottom-left at the origin
    let mut mn = [f64::MAX; 2];
    let mut mx = [f64::MIN; 2];
    for p in shapes.iter().flat_map(|s| s.shape.contours.iter().flatten()) {
        mn = [mn[0].min(p[0]), mn[1].min(p[1])];
        mx = [mx[0].max(p[0]), mx[1].max(p[1])];
    }
    let (w, h) = (mx[0] - mn[0], mx[1] - mn[1]);
    if !(w > 0.0 && h > 0.0) {
        return Err(format!("{ctx}: the selected shapes have no area"));
    }
    let height = positive(opt_num(kw.get("height"), &ctx, "height")?, &ctx, "height")?;
    let width = positive(opt_num(kw.get("width"), &ctx, "width")?, &ctx, "width")?;
    let s = match (height, width) {
        (Some(_), Some(_)) => return Err(format!("{ctx}: give height= or width=, not both")),
        (_, Some(wd)) => wd / w,
        (hh, None) => hh.unwrap_or(1.0) / h,
    };
    let min_area = opt_num(kw.get("min_area"), &ctx, "min_area")?.unwrap_or(1e-6 * w * h * s * s);
    let merge = opt_bool(kw.get("merge"), &ctx, "merge")?.unwrap_or(true);
    let map = |p: &[f64; 2]| [(p[0] - mn[0]) * s, (p[1] - mn[1]) * s];
    let mut glyphs: Vec<Glyph> = Vec::new();
    let mut warned = 0usize;
    for (i, sh) in shapes.iter().enumerate() {
        let contours: Vec<Vec<[f64; 2]>> = sh.shape.contours.iter().map(|c| c.iter().map(map).collect()).collect();
        let file_rule = if sh.from_stroke { FillRule::NonZero } else { sh.shape.fill };
        let rule = forced.unwrap_or(file_rule);
        // nested same-direction loops are how many tracers draw holes (evenodd is intended);
        // warn only when separate loops cross, as in overlapping letter strokes
        if forced.is_none() && rule == FillRule::EvenOdd && contours_cross(&contours) {
            let loss = nf_type::evenodd_loss(&contours);
            if loss > 1e-3 * nf_type::region::filled_area(&contours, FillRule::NonZero).max(1e-300) {
                warned += 1;
                if warned <= 3 {
                    cx.scene.push_warning(format!(
                        "{ctx}: shape '{}' uses fill-rule evenodd, which cuts {loss:.4} units² out of overlapping parts; pass fill_rule=\"nonzero\" to keep them",
                        if sh.id.is_empty() { format!("#{i}") } else { sh.id.clone() }
                    ));
                }
            }
        }
        let regions: Vec<Region2> =
            nf_type::resolve_rule(&contours, rule, min_area).into_iter().map(|r| Region2 { outer: r.outer, holes: r.holes }).collect();
        if regions.is_empty() {
            continue;
        }
        let color = Some(sh.color);
        let same = if merge { glyphs.iter_mut().find(|g| g.color == color) } else { None };
        match same {
            Some(g) => g.regions.extend(regions),
            None => glyphs.push(Glyph {
                label: if sh.id.is_empty() { format!("shape{i}") } else { sh.id.clone() },
                pivot: [0.0, 0.0],
                color,
                regions,
            }),
        }
    }
    // merged colours: union overlapping pieces (nonzero over consistently oriented loops)
    for g in &mut glyphs {
        if g.regions.len() > 1 {
            g.regions = normalize(std::mem::take(&mut g.regions), &ctx)?;
        }
        let (a, b) = extent(&g.regions);
        g.pivot = [(a[0] + b[0]) / 2.0, a[1]];
    }
    if glyphs.is_empty() {
        return Err(format!("{ctx}: every shape was smaller than min_area"));
    }
    let skipped: Vec<String> = doc.skipped.iter().map(|(k, n)| format!("{k}×{n}")).collect();
    if !skipped.is_empty() {
        cx.scene.push_warning(format!("{ctx}: ignored SVG elements: {} (convert text and images to paths first)", skipped.join(", ")));
    }
    Ok(outline_val("svg", &glyphs))
}

/// True when edges of two different contours properly intersect (grid-binned segment test).
fn contours_cross(contours: &[Vec<[f64; 2]>]) -> bool {
    let segs: Vec<(usize, [f64; 2], [f64; 2])> = contours
        .iter()
        .enumerate()
        .flat_map(|(ci, c)| (0..c.len()).map(move |k| (ci, c[k], c[(k + 1) % c.len()])))
        .collect();
    if contours.len() < 2 || segs.is_empty() {
        return false;
    }
    let mut mn = [f64::MAX; 2];
    let mut mx = [f64::MIN; 2];
    for (_, a, b) in &segs {
        for p in [a, b] {
            mn = [mn[0].min(p[0]), mn[1].min(p[1])];
            mx = [mx[0].max(p[0]), mx[1].max(p[1])];
        }
    }
    let n = ((segs.len() as f64).sqrt().ceil() as usize).clamp(1, 512);
    let (cw, ch) = (((mx[0] - mn[0]) / n as f64).max(1e-300), ((mx[1] - mn[1]) / n as f64).max(1e-300));
    let mut grid: Vec<Vec<u32>> = vec![Vec::new(); n * n];
    for (i, (_, a, b)) in segs.iter().enumerate() {
        let (x0, x1) = (((a[0].min(b[0]) - mn[0]) / cw) as usize, ((a[0].max(b[0]) - mn[0]) / cw) as usize);
        let (y0, y1) = (((a[1].min(b[1]) - mn[1]) / ch) as usize, ((a[1].max(b[1]) - mn[1]) / ch) as usize);
        for y in y0.min(n - 1)..=y1.min(n - 1) {
            for x in x0.min(n - 1)..=x1.min(n - 1) {
                grid[x + n * y].push(i as u32);
            }
        }
    }
    let orient = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    for bin in &grid {
        for (k, &i) in bin.iter().enumerate() {
            let (ci, a, b) = segs[i as usize];
            for &j in &bin[k + 1..] {
                let (cj, c, d) = segs[j as usize];
                if ci == cj {
                    continue;
                }
                let (o1, o2) = (orient(a, b, c), orient(a, b, d));
                let (o3, o4) = (orient(c, d, a), orient(c, d, b));
                if o1 * o2 < 0.0 && o3 * o4 < 0.0 {
                    return true;
                }
            }
        }
    }
    false
}

// ------------------------------------------------------------------ soft ops

#[derive(Clone, Copy, PartialEq)]
enum Plane {
    Xy,
    Xz,
}

struct Common {
    glyphs: Vec<Glyph>,
    plane: Plane,
    parts: Option<String>,
    color: Option<[f32; 4]>,
}

fn common(cx: &ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Common, String> {
    let ctx = &cx.ctx;
    let o = arg(pos, kw, 0, &["outline"]).ok_or(format!("{ctx}: missing outline"))?;
    let (glyphs, kind) = read_outline(o, kw.get("holes"), ctx)?;
    let plane = match opt_str(kw.get("plane"), ctx, "plane")? {
        None if kind == "points" => Plane::Xy,
        None => Plane::Xz,
        Some("xy") => Plane::Xy,
        Some("xz") => Plane::Xz,
        Some(other) => return Err(format!("{ctx}: plane must be xy or xz (got '{other}')")),
    };
    let parts = opt_str(kw.get("parts"), ctx, "parts")?.map(str::to_string);
    if let Some(p) = &parts {
        if p.is_empty() || p.starts_with('_') || !p.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
            return Err(format!("{ctx}: parts= needs a plain name like \"toy\" (letters, digits, _ or -, not starting with _)"));
        }
        for k in ["center", "z0"] {
            if kw.contains_key(k) {
                return Err(format!("{ctx}: {k}= is not supported with parts=; use at= to place the set"));
            }
        }
    }
    let color = kw.get("color").map(|v| v.as_rgba(&format!("{ctx}: color"))).transpose()?;
    Ok(Common { glyphs, plane, parts, color })
}

fn shared_size(glyphs: &[Glyph]) -> f64 {
    glyphs
        .iter()
        .map(|g| {
            let (a, b) = extent(&g.regions);
            (b[0] - a[0]).max(b[1] - a[1])
        })
        .fold(0.0, f64::max)
}

fn material_for(rgba: [f32; 4]) -> Material {
    Material {
        name: format!("rgb_{:.2}_{:.2}_{:.2}", rgba[0], rgba[1], rgba[2]),
        color: rgba,
        metallic: 0.0,
        roughness: 0.5,
        ..Default::default()
    }
}

/// Orient, colour and emit the per-glyph meshes: one merged mesh, or one part per glyph.
fn finish(cx: &mut ExtCtx<'_>, c: &Common, meshes: Vec<PolyMesh>, kw: &Kw, notes: Vec<String>) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    for n in notes {
        cx.scene.push_warning(format!("{ctx}: {n}"));
    }
    let mut out = Vec::with_capacity(meshes.len());
    for (g, mut m) in c.glyphs.iter().zip(meshes) {
        if c.plane == Plane::Xz {
            m.rotate_deg(90.0, 0.0, 0.0);
        }
        let rgba = c.color.or_else(|| g.color.map(|k| [k[0] as f32, k[1] as f32, k[2] as f32, k[3] as f32]));
        if let Some(rgba) = rgba {
            m.assign_material(material_for(rgba), None);
        }
        out.push(m);
    }
    match &c.parts {
        None => {
            let mut all = PolyMesh::new();
            for m in &out {
                all.append_mesh(m);
            }
            Ok(Value::Mesh(all))
        }
        Some(prefix) => {
            let rot = kw.get("rot").or_else(|| kw.get("rotate")).map(|v| v.as_vec3(&format!("{ctx}: rot"))).transpose()?;
            let at = kw.get("at").map(|v| v.as_vec3(&format!("{ctx}: at"))).transpose()?;
            let n = out.len();
            for (i, mut m) in out.into_iter().enumerate() {
                if let Some(r) = rot {
                    m.rotate_deg(r.x, r.y, r.z);
                }
                if let Some(a) = at {
                    m.translate(Vec3::new(a.x, a.y, a.z));
                }
                let name = format!("{prefix}_{i}");
                cx.scene.set_part(name.clone(), m).map_err(|e| format!("{ctx}: {e}"))?;
                cx.scene.set_part_group(&name, prefix).map_err(|e| format!("{ctx}: {e}"))?;
                cx.touched_parts.push(name);
            }
            Ok(Value::Num(n as f64))
        }
    }
}

fn profile_arg(v: Option<&Value>, ctx: &str) -> Result<Option<Profile>, String> {
    match v {
        None => Ok(None),
        Some(Value::Str(s)) => Profile::parse(s).map(Some).map_err(|e| format!("{ctx}: {e}")),
        Some(v) => Ok(Some(Profile::Points(v.as_vec2_list(&format!("{ctx}: profile"))?))),
    }
}

fn edge_profile_arg(v: Option<&Value>, ctx: &str) -> Result<Option<EdgeProfile>, String> {
    match v {
        None => Ok(None),
        Some(Value::Str(s)) => EdgeProfile::parse(s).map(Some).map_err(|e| format!("{ctx}: {e}")),
        Some(v) => Ok(Some(EdgeProfile::Points(v.as_vec2_list(&format!("{ctx}: profile"))?))),
    }
}

fn op_puff(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let c = common(cx, pos, kw)?;
    let mut opts = PuffOptions {
        depth: positive(opt_num(arg(pos, kw, 1, &["depth"]), &ctx, "depth")?, &ctx, "depth")?,
        edge: opt_num(kw.get("edge"), &ctx, "edge")?,
        res: positive(opt_num(kw.get("res"), &ctx, "res")?, &ctx, "res")?,
        ..Default::default()
    };
    if let Some(e) = opts.edge {
        if e < 0.0 {
            return Err(format!("{ctx}: edge must be >= 0"));
        }
    }
    if let Some(p) = profile_arg(kw.get("profile"), &ctx)? {
        opts.profile = p;
    }
    opts.sides = match opt_str(kw.get("sides"), &ctx, "sides")?.unwrap_or("both") {
        "both" => Sides::Both,
        "top" => Sides::Top,
        other => return Err(format!("{ctx}: sides must be both or top (got '{other}')")),
    };
    if let Some(s) = opt_num(kw.get("smooth"), &ctx, "smooth")? {
        if !(0.0..=20.0).contains(&s) || s.fract() != 0.0 {
            return Err(format!("{ctx}: smooth must be a whole number from 0 to 20"));
        }
        opts.smooth = s as usize;
    }
    // one resolution and one inflation scale for every glyph, so equal strokes get equal swell
    let res = opts.res.unwrap_or(shared_size(&c.glyphs) / 80.0);
    opts.res = Some(res);
    let mut fields = Vec::with_capacity(c.glyphs.len());
    for g in &c.glyphs {
        let (f, _) = nf_soft::puff_fields(&g.regions, &opts).map_err(|e| format!("{ctx}: glyph '{}': {e}", g.label))?;
        fields.push(f);
    }
    let u_ref = fields.iter().flatten().flat_map(|f| f.u.iter().copied()).fold(0.0f64, f64::max);
    if u_ref <= 0.0 {
        return Err(format!("{ctx}: the outline is too thin to inflate at res={res}; pass a smaller res="));
    }
    opts.u_ref = Some(u_ref);
    let mut meshes = Vec::new();
    let mut notes = Vec::new();
    for (g, f) in c.glyphs.iter().zip(&fields) {
        let (m, rep) = nf_soft::puff_from_fields(f, res, &opts, cx.op_id).map_err(|e| format!("{ctx}: glyph '{}': {e}", g.label))?;
        notes.extend(rep.notes);
        meshes.push(m);
    }
    finish(cx, &c, meshes, kw, notes)
}

fn round_like(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw, opts: RoundOptions) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let c = common(cx, pos, kw)?;
    let opts = RoundOptions { res: Some(opts.res.unwrap_or(shared_size(&c.glyphs) / 40.0)), ..opts };
    let mut meshes = Vec::new();
    let mut notes = Vec::new();
    for g in &c.glyphs {
        let (m, rep) = nf_soft::round_extrude(&g.regions, &opts, cx.op_id).map_err(|e| format!("{ctx}: glyph '{}': {e}", g.label))?;
        for n in rep.notes {
            if !notes.contains(&n) {
                notes.push(n);
            }
        }
        meshes.push(m);
    }
    finish(cx, &c, meshes, kw, notes)
}

fn op_round(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let d = RoundOptions::default();
    let segs = opt_num(arg(pos, kw, 3, &["segs"]), &ctx, "segs")?.unwrap_or(d.segs as f64);
    if !(1.0..=64.0).contains(&segs) || segs.fract() != 0.0 {
        return Err(format!("{ctx}: segs must be a whole number from 1 to 64"));
    }
    let opts = RoundOptions {
        depth: positive(opt_num(arg(pos, kw, 1, &["depth"]), &ctx, "depth")?, &ctx, "depth")?.unwrap_or(d.depth),
        r: opt_num(arg(pos, kw, 2, &["r"]), &ctx, "r")?.unwrap_or(d.r).max(0.0),
        segs: segs as usize,
        profile: edge_profile_arg(kw.get("profile"), &ctx)?.unwrap_or(d.profile),
        top_only: opt_bool(kw.get("top_only"), &ctx, "top_only")?.unwrap_or(false),
        res: positive(opt_num(kw.get("res"), &ctx, "res")?, &ctx, "res")?,
        bulge: 0.0,
    };
    round_like(cx, pos, kw, opts)
}

fn op_pillow(cx: &mut ExtCtx<'_>, pos: &[Value], kw: &Kw) -> Result<Value, String> {
    let ctx = cx.ctx.clone();
    let depth = positive(opt_num(arg(pos, kw, 1, &["depth"]), &ctx, "depth")?, &ctx, "depth")?.unwrap_or(0.2);
    let r = opt_num(arg(pos, kw, 2, &["r"]), &ctx, "r")?.unwrap_or(0.25 * depth).max(0.0);
    let bulge = opt_num(kw.get("bulge"), &ctx, "bulge")?.unwrap_or(0.3 * r).max(0.0);
    let opts = RoundOptions {
        depth,
        r,
        segs: 6,
        profile: EdgeProfile::Circle,
        top_only: false,
        res: positive(opt_num(kw.get("res"), &ctx, "res")?, &ctx, "res")?,
        bulge,
    };
    round_like(cx, pos, kw, opts)
}
