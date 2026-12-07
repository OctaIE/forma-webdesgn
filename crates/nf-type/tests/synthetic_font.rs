//! Builds a tiny TrueType font in memory (no font files in the repo) and checks parsing,
//! composite glyphs, implied on-curve points, kerning, variations and layout.

use nf_type::{flatten, layout, region, signed_area, Align, FillRule, Font, Size, TextStyle};

#[path = "support/testfont.rs"]
mod testfont;
use testfont::build;

fn area_of(font: &Font, gid: u16) -> f64 {
    flatten(&font.outline(gid).expect("outline"), 0.01).iter().map(|c| signed_area(c)).sum()
}

#[test]
fn parses_glyphs_composites_and_implied_points() {
    let font = Font::parse(build(false), 0).expect("font");
    assert_eq!(font.units_per_em, 1000.0);
    assert_eq!(font.num_glyphs, 5);
    assert_eq!((font.glyph_index('A'), font.glyph_index('D'), font.glyph_index('Z')), (1, 4, 0));
    // A: two overlapping clockwise squares; nonzero union is 7/4 of one square
    let a = flatten(&font.outline(1).expect("A"), 0.01);
    assert_eq!(a.len(), 2);
    let r = region::resolve_rule(&a, FillRule::NonZero, 0.0);
    assert_eq!(r.len(), 1);
    assert!((r[0].area() - 70_000.0).abs() < 1e-6, "{}", r[0].area());
    assert!((region::evenodd_loss(&a) - 10_000.0).abs() < 1e-6);
    // B: square with a hole
    let b = region::resolve_rule(&flatten(&font.outline(2).expect("B"), 0.01), FillRule::NonZero, 0.0);
    assert_eq!((b.len(), b[0].holes.len()), (1, 1));
    assert!((b[0].area() - 120_000.0).abs() < 1e-6);
    // C: composite of A shifted 300; USE_MY_METRICS keeps the outline where it is
    let c = font.outline(3).expect("C");
    let cb = flatten(&c, 0.01).into_iter().flatten().fold([f64::MAX, f64::MIN], |m, p| [m[0].min(p[0]), m[1].max(p[0])]);
    assert_eq!(cb, [300.0, 600.0]);
    // static fonts take the advance from hmtx, as browsers do
    assert_eq!(font.advance(3), 450.0);
    // D: four off-curve points make four parabolic arcs: 5/6 of the square
    let d = area_of(&font, 4).abs();
    assert!((d - 360_000.0 * 5.0 / 6.0).abs() < 50.0, "{d}");
}

#[test]
fn kerning_tracking_lines_and_alignment() {
    let font = Font::parse(build(false), 0).expect("font");
    assert!(font.has_kerning());
    let style = TextStyle { size: Size::Em(1000.0), ..Default::default() };
    let l = layout(&font, "AB", &style).expect("layout");
    assert_eq!(l.kerned_pairs, 1);
    assert_eq!(l.glyphs[1].origin[0], 400.0 - 50.0);
    let no_kern = layout(&font, "AB", &TextStyle { kerning: false, ..style }).expect("layout");
    assert_eq!(no_kern.glyphs[1].origin[0], 400.0);
    let tracked = layout(&font, "AB", &TextStyle { tracking: 0.1, ..style }).expect("layout");
    assert_eq!(tracked.glyphs[1].origin[0], 400.0 - 50.0 + 100.0);
    let two = layout(&font, "AB\nC", &TextStyle { align: Align::Center, leading: Some(1.5), ..style }).expect("layout");
    assert_eq!(two.lines.len(), 2);
    assert_eq!(two.lines[1].baseline, -1500.0);
    assert_eq!(two.glyphs[0].origin[0], -(400.0 + 600.0 - 50.0) / 2.0);
    let cap = layout(&font, "B", &TextStyle { size: Size::CapHeight(2.0), ..style }).expect("layout");
    // no OS/2 and no 'H': cap height falls back to 0.9 x ascender
    assert!((cap.cap_height - 2.0).abs() < 1e-9, "{}", cap.cap_height);
    let missing = layout(&font, "AZ", &style).expect("layout");
    assert_eq!(missing.missing, vec!['Z']);
    let wrapped = layout(&font, "AB AB AB", &TextStyle { max_width: Some(1500.0), ..style }).expect("layout");
    assert_eq!(wrapped.lines.len(), 3);
}

#[test]
fn variations_move_points_and_advances() {
    let mut font = Font::parse(build(true), 0).expect("font");
    assert!(font.is_variable());
    assert_eq!(font.axes[0].tag, "wght");
    assert_eq!(font.advance(2), 600.0);
    let x_min = |f: &Font| flatten(&f.outline(2).expect("B"), 0.01).into_iter().flatten().map(|p| p[0]).fold(f64::MAX, f64::min);
    assert_eq!(x_min(&font), 0.0);
    font.set_variations(&[("wght".into(), 900.0)]).expect("set");
    assert_eq!(font.normalized_coords(), &[1.0]);
    assert_eq!(font.advance(2), 700.0);
    assert_eq!(x_min(&font), 20.0);
    font.set_variations(&[("wght".into(), 650.0)]).expect("set");
    assert_eq!(font.advance(2), 650.0);
    assert_eq!(x_min(&font), 10.0);
    // below the default the tuple (peak +1) does not apply
    font.set_variations(&[("wght".into(), 200.0)]).expect("set");
    assert_eq!(font.advance(2), 600.0);
    font.set_instance("instance 0").expect("named instance");
    assert_eq!(font.advance(2), 700.0);
    let err = font.set_variations(&[("wdth".into(), 50.0)]).expect_err("unknown axis");
    assert!(err.contains("wght"), "{err}");
    // unrelated glyphs are untouched
    assert_eq!(font.advance(1), 400.0);
}

#[test]
fn rejects_non_fonts_clearly() {
    assert!(Font::parse(b"wOF2xxxxxxxxxxxx".to_vec(), 0).expect_err("woff2").contains("WOFF2"));
    assert!(Font::parse(b"hello world, not a font".to_vec(), 0).is_err());
    assert!(Font::parse(Vec::new(), 0).is_err());
}
