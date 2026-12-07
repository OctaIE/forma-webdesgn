//! End-to-end: Sculta-Pipe scripts using the NF ops, with fonts and SVGs passed as request
//! assets (no files on disk, so the same paths work in sandboxed mode).

#[path = "../../nf-type/tests/support/testfont.rs"]
mod testfont;

use sculta_core::{Observation, Scene};
use sculta_lang::{eval_script, Dialect};

fn scene() -> Scene {
    nf_ops::register().expect("register");
    let mut s = Scene::new();
    s.strict_manifold = true;
    s.assets.insert("t.ttf".into(), testfont::build(false));
    s.assets.insert("tv.ttf".into(), testfont::build(true));
    s
}

fn run(s: &mut Scene, src: &str) -> Observation {
    eval_script(s, Dialect::Pipe, src).unwrap_or_else(|e| panic!("script failed: {e}\n{src}"))
}

fn assert_solid(obs: &Observation, part: &str) {
    let inv = obs.parts.get(part).unwrap_or_else(|| panic!("no part {part} in {:?}", obs.parts.keys()));
    assert!(inv.watertight && inv.non_manifold_edges == 0 && inv.consistent_winding, "{part}: {inv:?}");
}

#[test]
fn text_puff_makes_one_watertight_part_per_glyph() {
    let mut s = scene();
    let obs = run(&mut s, "f = font(\"t.ttf\")\nw = text_outline(\"AB\", font=f, height=1)\nn = puff(w, depth=0.1, parts=\"t\", at=(5, 0, 0))");
    assert_solid(&obs, "t_0");
    assert_solid(&obs, "t_1");
    assert_eq!(s.get_scalar("n"), Some(2.0));
    assert_eq!(s.part_group("t_0"), Some("t"));
    // 'A' is two overlapping squares: filled nonzero it is one solid with no hole
    assert_eq!(obs.parts["t_0"].genus, 0);
    // 'B' is a square with a hole
    assert_eq!(obs.parts["t_1"].genus, 1);
    // text stands up in XZ: thin along Y, placed by at=
    let bb = s.get_part("t_1").unwrap().aabb();
    assert!(bb.size().y < bb.size().z && bb.min.x > 5.0, "{bb:?}");
}

#[test]
fn merged_text_round_extrude_and_plane_override() {
    let mut s = scene();
    let obs = run(&mut s, "w = text_outline(\"AB\", font=\"t.ttf\", size=2)\nsign = round_extrude(w, depth=0.2, r=0.03, plane=\"xy\")");
    assert_solid(&obs, "sign");
    let bb = s.get_part("sign").unwrap().aabb();
    assert!((bb.size().z - 0.2).abs() < 1e-6, "{bb:?}");
}

#[test]
fn variable_fonts_take_axis_keywords_and_reject_unknown_axes() {
    let mut s = scene();
    // the test font moves B's outline +20 units (0.02 em) at wght=900
    run(&mut s, "w = text_outline(\"B\", font=font(\"tv.ttf\", wght=900), size=1)\nb = puff(w, plane=\"xy\")");
    let heavy = s.get_part("b").unwrap().aabb().min.x;
    run(&mut s, "w = text_outline(\"B\", font=font(\"tv.ttf\"), size=1)\nb = puff(w, plane=\"xy\")");
    let normal = s.get_part("b").unwrap().aabb().min.x;
    assert!((heavy - normal - 0.02).abs() < 1e-6, "wght=900 should move B by 0.02: {heavy} vs {normal}");
    let err = eval_script(&mut s, Dialect::Pipe, "f = font(\"tv.ttf\", wdth=50)").unwrap_err();
    assert!(err.contains("wght"), "error should list the font's axes: {err}");
}

#[test]
fn missing_glyphs_warn_and_sandbox_rules_apply() {
    let mut s = scene();
    let obs = run(&mut s, "w = text_outline(\"AZ\", font=\"t.ttf\")\na = puff(w)");
    assert!(obs.warnings.iter().any(|w| w.contains("'Z'")), "{:?}", obs.warnings);
    let mut s = scene();
    s.allow_fs_import = false;
    let err = eval_script(&mut s, Dialect::Pipe, "f = font(\"/no/such/font.ttf\")").unwrap_err();
    assert!(err.contains("disabled"), "{err}");
    // assets still work in sandboxed mode
    run(&mut s, "f = font(\"t.ttf\")");
}

const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 150 50">
  <g id="mark">
    <rect x="0" y="0" width="40" height="40" fill="#ff0000"/>
    <rect x="30" y="10" width="20" height="20" fill="#ff0000"/>
  </g>
  <path id="frame" fill="#00ff00" d="M100 0 H140 V40 H100 Z M110 10 V30 H130 V10 Z"/>
  <g id="word">
    <path fill-rule="evenodd" fill="#0000ff" d="M60 0 H90 V30 H60 Z M70 10 H100 V40 H70 Z"/>
  </g>
</svg>"##;

#[test]
fn svg_layers_colours_and_fill_rule_warning() {
    let mut s = scene();
    s.assets.insert("logo.svg".into(), SVG.as_bytes().to_vec());
    // the blue evenodd path's squares cross: even-odd would cut their overlap -> warning
    let obs = run(&mut s, "_l = svg_outline(\"logo.svg\")");
    assert!(obs.warnings.iter().any(|w| w.contains("evenodd")), "{:?}", obs.warnings);
    // nonzero keeps it whole; the two red rects merge into one colour; the frame keeps its hole
    let obs = run(&mut s, "l = svg_outline(\"logo.svg\", height=1, fill_rule=\"nonzero\")\nn = pillow(l, 0.2, 0.04, parts=\"logo\")");
    assert_eq!(s.get_scalar("n"), Some(3.0));
    for p in ["logo_0", "logo_1", "logo_2"] {
        assert_solid(&obs, p);
    }
    assert!(obs.warnings.iter().all(|w| !w.contains("evenodd")), "{:?}", obs.warnings);
    assert_eq!((obs.parts["logo_0"].genus, obs.parts["logo_1"].genus, obs.parts["logo_2"].genus), (0, 1, 0));
    let red = &s.get_part("logo_0").unwrap().materials;
    assert!(red.iter().any(|m| m.color[0] > 0.9 && m.color[2] < 0.1), "{red:?}");
    // layer selection, and a clear error listing the ids when it matches nothing
    let obs = run(&mut s, "l = svg_outline(\"logo.svg\", layer=\"frame\", width=2)\nf = round_extrude(l, depth=0.1, r=0.02, plane=\"xy\")");
    assert_eq!(obs.parts["f"].genus, 1);
    assert!((s.get_part("f").unwrap().aabb().size().x - 2.0).abs() < 1e-6);
    let err = eval_script(&mut s, Dialect::Pipe, "l = svg_outline(\"logo.svg\", layer=\"nope\")").unwrap_err();
    assert!(err.contains("mark") && err.contains("word"), "{err}");
}

#[test]
fn raw_polygons_with_holes_and_positional_args() {
    let mut s = scene();
    let obs = run(
        &mut s,
        "a = puff([(0,0),(2,0),(2,1),(0,1)], holes=[[(0.5,0.3),(1.5,0.3),(1.5,0.7),(0.5,0.7)]], depth=0.2)\n\
         b = round_extrude([(0,0),(1,0),(1,1),(0,1)], 0.3, 0.05, 4, top_only=true, at=(3,0,0))\n\
         c = pillow([[(0,0),(1,0),(1,1),(0,1)]], 0.4, 0.1, at=(5,0,0))",
    );
    for p in ["a", "b", "c"] {
        assert_solid(&obs, p);
    }
    assert_eq!(obs.parts["a"].genus, 1);
    let bb = s.get_part("b").unwrap().aabb();
    assert!(bb.min.z.abs() < 1e-9 && (bb.max.z - 0.3).abs() < 1e-6, "top_only sits on z=0: {bb:?}");
    // clockwise input is accepted too
    run(&mut s, "d = puff([(0,0),(0,1),(1,1),(1,0)])");
}

#[test]
fn bad_input_errors_are_clear() {
    let mut s = scene();
    let cases = [
        ("a = puff([(0,0),(1,0),(2,0)])", "no area"),
        ("w = text_outline(\"A\", font=\"t.ttf\")\na = puff(w, holes=[[(0,0),(1,0),(1,1)]])", "holes="),
        ("a = puff(3)", "expected an outline"),
        ("a = round_extrude([(0,0),(1,0),(1,1)], segs=0)", "segs"),
        ("w = text_outline(\"A\", font=\"t.ttf\")\nn = puff(w, parts=\"_x\")", "parts="),
        ("w = text_outline(\"A\", font=\"t.ttf\", height=1, size=1)", "not both"),
    ];
    for (src, want) in cases {
        let err = eval_script(&mut s, Dialect::Pipe, src).unwrap_err();
        assert!(err.contains(want), "{src}\n-> {err}");
    }
    assert!(sculta_lang::spec_topic("soft").unwrap().contains("puff("));
    assert!(sculta_lang::spec_topic("type").unwrap().contains("text_outline("));
}
