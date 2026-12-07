//! Lay out lines of text and print each visible glyph's pen x (em = 100), for comparison with
//! a browser. `cargo run -p nf-type --example layout_dump -- FONT [axis=value ...] < lines.txt`

use nf_type::{layout, Font, Size, TextStyle};
use std::io::Read;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().ok_or("usage: layout_dump FONT [axis=value ...] < lines")?;
    let mut font = Font::parse(std::fs::read(path).map_err(|e| e.to_string())?, 0)?;
    let vars: Vec<(String, f64)> = args[1..]
        .iter()
        .filter_map(|a| a.split_once('=').and_then(|(k, v)| v.parse().ok().map(|v| (k.to_string(), v))))
        .collect();
    font.set_variations(&vars)?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).map_err(|e| e.to_string())?;
    let style = TextStyle { size: Size::Em(100.0), ..Default::default() };
    let mut out = Vec::new();
    for line in input.lines() {
        let l = layout(&font, line, &style)?;
        let xs: Vec<(usize, f64)> = l.glyphs.iter().map(|g| (g.char_index, g.origin[0])).collect();
        out.push(serde_json::json!({ "text": line, "x": xs, "kerned": l.kerned_pairs, "width": l.lines[0].width }));
    }
    println!("{}", serde_json::Value::Array(out));
    Ok(())
}
