//! Puffy letters from a real font, one part per glyph, shared inflation scale.
//!
//! `cargo run --release -p nf-soft --example puff_text -- FONT "pips" OUT_PREFIX [axis=value ...]`
//! writes OUT_PREFIX.glb and OUT_PREFIX.png (front / right / top / iso preview).

use sculta_core::mesh::PolyMesh;
use nf_soft::{puff_fields, puff_from_fields, round_extrude, PuffOptions, Region2, RoundOptions};
use nf_type::{layout, resolve, Font, Size, TextStyle};
use std::time::Instant;

fn regions_of(l: &nf_type::TextLayout, ch: char) -> Vec<Region2> {
    l.glyphs.iter().filter(|g| g.ch == ch).take(1).flat_map(|g| resolve(&g.shape, 1e-8)).map(|r| Region2 { outer: r.outer, holes: r.holes }).collect()
}

fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        return Err("usage: puff_text FONT TEXT OUT_PREFIX [axis=value ...] [profile=soft] [depth=0.46] [edge=0.1]".into());
    }
    let mut font = Font::parse(std::fs::read(&a[0]).map_err(|e| e.to_string())?, 0)?;
    let mut vars = Vec::new();
    let mut mode = "puff".to_string();
    let mut ropts = RoundOptions { depth: 0.45, r: 0.06, ..Default::default() };
    let mut opts = PuffOptions { profile: nf_soft::Profile::Soft, depth: Some(0.46), edge: Some(0.10), ..Default::default() };
    for kv in &a[3..] {
        let (k, v) = kv.split_once('=').ok_or("expected key=value")?;
        match k {
            "mode" => mode = v.to_string(),
            "r" => ropts.r = v.parse().map_err(|_| "bad r")?,
            "rdepth" => ropts.depth = v.parse().map_err(|_| "bad rdepth")?,
            "edge_profile" => ropts.profile = nf_soft::EdgeProfile::parse(v)?,
            "top_only" => ropts.top_only = v == "true",
            "profile" => opts.profile = nf_soft::Profile::parse(v)?,
            "depth" => opts.depth = Some(v.parse().map_err(|_| "bad depth")?),
            "edge" => opts.edge = Some(v.parse().map_err(|_| "bad edge")?),
            "res" => opts.res = Some(v.parse().map_err(|_| "bad res")?),
            "smooth" => opts.smooth = v.parse().map_err(|_| "bad smooth")?,
            _ => vars.push((k.to_string(), v.parse::<f64>().map_err(|_| "bad axis value")?)),
        }
    }
    font.set_variations(&vars)?;
    let t0 = Instant::now();
    let l = layout(&font, &a[1], &TextStyle { size: Size::CapHeight(2.32), tracking: -0.02, tolerance: 0.002, ..Default::default() })?;
    let mut prepared = Vec::new();
    for g in &l.glyphs {
        let regions: Vec<Region2> = resolve(&g.shape, 1e-8).into_iter().map(|r| Region2 { outer: r.outer, holes: r.holes }).collect();
        let res = opts.res.unwrap_or(0.03);
        let (fields, res) = puff_fields(&regions, &PuffOptions { res: Some(res), ..opts.clone() })?;
        prepared.push((g.ch, fields, res));
    }
    let t_mesh = t0.elapsed();
    let u_ref = prepared.iter().flat_map(|p| p.1.iter().flat_map(|f| f.u.iter().copied())).fold(0.0f64, f64::max);
    let mut all = PolyMesh::new();
    all.smooth_angle_deg = Some(75.0);
    let mut tris = 0;
    for (ch, fields, res) in &prepared {
        let (m, rep) = if mode == "round" {
            round_extrude(&regions_of(&l, *ch), &ropts, 1)?
        } else {
            puff_from_fields(fields, *res, &PuffOptions { u_ref: Some(u_ref), ..opts.clone() }, 1)?
        };
        let inv = sculta_core::invariants::MeshInvariants::compute(&m);
        println!("{ch}: {}  min angle {:.1}°", inv.summary_line(&ch.to_string()), rep.min_angle_deg);
        tris += m.faces.len();
        let off = all.verts.len();
        all.verts.extend(m.verts.iter().copied());
        for f in &m.faces {
            let mut f2 = f.clone();
            for v in f2.verts.iter_mut() {
                *v += off;
            }
            all.faces.push(f2);
        }
    }
    all.rotate_deg(90.0, 0.0, 0.0);
    println!("{} glyphs, {tris} triangles, meshing+fields {:?}, total {:?}", prepared.len(), t_mesh, t0.elapsed());
    sculta_core::export::write_glb(&all, std::path::Path::new(&format!("{}.glb", a[2])), true)?;
    sculta_core::render::render_quad_png(&all, std::path::Path::new(&format!("{}.png", a[2])), 900)?;
    sculta_core::render::render_view_png(&all, std::path::Path::new(&format!("{}.iso.png", a[2])), 1100, "iso")?;
    Ok(())
}
