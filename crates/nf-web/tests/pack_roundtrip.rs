//! Pack a Sculta-made scene and check the packed file still describes the same world-space
//! geometry (area, signed volume, bounds), using nf-web's own decoder.

use sculta_core::math::Vec3;
use sculta_core::primitives::{make_box, make_sphere, make_torus};
use sculta_core::Scene;
use nf_web::gltf::{arr, node_world_matrices, transform_point};
use nf_web::{pack, Doc, PackOptions, PositionMode};
use serde_json::Value;

struct Geo {
    tris: usize,
    area: f64,
    vol: f64,
    min: [f64; 3],
    max: [f64; 3],
}

fn world_geometry(doc: &Doc) -> Geo {
    let mut g = Geo { tris: 0, area: 0.0, vol: 0.0, min: [f64::INFINITY; 3], max: [f64::NEG_INFINITY; 3] };
    let worlds = node_world_matrices(&doc.json);
    for (ni, n) in arr(&doc.json, "nodes").iter().enumerate() {
        let (Some(mi), Some(w)) = (n.get("mesh").and_then(Value::as_u64), worlds[ni]) else { continue };
        let mesh = &arr(&doc.json, "meshes")[mi as usize];
        for p in mesh["primitives"].as_array().expect("test data") {
            let (pos, _) = doc.read_accessor_f64(p["attributes"]["POSITION"].as_u64().expect("test data") as usize).expect("test data");
            let idx = doc.read_indices(p["indices"].as_u64().expect("test data") as usize).expect("test data");
            let pts: Vec<[f64; 3]> = pos.chunks(3).map(|c| transform_point(&w, [c[0], c[1], c[2]])).collect();
            for p in &pts {
                for (k, v) in p.iter().enumerate() {
                    g.min[k] = g.min[k].min(*v);
                    g.max[k] = g.max[k].max(*v);
                }
            }
            for t in idx.chunks(3) {
                let (a, b, c) = (pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]);
                let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let cr = [ab[1] * ac[2] - ab[2] * ac[1], ab[2] * ac[0] - ab[0] * ac[2], ab[0] * ac[1] - ab[1] * ac[0]];
                g.area += (cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt() / 2.0;
                let bc = [b[1] * c[2] - b[2] * c[1], b[2] * c[0] - b[0] * c[2], b[0] * c[1] - b[1] * c[0]];
                g.vol += (a[0] * bc[0] + a[1] * bc[1] + a[2] * bc[2]) / 6.0;
                g.tris += 1;
            }
        }
    }
    g
}

fn scene_glb() -> Vec<u8> {
    let mut s = Scene::new();
    let mut ball = make_sphere(0.8, 48, 24, 1);
    ball.translate(Vec3::new(3.0, 1.0, 0.5));
    s.set_part("ball", ball).expect("test data");
    s.set_part("slab", make_box(4.0, 2.0, 0.3, 2)).expect("test data");
    let mut ring = make_torus(1.0, 0.25, 48, 16, 3);
    ring.translate(Vec3::new(-2.0, 0.0, 1.0));
    s.set_part("ring", ring).expect("test data");
    s.export_scene_glb_bytes(true).expect("test data")
}

#[test]
fn packed_scene_matches_original_geometry() {
    let glb = scene_glb();
    let orig = Doc::from_bytes(&glb, None).expect("test data");
    let before = world_geometry(&orig);
    for opts in [
        PackOptions::default(),
        PackOptions { positions: PositionMode::Float, ..Default::default() },
        PackOptions { meshopt: false, ..Default::default() },
        PackOptions { quantize: false, ..Default::default() },
    ] {
        let (packed, log) = pack(&orig, &opts).expect("test data");
        let bytes = packed.to_glb().expect("test data");
        let re = Doc::from_bytes(&bytes, None).expect("test data");
        let after = world_geometry(&re);
        assert_eq!(after.tris, before.tris, "{opts:?}");
        assert!((after.area - before.area).abs() / before.area < 2e-3, "area {} vs {} ({opts:?})", after.area, before.area);
        assert!((after.vol - before.vol).abs() / before.vol.abs() < 2e-3, "vol {} vs {} ({opts:?})", after.vol, before.vol);
        for k in 0..3 {
            assert!((after.min[k] - before.min[k]).abs() < 1e-3 && (after.max[k] - before.max[k]).abs() < 1e-3);
        }
        assert!(bytes.len() < glb.len(), "{} !< {} ({opts:?})", bytes.len(), glb.len());
        if opts.quantize && opts.positions == PositionMode::Quantized {
            assert_eq!(log.child_nodes_added, 3);
            assert!(log.worst_position_error.0 <= opts.position_tolerance + 1e-12);
            // node names survive on the original nodes
            let names: Vec<&str> = arr(&re.json, "nodes").iter().filter_map(|n| n.get("name").and_then(Value::as_str)).collect();
            for n in ["ball", "slab", "ring", "ball_mesh"] {
                assert!(names.contains(&n), "{names:?}");
            }
        }
        let used: Vec<&str> = arr(&re.json, "extensionsUsed").iter().filter_map(Value::as_str).collect();
        assert_eq!(used.contains(&"EXT_meshopt_compression"), opts.meshopt);
    }
}

#[test]
fn packing_is_deterministic_and_idempotent_on_geometry() {
    let glb = scene_glb();
    let a = nf_web::pack_glb(&glb, &PackOptions::default()).expect("test data").0;
    let b = nf_web::pack_glb(&glb, &PackOptions::default()).expect("test data").0;
    assert_eq!(a, b, "same input, same bytes");
    // packing an already-packed file decodes meshopt input and still works
    let again = nf_web::pack_glb(&a, &PackOptions::default()).expect("test data").0;
    let g1 = world_geometry(&Doc::from_bytes(&a, None).expect("test data"));
    let g2 = world_geometry(&Doc::from_bytes(&again, None).expect("test data"));
    assert_eq!(g1.tris, g2.tris);
    assert!((g1.area - g2.area).abs() / g1.area < 2e-3);
}
