//! The extension registry lets add-on crates add Sculta-Pipe calls and pipe ops without
//! touching the built-in dispatch.

use sculta_lang::registry::{self, ExtOp};
use sculta_lang::{eval_script, Dialect, Value};

fn setup() {
    // Registration is global and idempotent (re-registering replaces).
    registry::register(ExtOp::call("test_slab", &["w", "h"], 2, "test_slab(w, h=0.1)", |cx, pos, kw| {
        let w = kw.get("w").or_else(|| pos.first()).ok_or("missing w")?.as_num(&cx.ctx)?;
        let h = kw.get("h").or_else(|| pos.get(1)).map(|v| v.as_num(&cx.ctx)).transpose()?.unwrap_or(0.1);
        Ok(Value::Mesh(sculta_core::primitives::make_box(w, w, h, cx.op_id)))
    }))
    .expect("register");
    registry::register(ExtOp::pipe("test_lift", &["dz"], 1, "test_lift(dz)", |cx, mut mesh, pos, kw| {
        let dz = kw.get("dz").or_else(|| pos.first()).ok_or("missing dz")?.as_num(&cx.ctx)?;
        mesh.translate(sculta_core::math::Vec3::new(0.0, 0.0, dz));
        Ok(mesh)
    }))
    .expect("register");
    registry::register_topic("testtopic", "test topic text");
}

#[test]
fn extension_call_and_pipe_work_with_placement_kwargs() {
    setup();
    let mut scene = sculta_core::Scene::new();
    eval_script(&mut scene, Dialect::Pipe, "a = test_slab(2, h=0.5, z0=1) | test_lift(0.25)").unwrap();
    let bb = scene.get_part("a").unwrap().aabb();
    assert!((bb.min.z - 1.25).abs() < 1e-9, "{bb:?}");
    assert!((bb.size().x - 2.0).abs() < 1e-9);
    // functional form of an extension pipe op
    eval_script(&mut scene, Dialect::Pipe, "b = test_lift(test_slab(1), dz=2)").unwrap();
    assert!((scene.get_part("b").unwrap().aabb().min.z - 1.95).abs() < 1e-9);
}

#[test]
fn extension_kwargs_are_validated_and_errors_roll_back() {
    setup();
    let mut scene = sculta_core::Scene::new();
    let err = eval_script(&mut scene, Dialect::Pipe, "a = test_slab(2, hh=1)").unwrap_err();
    assert!(err.contains("did you mean 'h'"), "{err}");
    let err = eval_script(&mut scene, Dialect::Pipe, "a = test_slab()").unwrap_err();
    assert!(err.contains("usage: test_slab(w, h=0.1)"), "{err}");
    assert!(scene.part_names().is_empty());
}

#[test]
fn builtins_cannot_be_shadowed_and_topics_resolve() {
    setup();
    assert!(registry::register(ExtOp::call("box", &[], 0, "box()", |_, _, _| Ok(Value::Bool(true)))).is_err());
    assert_eq!(sculta_lang::spec_topic("testtopic").unwrap(), "test topic text");
    let err = sculta_lang::spec_topic("nope").unwrap_err();
    assert!(err.contains("testtopic"), "{err}");
    let err = eval_script(&mut sculta_core::Scene::new(), Dialect::Pipe, "a = test_slb(1)").unwrap_err();
    assert!(err.contains("did you mean 'test_slab'"), "{err}");
}
