//! # nf-type — Sculta NF type and logos
//!
//! Real fonts and SVG logos as clean 2D regions, ready for `nf-soft` (puff, round_extrude)
//! or plain extrusion. Pure Rust, no dependencies, WebAssembly-safe.
//!
//! ```text
//! font bytes ──Font::parse──► Font ──layout()──► TextLayout (one Shape per glyph, kerned)
//! svg text  ──parse_svg────► SvgDoc (one Shape per painted element, colours, strokes)
//! Shape ──region::resolve──► Vec<Region> (simple outer + holes, nonzero/even-odd applied)
//! ```

pub mod cff;
pub mod font;
pub mod layout;
pub mod outline;
mod reader;
pub mod region;
pub mod svg;
pub mod woff;

pub use font::{Axis, Font, NamedInstance, PairAdjust};
pub use layout::{layout, Align, Case, LineInfo, PlacedGlyph, Size, TextLayout, TextStyle};
pub use outline::{flatten, signed_area, FillRule, Seg, Shape, P2};
pub use region::{evenodd_loss, resolve, resolve_rule, Region};
pub use svg::{parse_path, parse_svg, SvgDoc, SvgShape};

/// Human-readable embedding permission from OS/2 `fsType`.
pub fn embedding_note(fs_type: u16) -> &'static str {
    if fs_type & 0x0002 != 0 && fs_type & 0x000C == 0 {
        "restricted: the font's licence forbids embedding; check before shipping 3D made from it"
    } else if fs_type & 0x0004 != 0 {
        "preview & print embedding only"
    } else if fs_type & 0x0008 != 0 {
        "editable embedding"
    } else {
        "installable (no embedding restriction)"
    }
}
