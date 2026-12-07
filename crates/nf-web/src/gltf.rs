//! Minimal glTF 2.0 container handling: read `.glb` / `.gltf`, decode accessors (including
//! sparse and `EXT_meshopt_compression` views), and write `.glb`.
//!
//! The JSON is kept as a `serde_json::Value` so that every extension and extra we don't
//! understand survives a round trip untouched.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;

pub const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;

pub const BYTE: u64 = 5120;
pub const UNSIGNED_BYTE: u64 = 5121;
pub const SHORT: u64 = 5122;
pub const UNSIGNED_SHORT: u64 = 5123;
pub const UNSIGNED_INT: u64 = 5125;
pub const FLOAT: u64 = 5126;

pub const ARRAY_BUFFER: u64 = 34962;
pub const ELEMENT_ARRAY_BUFFER: u64 = 34963;

/// A loaded glTF document: JSON plus the bytes of every buffer.
#[derive(Debug, Clone)]
pub struct Doc {
    pub json: Value,
    pub buffers: Vec<Vec<u8>>,
}

pub fn component_size(ct: u64) -> Result<usize, String> {
    Ok(match ct {
        BYTE | UNSIGNED_BYTE => 1,
        SHORT | UNSIGNED_SHORT => 2,
        UNSIGNED_INT | FLOAT => 4,
        other => return Err(format!("unknown accessor componentType {other}")),
    })
}

pub fn type_components(ty: &str) -> Result<usize, String> {
    Ok(match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" | "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        other => return Err(format!("unknown accessor type {other}")),
    })
}

fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated GLB".to_string())
}

impl Doc {
    /// Parse a `.glb` (binary) or `.gltf` (JSON) document. External buffer URIs are resolved
    /// relative to `base_dir` when given; data URIs are not supported (rare in our pipeline).
    pub fn from_bytes(bytes: &[u8], base_dir: Option<&Path>) -> Result<Self, String> {
        if bytes.len() >= 12 && u32_at(bytes, 0)? == GLB_MAGIC {
            let total = u32_at(bytes, 8)? as usize;
            if total > bytes.len() {
                return Err(format!("GLB header says {total} bytes, file has {}", bytes.len()));
            }
            let mut off = 12;
            let mut json: Option<Value> = None;
            let mut bin: Option<Vec<u8>> = None;
            while off + 8 <= total {
                let len = u32_at(bytes, off)? as usize;
                let kind = u32_at(bytes, off + 4)?;
                let data = bytes
                    .get(off + 8..off + 8 + len)
                    .ok_or_else(|| "truncated GLB chunk".to_string())?;
                match kind {
                    CHUNK_JSON => {
                        json = Some(serde_json::from_slice(data).map_err(|e| format!("GLB JSON: {e}"))?)
                    }
                    CHUNK_BIN if bin.is_none() => bin = Some(data.to_vec()),
                    _ => {}
                }
                off += 8 + len;
            }
            let json = json.ok_or("GLB has no JSON chunk")?;
            Self::with_buffers(json, bin, base_dir)
        } else {
            let json: Value = serde_json::from_slice(bytes).map_err(|e| format!("glTF JSON: {e}"))?;
            Self::with_buffers(json, None, base_dir)
        }
    }

    fn with_buffers(json: Value, glb_bin: Option<Vec<u8>>, base_dir: Option<&Path>) -> Result<Self, String> {
        let mut buffers = Vec::new();
        let mut glb_bin = glb_bin;
        for (i, b) in arr(&json, "buffers").iter().enumerate() {
            let len = b.get("byteLength").and_then(Value::as_u64).unwrap_or(0) as usize;
            if let Some(uri) = b.get("uri").and_then(Value::as_str) {
                if uri.starts_with("data:") {
                    return Err(format!("buffer {i}: data URIs are not supported; convert to .glb first"));
                }
                let dir = base_dir.ok_or_else(|| format!("buffer {i} refers to external file '{uri}'"))?;
                let data = std::fs::read(dir.join(uri)).map_err(|e| format!("buffer {i} ('{uri}'): {e}"))?;
                buffers.push(data);
            } else if i == 0 && glb_bin.is_some() {
                buffers.push(glb_bin.take().unwrap_or_default());
            } else {
                // e.g. the EXT_meshopt_compression fallback buffer: declared but never stored.
                buffers.push(vec![0u8; 0]);
                let _ = len;
            }
        }
        Ok(Self { json, buffers })
    }

    pub fn read_path(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_bytes(&bytes, path.parent())
    }

    /// Bytes of a buffer view, decoding `EXT_meshopt_compression` when present.
    pub fn view_bytes(&self, view_index: usize) -> Result<std::borrow::Cow<'_, [u8]>, String> {
        let views = arr(&self.json, "bufferViews");
        let v = views.get(view_index).ok_or_else(|| format!("bufferView {view_index} out of range"))?;
        if let Some(ext) = v.pointer("/extensions/EXT_meshopt_compression") {
            let buf = ext.get("buffer").and_then(Value::as_u64).unwrap_or(0) as usize;
            let off = ext.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let len = ext.get("byteLength").and_then(Value::as_u64).unwrap_or(0) as usize;
            let stride = ext.get("byteStride").and_then(Value::as_u64).unwrap_or(0) as usize;
            let count = ext.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mode = ext.get("mode").and_then(Value::as_str).unwrap_or("ATTRIBUTES");
            let filter = ext.get("filter").and_then(Value::as_str).unwrap_or("NONE");
            let src = self
                .buffers
                .get(buf)
                .and_then(|b| b.get(off..off + len))
                .ok_or_else(|| format!("bufferView {view_index}: meshopt data out of range"))?;
            let out = crate::meshopt::decode_gltf_buffer(src, count, stride, mode, filter)
                .map_err(|e| format!("bufferView {view_index}: {e}"))?;
            return Ok(std::borrow::Cow::Owned(out));
        }
        let buf = v.get("buffer").and_then(Value::as_u64).unwrap_or(0) as usize;
        let off = v.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let len = v.get("byteLength").and_then(Value::as_u64).unwrap_or(0) as usize;
        self.buffers
            .get(buf)
            .and_then(|b| b.get(off..off + len))
            .map(std::borrow::Cow::Borrowed)
            .ok_or_else(|| format!("bufferView {view_index} out of range of buffer {buf}"))
    }

    /// Decode an accessor to `f64` values (normalized integers mapped per the glTF spec).
    /// Returns `(values, components)`.
    pub fn read_accessor_f64(&self, index: usize) -> Result<(Vec<f64>, usize), String> {
        let acc = arr(&self.json, "accessors")
            .get(index)
            .ok_or_else(|| format!("accessor {index} out of range"))?
            .clone();
        let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
        let ct = acc.get("componentType").and_then(Value::as_u64).unwrap_or(FLOAT);
        let ty = acc.get("type").and_then(Value::as_str).unwrap_or("SCALAR");
        let normalized = acc.get("normalized").and_then(Value::as_bool).unwrap_or(false);
        let nc = type_components(ty)?;
        let cs = component_size(ct)?;
        let mut out = vec![0.0f64; count * nc];
        if let Some(view) = acc.get("bufferView").and_then(Value::as_u64) {
            let view = view as usize;
            let bytes = self.view_bytes(view)?;
            let stride = arr(&self.json, "bufferViews")[view]
                .get("byteStride")
                .and_then(Value::as_u64)
                .map(|s| s as usize)
                .unwrap_or(0);
            let elem = element_size(ct, ty)?;
            let stride = if stride == 0 { elem } else { stride };
            let base = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
            for i in 0..count {
                for c in 0..nc {
                    let o = base + i * stride + matrix_component_offset(ty, ct, c);
                    let s = bytes
                        .get(o..o + cs)
                        .ok_or_else(|| format!("accessor {index}: data out of range"))?;
                    out[i * nc + c] = decode_component(s, ct, normalized);
                }
            }
        }
        if let Some(sp) = acc.get("sparse") {
            let n = sp.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let idx = sp.get("indices").ok_or("sparse without indices")?;
            let ivw = idx.get("bufferView").and_then(Value::as_u64).ok_or("sparse indices bufferView")? as usize;
            let ict = idx.get("componentType").and_then(Value::as_u64).unwrap_or(UNSIGNED_INT);
            let ioff = idx.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let val = sp.get("values").ok_or("sparse without values")?;
            let vvw = val.get("bufferView").and_then(Value::as_u64).ok_or("sparse values bufferView")? as usize;
            let voff = val.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let ib = self.view_bytes(ivw)?;
            let vb = self.view_bytes(vvw)?;
            let ics = component_size(ict)?;
            for k in 0..n {
                let o = ioff + k * ics;
                let target = decode_component(ib.get(o..o + ics).ok_or("sparse index range")?, ict, false) as usize;
                if target >= count {
                    return Err(format!("accessor {index}: sparse index {target} >= count {count}"));
                }
                for c in 0..nc {
                    let o = voff + (k * nc + c) * cs;
                    out[target * nc + c] = decode_component(vb.get(o..o + cs).ok_or("sparse value range")?, ct, normalized);
                }
            }
        }
        Ok((out, nc))
    }

    /// Decode an index accessor to `u32`.
    pub fn read_indices(&self, index: usize) -> Result<Vec<u32>, String> {
        let (v, _) = self.read_accessor_f64(index)?;
        Ok(v.into_iter().map(|x| x as u32).collect())
    }

    /// Serialize to `.glb`. All buffers except buffer 0 must be empty (e.g. meshopt fallbacks).
    pub fn to_glb(&self) -> Result<Vec<u8>, String> {
        let mut json = self.json.clone();
        let bin = self.buffers.first().cloned().unwrap_or_default();
        if let Some(bufs) = json.get_mut("buffers").and_then(Value::as_array_mut) {
            for (i, b) in bufs.iter_mut().enumerate() {
                if let Some(o) = b.as_object_mut() {
                    o.remove("uri");
                    if i == 0 {
                        o.insert("byteLength".into(), json!(bin.len()));
                    }
                }
            }
        }
        let mut js = serde_json::to_vec(&json).map_err(|e| e.to_string())?;
        while js.len() % 4 != 0 {
            js.push(b' ');
        }
        let mut binp = bin;
        while binp.len() % 4 != 0 {
            binp.push(0);
        }
        let has_bin = !binp.is_empty();
        let total = 12 + 8 + js.len() + if has_bin { 8 + binp.len() } else { 0 };
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(js.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        out.extend_from_slice(&js);
        if has_bin {
            out.extend_from_slice(&(binp.len() as u32).to_le_bytes());
            out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
            out.extend_from_slice(&binp);
        }
        Ok(out)
    }
}

pub fn element_size(ct: u64, ty: &str) -> Result<usize, String> {
    let cs = component_size(ct)?;
    let nc = type_components(ty)?;
    // Matrix columns are 4-byte aligned for byte/short matrices.
    Ok(match (ty, cs) {
        ("MAT2", 1) => 8,
        ("MAT3", 1) => 12,
        ("MAT3", 2) => 24,
        _ => cs * nc,
    })
}

fn matrix_component_offset(ty: &str, ct: u64, c: usize) -> usize {
    let cs = component_size(ct).unwrap_or(4);
    let (rows, col_stride) = match (ty, cs) {
        ("MAT2", 1) => (2, 4),
        ("MAT3", 1) => (3, 4),
        ("MAT3", 2) => (3, 8),
        _ => return c * cs,
    };
    (c / rows) * col_stride + (c % rows) * cs
}

fn decode_component(s: &[u8], ct: u64, normalized: bool) -> f64 {
    match ct {
        BYTE => {
            let v = s[0] as i8 as f64;
            if normalized { (v / 127.0).max(-1.0) } else { v }
        }
        UNSIGNED_BYTE => {
            let v = s[0] as f64;
            if normalized { v / 255.0 } else { v }
        }
        SHORT => {
            let v = i16::from_le_bytes([s[0], s[1]]) as f64;
            if normalized { (v / 32767.0).max(-1.0) } else { v }
        }
        UNSIGNED_SHORT => {
            let v = u16::from_le_bytes([s[0], s[1]]) as f64;
            if normalized { v / 65535.0 } else { v }
        }
        UNSIGNED_INT => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
        _ => f32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
    }
}

/// `json[key]` as a slice (empty when missing).
pub fn arr<'a>(json: &'a Value, key: &str) -> &'a [Value] {
    json.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Mutable `json[key]` array, created when missing.
pub fn arr_mut<'a>(json: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    let obj = json.as_object_mut().expect("glTF root must be an object");
    let v = obj.entry(key.to_string()).or_insert_with(|| Value::Array(Vec::new()));
    if !v.is_array() {
        *v = Value::Array(Vec::new());
    }
    v.as_array_mut().expect("just ensured array")
}

/// Add `name` to `extensionsUsed` (and `extensionsRequired` when `required`).
pub fn use_extension(json: &mut Value, name: &str, required: bool) {
    for (key, on) in [("extensionsUsed", true), ("extensionsRequired", required)] {
        if !on {
            continue;
        }
        let list = arr_mut(json, key);
        if !list.iter().any(|v| v.as_str() == Some(name)) {
            list.push(Value::String(name.to_string()));
        }
    }
}

/// Column-major 4x4 world matrices for every node, following the scene hierarchy.
/// Nodes not reachable from any scene get `None`.
pub fn node_world_matrices(json: &Value) -> Vec<Option<[f64; 16]>> {
    let nodes = arr(json, "nodes");
    let mut out = vec![None; nodes.len()];
    let mut roots: Vec<usize> = Vec::new();
    for s in arr(json, "scenes") {
        for n in s.get("nodes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(i) = n.as_u64() {
                roots.push(i as usize);
            }
        }
    }
    let mut stack: Vec<(usize, [f64; 16], usize)> = roots.into_iter().map(|r| (r, IDENTITY, 0)).collect();
    while let Some((n, parent, depth)) = stack.pop() {
        if n >= nodes.len() || depth > 256 || out[n].is_some() {
            continue;
        }
        let world = mat_mul(&parent, &local_matrix(&nodes[n]));
        out[n] = Some(world);
        for c in nodes[n].get("children").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(ci) = c.as_u64() {
                stack.push((ci as usize, world, depth + 1));
            }
        }
    }
    out
}

pub const IDENTITY: [f64; 16] = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];

pub fn local_matrix(node: &Value) -> [f64; 16] {
    if let Some(m) = node.get("matrix").and_then(Value::as_array) {
        let mut out = IDENTITY;
        for (i, v) in m.iter().take(16).enumerate() {
            out[i] = v.as_f64().unwrap_or(out[i]);
        }
        return out;
    }
    let get3 = |k: &str, d: [f64; 3]| -> [f64; 3] {
        let mut o = d;
        if let Some(a) = node.get(k).and_then(Value::as_array) {
            for (i, v) in a.iter().take(3).enumerate() {
                o[i] = v.as_f64().unwrap_or(o[i]);
            }
        }
        o
    };
    let t = get3("translation", [0.0; 3]);
    let s = get3("scale", [1.0; 3]);
    let mut q = [0.0, 0.0, 0.0, 1.0];
    if let Some(a) = node.get("rotation").and_then(Value::as_array) {
        for (i, v) in a.iter().take(4).enumerate() {
            q[i] = v.as_f64().unwrap_or(q[i]);
        }
    }
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let r = [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + z * w),
        2.0 * (x * z - y * w),
        2.0 * (x * y - z * w),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + x * w),
        2.0 * (x * z + y * w),
        2.0 * (y * z - x * w),
        1.0 - 2.0 * (x * x + y * y),
    ];
    [
        r[0] * s[0], r[1] * s[0], r[2] * s[0], 0.0,
        r[3] * s[1], r[4] * s[1], r[5] * s[1], 0.0,
        r[6] * s[2], r[7] * s[2], r[8] * s[2], 0.0,
        t[0], t[1], t[2], 1.0,
    ]
}

pub fn mat_mul(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut o = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

pub fn transform_point(m: &[f64; 16], p: [f64; 3]) -> [f64; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

/// Largest axis scale of a matrix (for converting local errors to world units).
pub fn max_scale(m: &[f64; 16]) -> f64 {
    (0..3)
        .map(|c| (m[c * 4] * m[c * 4] + m[c * 4 + 1] * m[c * 4 + 1] + m[c * 4 + 2] * m[c * 4 + 2]).sqrt())
        .fold(0.0, f64::max)
}

/// Builder for a fresh binary buffer with 4-byte aligned views.
#[derive(Default)]
pub struct BinBuilder {
    pub bytes: Vec<u8>,
    pub views: Vec<Value>,
}

impl BinBuilder {
    pub fn align(&mut self, a: usize) {
        while self.bytes.len() % a != 0 {
            self.bytes.push(0);
        }
    }

    /// Append raw bytes as a plain bufferView of buffer 0. Returns the new view index.
    pub fn push_view(&mut self, data: &[u8], stride: Option<usize>, target: Option<u64>) -> usize {
        self.align(4);
        let mut v = Map::new();
        v.insert("buffer".into(), json!(0));
        v.insert("byteOffset".into(), json!(self.bytes.len()));
        v.insert("byteLength".into(), json!(data.len()));
        if let Some(s) = stride {
            v.insert("byteStride".into(), json!(s));
        }
        if let Some(t) = target {
            v.insert("target".into(), json!(t));
        }
        self.bytes.extend_from_slice(data);
        self.views.push(Value::Object(v));
        self.views.len() - 1
    }

    /// Append compressed bytes as an `EXT_meshopt_compression` view whose uncompressed
    /// fallback lives in buffer `fallback_buffer` (declared but not stored).
    #[expect(clippy::too_many_arguments, reason = "one argument per glTF field")]
    pub fn push_meshopt_view(
        &mut self,
        compressed: &[u8],
        fallback_buffer: usize,
        fallback_offset: usize,
        count: usize,
        stride: usize,
        mode: &str,
        target: Option<u64>,
    ) -> usize {
        self.align(4);
        let mut ext = Map::new();
        ext.insert("buffer".into(), json!(0));
        ext.insert("byteOffset".into(), json!(self.bytes.len()));
        ext.insert("byteLength".into(), json!(compressed.len()));
        ext.insert("byteStride".into(), json!(stride));
        ext.insert("count".into(), json!(count));
        ext.insert("mode".into(), json!(mode));
        self.bytes.extend_from_slice(compressed);
        let mut v = Map::new();
        v.insert("buffer".into(), json!(fallback_buffer));
        v.insert("byteOffset".into(), json!(fallback_offset));
        v.insert("byteLength".into(), json!(count * stride));
        if mode == "ATTRIBUTES" {
            v.insert("byteStride".into(), json!(stride));
        }
        if let Some(t) = target {
            v.insert("target".into(), json!(t));
        }
        v.insert("extensions".into(), json!({ "EXT_meshopt_compression": Value::Object(ext) }));
        self.views.push(Value::Object(v));
        self.views.len() - 1
    }
}

/// Map an old index through a remap table inside a JSON field.
pub fn remap_index(v: &mut Value, key: &str, map: &HashMap<usize, usize>) {
    if let Some(old) = v.get(key).and_then(Value::as_u64) {
        if let Some(new) = map.get(&(old as usize)) {
            v[key] = json!(*new);
        }
    }
}
