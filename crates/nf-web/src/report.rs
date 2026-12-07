//! Web budget report (book chapters 9.1 and 9.11): measure a glTF the way a phone experiences
//! it — download size, triangles and draw calls as drawn through the node graph, texture GPU
//! memory — and compare against named budgets. Like our NOTES files, it ends by saying what
//! it did not check.

use crate::gltf::{self, arr, Doc};
use crate::pack::PackLog;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// A budget for one screen of a page. Numbers are the book's proposed starting points
/// (chapter 9.1) for a mid-range phone; tune after real-device tests.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub name: &'static str,
    pub download_bytes: u64,
    pub triangles_desk: u64,
    pub triangles_phone: u64,
    pub draws_desk: u64,
    pub draws_phone: u64,
    pub gpu_tex_desk: u64,
    pub gpu_tex_phone: u64,
    pub transmission_max: u64,
    pub lights_max: u64,
}

const MB: u64 = 1_000_000;
const MIB: u64 = 1 << 20;

pub fn budget(name: &str) -> Option<Budget> {
    let hero = Budget {
        name: "hero",
        download_bytes: 2_500_000,
        triangles_desk: 300_000,
        triangles_phone: 150_000,
        draws_desk: 60,
        draws_phone: 40,
        gpu_tex_desk: 96 * MIB,
        gpu_tex_phone: 48 * MIB,
        transmission_max: 1,
        lights_max: 1,
    };
    match name {
        "hero" => Some(hero),
        "page" => Some(Budget { name: "page", download_bytes: 8 * MB, ..hero }),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct TextureInfo {
    pub name: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub gpu_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub file_bytes: usize,
    pub gzip_bytes: Option<usize>,
    pub brotli_bytes: Option<usize>,
    pub nodes: usize,
    pub meshes: usize,
    pub primitives: usize,
    pub materials: usize,
    pub draw_calls: u64,
    pub triangles_drawn: u64,
    pub triangles_stored: u64,
    pub vertices_stored: u64,
    pub transmission: u64,
    pub lights: u64,
    pub animations: usize,
    pub skins: usize,
    pub textures: Vec<TextureInfo>,
    pub gpu_tex_bytes: u64,
    pub geometry_bytes: BTreeMap<String, usize>,
    pub extensions: Vec<String>,
}

fn image_size(b: &[u8]) -> Option<(String, u32, u32)> {
    let be32 = |o: usize| b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]));
    let le32 = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("image/png".into(), be32(16)?, be32(20)?));
    }
    if b.starts_with(b"\xff\xd8") {
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xff {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if m == 0xd8 || m == 0x01 || (0xd0..=0xd7).contains(&m) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
            if (0xc0..=0xcf).contains(&m) && m != 0xc4 && m != 0xc8 && m != 0xcc {
                let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                return Some(("image/jpeg".into(), w, h));
            }
            i += 2 + len;
        }
        return None;
    }
    if b.len() > 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let chunk = &b[12..16];
        if chunk == b"VP8 " {
            let w = u16::from_le_bytes([b[26], b[27]]) as u32 & 0x3fff;
            let h = u16::from_le_bytes([b[28], b[29]]) as u32 & 0x3fff;
            return Some(("image/webp".into(), w, h));
        }
        if chunk == b"VP8L" {
            let v = le32(21)?;
            return Some(("image/webp".into(), (v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1));
        }
        if chunk == b"VP8X" {
            let w = (b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16) + 1;
            let h = (b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16) + 1;
            return Some(("image/webp".into(), w, h));
        }
    }
    if b.starts_with(b"\xabKTX 20\xbb\r\n\x1a\n") {
        return Some(("image/ktx2".into(), le32(20)?, le32(24)?));
    }
    None
}

/// Bytes of an external compressor (`gzip -9`, `brotli -q 9`), when installed.
pub fn external_compressed_size(data: &[u8], cmd: &str, args: &[&str]) -> Option<usize> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let input = data.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().ok()?;
    writer.join().ok()?.ok()?;
    out.status.success().then_some(out.stdout.len())
}

fn mesh_triangles(doc: &Doc, mesh: &Value) -> (u64, u64) {
    let accs = arr(&doc.json, "accessors");
    let count = |a: Option<u64>| a.and_then(|i| accs.get(i as usize)).and_then(|x| x.get("count")).and_then(Value::as_u64).unwrap_or(0);
    let mut tris = 0;
    let mut prims = 0;
    for p in mesh.get("primitives").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        prims += 1;
        let mode = p.get("mode").and_then(Value::as_u64).unwrap_or(4);
        let n = match p.get("indices").and_then(Value::as_u64) {
            Some(i) => count(Some(i)),
            None => count(p.pointer("/attributes/POSITION").and_then(Value::as_u64)),
        };
        tris += match mode {
            4 => n / 3,
            5 | 6 => n.saturating_sub(2),
            _ => 0,
        };
    }
    (tris, prims)
}

/// Measure a document. `file` is the encoded file (for compressed-size estimates).
pub fn stats(doc: &Doc, file: &[u8], base_dir: Option<&Path>, compress: bool) -> Stats {
    let j = &doc.json;
    let mut s = Stats { file_bytes: file.len(), ..Default::default() };
    if compress {
        s.gzip_bytes = external_compressed_size(file, "gzip", &["-9", "-c"]);
        s.brotli_bytes = external_compressed_size(file, "brotli", &["-c", "-q", "9"]);
    }
    let nodes = arr(j, "nodes");
    let meshes = arr(j, "meshes");
    s.nodes = nodes.len();
    s.meshes = meshes.len();
    s.materials = arr(j, "materials").len();
    s.animations = arr(j, "animations").len();
    s.skins = arr(j, "skins").len();
    s.extensions = arr(j, "extensionsUsed").iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
    let mesh_info: Vec<(u64, u64)> = meshes.iter().map(|m| mesh_triangles(doc, m)).collect();
    s.primitives = mesh_info.iter().map(|x| x.1 as usize).sum();
    s.triangles_stored = mesh_info.iter().map(|x| x.0).sum();
    let mut pos_seen = std::collections::BTreeSet::new();
    for m in meshes {
        for p in m.get("primitives").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(a) = p.pointer("/attributes/POSITION").and_then(Value::as_u64) {
                if pos_seen.insert(a) {
                    s.vertices_stored += arr(j, "accessors").get(a as usize).and_then(|x| x.get("count")).and_then(Value::as_u64).unwrap_or(0);
                }
            }
        }
    }
    let worlds = gltf::node_world_matrices(j);
    for (ni, n) in nodes.iter().enumerate() {
        if worlds[ni].is_none() {
            continue; // not in any scene: never drawn
        }
        if let Some(mi) = n.get("mesh").and_then(Value::as_u64) {
            let (t, p) = mesh_info.get(mi as usize).copied().unwrap_or((0, 0));
            let instances = n
                .pointer("/extensions/EXT_mesh_gpu_instancing/attributes")
                .and_then(Value::as_object)
                .and_then(|o| o.values().next())
                .and_then(Value::as_u64)
                .and_then(|a| arr(j, "accessors").get(a as usize))
                .and_then(|a| a.get("count"))
                .and_then(Value::as_u64)
                .unwrap_or(1);
            s.draw_calls += p;
            s.triangles_drawn += t * instances;
        }
    }
    s.transmission = arr(j, "materials")
        .iter()
        .filter(|m| m.pointer("/extensions/KHR_materials_transmission/transmissionFactor").and_then(Value::as_f64).unwrap_or(0.0) > 0.0)
        .count() as u64;
    s.lights = j.pointer("/extensions/KHR_lights_punctual/lights").and_then(Value::as_array).map(|a| a.len() as u64).unwrap_or(0);
    for (i, im) in arr(j, "images").iter().enumerate() {
        let name = im.get("name").and_then(Value::as_str).or_else(|| im.get("uri").and_then(Value::as_str)).unwrap_or("").to_string();
        let bytes: Option<Vec<u8>> = if let Some(v) = im.get("bufferView").and_then(Value::as_u64) {
            doc.view_bytes(v as usize).ok().map(|c| c.into_owned())
        } else if let (Some(uri), Some(dir)) = (im.get("uri").and_then(Value::as_str), base_dir) {
            if uri.starts_with("data:") { None } else { std::fs::read(dir.join(uri)).ok() }
        } else {
            None
        };
        let mut t = TextureInfo { name: if name.is_empty() { format!("image{i}") } else { name }, ..Default::default() };
        if let Some(b) = bytes {
            t.bytes = b.len();
            if let Some((mime, w, h)) = image_size(&b) {
                let bpp: u64 = if mime == "image/ktx2" { 1 } else { 4 };
                t.mime = mime;
                t.width = w;
                t.height = h;
                t.gpu_bytes = w as u64 * h as u64 * bpp * 4 / 3; // + mipmaps
            }
        }
        if t.mime.is_empty() {
            t.mime = im.get("mimeType").and_then(Value::as_str).unwrap_or("?").to_string();
        }
        s.gpu_tex_bytes += t.gpu_bytes;
        s.textures.push(t);
    }
    s.geometry_bytes = crate::pack::attribute_bytes(doc);
    s
}

pub fn fmt_bytes(b: u64) -> String {
    if b >= MB {
        format!("{:.2} MB", b as f64 / MB as f64)
    } else if b >= 1000 {
        format!("{:.1} KB", b as f64 / 1000.0)
    } else {
        format!("{b} B")
    }
}

fn fmt_int(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn verdict(v: u64, limit: u64) -> &'static str {
    if v <= limit { "OK" } else { "OVER" }
}

/// The download a browser would actually make: brotli if measured, else gzip, else raw.
pub fn transfer_bytes(s: &Stats) -> u64 {
    s.brotli_bytes.or(s.gzip_bytes).unwrap_or(s.file_bytes) as u64
}

/// Human report. `before` is the input when this report follows a pack.
pub fn render_text(name: &str, before: Option<&Stats>, after: &Stats, b: Option<&Budget>, log: Option<&PackLog>) -> String {
    let mut o = String::new();
    let pct = |a: u64, b: u64| if a == 0 { String::new() } else { format!(" ({:+.0}%)", (b as f64 / a as f64 - 1.0) * 100.0) };
    let size_line = |s: &Stats| {
        let mut x = fmt_bytes(s.file_bytes as u64);
        if let Some(g) = s.gzip_bytes {
            x += &format!(", gzip {}", fmt_bytes(g as u64));
        }
        if let Some(br) = s.brotli_bytes {
            x += &format!(", brotli {}", fmt_bytes(br as u64));
        }
        x
    };
    o += &format!("{name}\n");
    match before {
        Some(bf) => {
            o += &format!(
                "  file         {} -> {}{}\n",
                size_line(bf),
                size_line(after),
                pct(transfer_bytes(bf), transfer_bytes(after))
            );
        }
        None => o += &format!("  file         {}\n", size_line(after)),
    }
    if let Some(b) = b {
        let t = transfer_bytes(after);
        o += &format!("  download     {} vs {} budget {}  {}\n", fmt_bytes(t), b.name, fmt_bytes(b.download_bytes), verdict(t, b.download_bytes));
    }
    let geo: Vec<String> = after.geometry_bytes.iter().map(|(k, v)| format!("{} {}", k.to_lowercase(), fmt_bytes(*v as u64))).collect();
    if !geo.is_empty() {
        o += &format!("  geometry     {} (uncompressed)\n", geo.join(", "));
    }
    let tri = |s: &Stats| fmt_int(s.triangles_drawn);
    match (before, b) {
        (Some(bf), Some(b)) if bf.triangles_drawn != after.triangles_drawn => {
            o += &format!(
                "  triangles    {} -> {} drawn   desk {} {} | phone {} {}\n",
                tri(bf),
                tri(after),
                fmt_int(b.triangles_desk),
                verdict(after.triangles_drawn, b.triangles_desk),
                fmt_int(b.triangles_phone),
                verdict(after.triangles_drawn, b.triangles_phone)
            )
        }
        (_, Some(b)) => {
            o += &format!(
                "  triangles    {} drawn   desk {} {} | phone {} {}\n",
                tri(after),
                fmt_int(b.triangles_desk),
                verdict(after.triangles_drawn, b.triangles_desk),
                fmt_int(b.triangles_phone),
                verdict(after.triangles_drawn, b.triangles_phone)
            )
        }
        _ => o += &format!("  triangles    {} drawn\n", tri(after)),
    }
    match b {
        Some(b) => {
            o += &format!(
                "  draw calls   {}   desk {} {} | phone {} {}\n",
                after.draw_calls,
                b.draws_desk,
                verdict(after.draw_calls, b.draws_desk),
                b.draws_phone,
                verdict(after.draw_calls, b.draws_phone)
            )
        }
        None => o += &format!("  draw calls   {}\n", after.draw_calls),
    }
    let ratio = |s: &Stats| if s.triangles_stored == 0 { 0.0 } else { s.vertices_stored as f64 / s.triangles_stored as f64 };
    let r = ratio(after);
    let rv = if r <= 0.8 { "OK" } else { "HIGH: seams, hard edges or many small pieces are splitting vertices" };
    match before {
        Some(bf) => {
            o += &format!(
                "  vertices     {} -> {}   vertex/triangle {:.2} -> {:.2} {}\n",
                fmt_int(bf.vertices_stored),
                fmt_int(after.vertices_stored),
                ratio(bf),
                r,
                rv
            )
        }
        None => o += &format!("  vertices     {}   vertex/triangle {:.2} {}\n", fmt_int(after.vertices_stored), r, rv),
    }
    if !after.textures.is_empty() {
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for t in &after.textures {
            *kinds.entry(format!("{} {}x{}", t.mime.trim_start_matches("image/"), t.width, t.height)).or_default() += 1;
        }
        let k: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} x {k}")).collect();
        let dl: usize = after.textures.iter().map(|t| t.bytes).sum();
        let gpu = match b {
            Some(b) => format!(
                "GPU {} (desk {} {} | phone {} {})",
                fmt_bytes(after.gpu_tex_bytes),
                fmt_bytes(b.gpu_tex_desk),
                verdict(after.gpu_tex_bytes, b.gpu_tex_desk),
                fmt_bytes(b.gpu_tex_phone),
                verdict(after.gpu_tex_bytes, b.gpu_tex_phone)
            ),
            None => format!("GPU {}", fmt_bytes(after.gpu_tex_bytes)),
        };
        o += &format!("  textures     {}; {} download; {gpu}\n", k.join(", "), fmt_bytes(dl as u64));
        if after.textures.iter().any(|t| t.mime != "image/ktx2" && t.width >= 2048) {
            o += "               large WebP/PNG/JPEG textures decode to full size on the GPU; KTX2 (UASTC) keeps them compressed\n";
        }
    }
    let shader = match b {
        Some(b) => format!(
            "transmission x{} {} | lights x{} {}",
            after.transmission,
            verdict(after.transmission, b.transmission_max),
            after.lights,
            verdict(after.lights, b.lights_max)
        ),
        None => format!("transmission x{} | lights x{}", after.transmission, after.lights),
    };
    o += &format!("  shader       {shader}\n");
    if let Some(l) = log {
        if l.worst_position_error.0 > 0.0 {
            o += &format!(
                "  precision    worst position error {:.3} mm in world units (mesh '{}'); normals 8-bit (~0.5 deg)\n",
                l.worst_position_error.0 * 1000.0,
                l.worst_position_error.1
            );
        }
        o += &format!(
            "  packed       {} meshes; {} degenerate triangles removed; {} dequantization child nodes added (named <node>_mesh)\n",
            l.meshes_packed, l.degenerate_removed, l.child_nodes_added
        );
        for (m, why) in &l.meshes_kept {
            o += &format!("  kept         mesh '{m}': {why}\n");
        }
        for n in &l.notes {
            o += &format!("  note         {n}\n");
        }
    }
    if !after.extensions.is_empty() {
        o += &format!("  extensions   {}\n", after.extensions.join(", "));
        if after.extensions.iter().any(|e| e == "EXT_meshopt_compression") {
            o += "               page loader needs the meshopt decoder (drei useGLTF has it; plain GLTFLoader: setMeshoptDecoder)\n";
        }
    }
    o += "  not checked  real phones, Safari, frame rate, and whether the picture changed (screenshot the page before/after)\n";
    o
}

/// Machine-readable report (written next to the files).
pub fn to_json(before: Option<&Stats>, after: &Stats, b: Option<&Budget>, log: Option<&PackLog>) -> Value {
    let st = |s: &Stats| {
        json!({
            "file_bytes": s.file_bytes,
            "gzip_bytes": s.gzip_bytes,
            "brotli_bytes": s.brotli_bytes,
            "nodes": s.nodes,
            "meshes": s.meshes,
            "primitives": s.primitives,
            "materials": s.materials,
            "draw_calls": s.draw_calls,
            "triangles_drawn": s.triangles_drawn,
            "triangles_stored": s.triangles_stored,
            "vertices_stored": s.vertices_stored,
            "transmission": s.transmission,
            "lights": s.lights,
            "animations": s.animations,
            "skins": s.skins,
            "gpu_texture_bytes": s.gpu_tex_bytes,
            "textures": s.textures.iter().map(|t| json!({"name": t.name, "mime": t.mime, "width": t.width, "height": t.height, "bytes": t.bytes, "gpu_bytes": t.gpu_bytes})).collect::<Vec<_>>(),
            "geometry_bytes": s.geometry_bytes,
            "extensions": s.extensions,
        })
    };
    let mut out = json!({ "after": st(after) });
    if let Some(bf) = before {
        out["before"] = st(bf);
    }
    if let Some(b) = b {
        let t = transfer_bytes(after);
        out["budget"] = json!({
            "name": b.name,
            "download": { "value": t, "limit": b.download_bytes, "ok": t <= b.download_bytes },
            "triangles_desk": { "value": after.triangles_drawn, "limit": b.triangles_desk, "ok": after.triangles_drawn <= b.triangles_desk },
            "triangles_phone": { "value": after.triangles_drawn, "limit": b.triangles_phone, "ok": after.triangles_drawn <= b.triangles_phone },
            "draws_desk": { "value": after.draw_calls, "limit": b.draws_desk, "ok": after.draw_calls <= b.draws_desk },
            "draws_phone": { "value": after.draw_calls, "limit": b.draws_phone, "ok": after.draw_calls <= b.draws_phone },
            "gpu_textures_desk": { "value": after.gpu_tex_bytes, "limit": b.gpu_tex_desk, "ok": after.gpu_tex_bytes <= b.gpu_tex_desk },
            "gpu_textures_phone": { "value": after.gpu_tex_bytes, "limit": b.gpu_tex_phone, "ok": after.gpu_tex_bytes <= b.gpu_tex_phone },
            "transmission": { "value": after.transmission, "limit": b.transmission_max, "ok": after.transmission <= b.transmission_max },
            "lights": { "value": after.lights, "limit": b.lights_max, "ok": after.lights <= b.lights_max },
        });
    }
    if let Some(l) = log {
        out["pack"] = json!({
            "meshes_packed": l.meshes_packed,
            "meshes_kept": l.meshes_kept.iter().map(|(m, w)| json!({"mesh": m, "why": w})).collect::<Vec<_>>(),
            "vertices_before": l.vertices_before,
            "vertices_after": l.vertices_after,
            "triangles_before": l.triangles_before,
            "triangles_after": l.triangles_after,
            "degenerate_removed": l.degenerate_removed,
            "worst_position_error_m": l.worst_position_error.0,
            "worst_position_error_mesh": l.worst_position_error.1,
            "child_nodes_added": l.child_nodes_added,
            "notes": l.notes,
        });
    }
    out["not_checked"] = json!(["real phones", "Safari", "frame rate", "picture match against the original"]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&1024u32.to_be_bytes());
        png.extend_from_slice(&512u32.to_be_bytes());
        assert_eq!(image_size(&png), Some(("image/png".into(), 1024, 512)));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X".to_vec();
        webp.extend_from_slice(&[0u8; 8]);
        webp.extend_from_slice(&[0xff, 0x07, 0x00, 0xff, 0x03, 0x00]); // 2048 x 1024
        webp.extend_from_slice(&[0u8; 4]);
        assert_eq!(image_size(&webp), Some(("image/webp".into(), 2048, 1024)));
    }

    #[test]
    fn int_formatting() {
        assert_eq!(fmt_int(1234567), "1,234,567");
        assert_eq!(fmt_int(12), "12");
    }
}
