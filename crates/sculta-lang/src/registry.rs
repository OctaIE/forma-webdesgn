//! Extension registry: lets add-on crates contribute Sculta-Pipe functions and pipeline ops
//! without patching the built-in dispatch in `pipeline.rs`.
//!
//! The built-in names always win. A registered name is only consulted when the parser
//! reaches the "unknown function" / "unknown pipeline op" branch, so registering an
//! extension never changes how an existing script behaves.
//!
//! ```ignore
//! use sculta_lang::registry::{register, ExtOp, ExtKind};
//! register(ExtOp::call("puff", &["points", "holes", "depth"], "puff(points, holes=, depth=)", |cx, pos, kw| {
//!     /* build a mesh */
//! #   unimplemented!()
//! }));
//! ```

use crate::pipeline::Val;
use sculta_core::{PolyMesh, Scene};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

/// Where an extension can appear in a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtKind {
    /// `name(...)` as an expression (primitives, queries, scene commands).
    Call,
    /// `mesh | name(...)` as a pipeline op; receives the piped mesh.
    Pipe,
}

/// Mutable context handed to an extension.
pub struct ExtCtx<'a> {
    /// The scene being edited (inside the script's transaction: errors roll back everything).
    pub scene: &'a mut Scene,
    /// Op id to stamp on faces created by this call.
    pub op_id: u32,
    /// Human-readable error prefix, e.g. `line 3: puff()`.
    pub ctx: String,
    /// Part names the extension created or replaced through `scene.set_part`, so the parser can
    /// drop stale variables of the same name.
    pub touched_parts: Vec<String>,
}

/// Function signature for an extension. `input` is `Some(mesh)` for pipe ops.
pub type ExtFn = dyn Fn(&mut ExtCtx<'_>, Option<PolyMesh>, &[Val], &HashMap<String, Val>) -> Result<Val, String>
    + Send
    + Sync;

/// One registered extension.
#[derive(Clone)]
pub struct ExtOp {
    pub name: &'static str,
    pub kind: ExtKind,
    /// Accepted keyword arguments (checked before the call, with "did you mean" hints).
    pub kwargs: &'static [&'static str],
    /// Maximum positional arguments (not counting the piped mesh).
    pub max_positional: usize,
    /// One-line usage signature attached to errors.
    pub usage: &'static str,
    pub f: Arc<ExtFn>,
}

impl ExtOp {
    pub fn call(
        name: &'static str,
        kwargs: &'static [&'static str],
        max_positional: usize,
        usage: &'static str,
        f: impl Fn(&mut ExtCtx<'_>, &[Val], &HashMap<String, Val>) -> Result<Val, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            kind: ExtKind::Call,
            kwargs,
            max_positional,
            usage,
            f: Arc::new(move |cx, _input, pos, kw| f(cx, pos, kw)),
        }
    }

    pub fn pipe(
        name: &'static str,
        kwargs: &'static [&'static str],
        max_positional: usize,
        usage: &'static str,
        f: impl Fn(&mut ExtCtx<'_>, PolyMesh, &[Val], &HashMap<String, Val>) -> Result<PolyMesh, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            name,
            kind: ExtKind::Pipe,
            kwargs,
            max_positional,
            usage,
            f: Arc::new(move |cx, input, pos, kw| {
                let mesh = input.ok_or_else(|| format!("{}: expected a piped mesh", cx.ctx))?;
                f(cx, mesh, pos, kw).map(Val::Mesh)
            }),
        }
    }
}

#[derive(Default)]
struct Registry {
    calls: HashMap<&'static str, ExtOp>,
    pipes: HashMap<&'static str, ExtOp>,
    topics: Vec<(&'static str, &'static str)>,
}

fn registry() -> &'static RwLock<Registry> {
    static REG: OnceLock<RwLock<Registry>> = OnceLock::new();
    REG.get_or_init(|| RwLock::new(Registry::default()))
}

/// Register (or replace) an extension. Built-in names cannot be shadowed: they are rejected.
pub fn register(op: ExtOp) -> Result<(), String> {
    if crate::pipeline::is_builtin_op_name(op.name) {
        return Err(format!("extension '{}' would shadow a built-in Sculta-Pipe name", op.name));
    }
    let mut reg = registry().write().map_err(|_| "extension registry poisoned".to_string())?;
    match op.kind {
        ExtKind::Call => reg.calls.insert(op.name, op),
        ExtKind::Pipe => reg.pipes.insert(op.name, op),
    };
    Ok(())
}

/// Register a progressive spec topic served by `spec_topic(name)` (e.g. `sculta spec --topic soft`).
pub fn register_topic(name: &'static str, text: &'static str) {
    if let Ok(mut reg) = registry().write() {
        reg.topics.retain(|(n, _)| *n != name);
        reg.topics.push((name, text));
    }
}

pub(crate) fn lookup(name: &str, kind: ExtKind) -> Option<ExtOp> {
    let reg = registry().read().ok()?;
    match kind {
        ExtKind::Call => reg.calls.get(name).cloned(),
        ExtKind::Pipe => reg.pipes.get(name).cloned(),
    }
}

pub(crate) fn topic(name: &str) -> Option<&'static str> {
    let reg = registry().read().ok()?;
    reg.topics.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// Names of registered topics, for "valid topics" hints.
pub fn topic_names() -> Vec<&'static str> {
    registry().read().map(|r| r.topics.iter().map(|(n, _)| *n).collect()).unwrap_or_default()
}

/// Names of all registered extensions (calls and pipe ops), sorted.
pub fn names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = registry()
        .read()
        .map(|r| r.calls.keys().chain(r.pipes.keys()).copied().collect())
        .unwrap_or_default();
    out.sort_unstable();
    out.dedup();
    out
}

/// Usage line for a registered extension, if any.
pub fn usage(name: &str) -> Option<&'static str> {
    let reg = registry().read().ok()?;
    reg.calls.get(name).or_else(|| reg.pipes.get(name)).map(|op| op.usage)
}
