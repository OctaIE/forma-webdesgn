//! nf-web: small, fast web files (Sculta NF, book chapter 9).
//!
//! - [`pack`]: quantize (`KHR_mesh_quantization`), weld, reorder and meshopt-compress
//!   (`EXT_meshopt_compression`) any glTF/GLB — Sculta's own exports and Blender's alike.
//! - [`report`]: measure download size, triangles, draw calls and texture GPU memory
//!   against named budgets, and say what was not checked.
//! - [`meshopt`]: pure-Rust meshoptimizer codecs (no C++ toolchain, WebAssembly-friendly).

pub mod gltf;
pub mod meshopt;
pub mod optimize;
pub mod pack;
pub mod report;

pub use gltf::Doc;
pub use pack::{pack, PackLog, PackOptions, PositionMode};
pub use report::{budget, render_text, stats, Budget, Stats};

/// Pack GLB bytes with options; returns the new GLB bytes and the log.
pub fn pack_glb(bytes: &[u8], opts: &PackOptions) -> Result<(Vec<u8>, PackLog), String> {
    let doc = Doc::from_bytes(bytes, None)?;
    let (out, log) = pack::pack(&doc, opts)?;
    Ok((out.to_glb()?, log))
}
