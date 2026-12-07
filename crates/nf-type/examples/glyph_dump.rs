//! Dump glyph metrics and outline measurements as JSON, for comparison with fontTools.
//!
//! `cargo run -p nf-type --example glyph_dump -- FONT "text" [axis=value ...] [instance=Name]`

use nf_type::{flatten, signed_area, Font};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().ok_or("usage: glyph_dump FONT TEXT [axis=value ...]")?;
    let text = args.get(1).cloned().unwrap_or_else(|| "Hamburgefonstiv".into());
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut font = Font::parse(data, 0)?;
    let mut vars = Vec::new();
    for a in &args[2.min(args.len())..] {
        let (k, v) = a.split_once('=').ok_or("expected axis=value")?;
        if k == "instance" {
            font.set_instance(v)?;
        } else {
            vars.push((k.to_string(), v.parse::<f64>().map_err(|e| e.to_string())?));
        }
    }
    if !vars.is_empty() {
        font.set_variations(&vars)?;
    }
    let mut glyphs = Vec::new();
    for ch in text.chars() {
        let gid = font.glyph_index(ch);
        let segs = font.outline(gid)?;
        let contours = flatten(&segs, 0.01);
        let area: f64 = contours.iter().map(|c| signed_area(c)).sum();
        let mut mn = [f64::MAX; 2];
        let mut mx = [f64::MIN; 2];
        for p in contours.iter().flatten() {
            mn = [mn[0].min(p[0]), mn[1].min(p[1])];
            mx = [mx[0].max(p[0]), mx[1].max(p[1])];
        }
        glyphs.push(serde_json::json!({
            "ch": ch.to_string(), "gid": gid, "advance": font.advance(gid),
            "area": area, "contours": contours.len(), "evenodd_loss": nf_type::evenodd_loss(&contours), "regions": nf_type::resolve_rule(&contours, nf_type::FillRule::NonZero, 0.0).len(),
            "bbox": if contours.is_empty() { serde_json::Value::Null } else { serde_json::json!([mn[0], mn[1], mx[0], mx[1]]) },
        }));
    }
    let chars: Vec<char> = text.chars().collect();
    let kerns: Vec<f64> = chars.windows(2).map(|w| font.pair_adjust(font.glyph_index(w[0]), font.glyph_index(w[1])).first_advance).collect();
    let out = serde_json::json!({
        "family": font.family, "style": font.style_name, "upem": font.units_per_em,
        "fs_type": font.fs_type, "axes": font.axes.iter().map(|a| serde_json::json!([a.tag, a.min, a.default, a.max])).collect::<Vec<_>>(),
        "coords": font.normalized_coords(), "glyphs": glyphs, "kerns": kerns,
        "ascender": font.ascender, "descender": font.descender, "cap_height": font.cap_height,
    });
    println!("{out}");
    Ok(())
}
