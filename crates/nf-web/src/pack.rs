//! `pack`: rewrite any glTF so it is smaller and faster on the web, without changing how it looks.
//!
//! Per mesh primitive: quantize vertex attributes (`KHR_mesh_quantization`), weld vertices
//! that became identical, drop triangles that became degenerate, reorder triangles for the
//! vertex cache, renumber vertices by first use, choose 16-bit indices where possible, and
//! compress every stream with `EXT_meshopt_compression`.
//!
//! Everything that is not mesh geometry (images, animations, skins, instancing data,
//! extensions, extras) is copied through untouched. Draco-compressed primitives are kept as
//! they are (no Draco decoder here).

use crate::gltf::{
    self, arr, arr_mut, element_size, type_components, BinBuilder, Doc, ARRAY_BUFFER, BYTE, ELEMENT_ARRAY_BUFFER,
    FLOAT, SHORT, UNSIGNED_BYTE, UNSIGNED_INT, UNSIGNED_SHORT,
};
use crate::meshopt;
use crate::optimize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How vertex positions are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionMode {
    /// Integers plus a per-mesh dequantization transform on a small child node (default).
    /// The original node keeps its name, transform and pivot.
    Quantized,
    /// 32-bit floats: no change to the node graph.
    Float,
}

#[derive(Debug, Clone)]
pub struct PackOptions {
    /// Quantize normals, UVs, colours (and positions unless `positions == Float`).
    pub quantize: bool,
    pub positions: PositionMode,
    /// Bits per position component, 8..=16, or 0 for "as few as `position_tolerance` allows".
    pub position_bits: u32,
    /// Largest allowed position error in world units (metres for glTF) when `position_bits == 0`.
    /// Default 0.5 mm: under a quarter pixel for our hero framings (book chapter 9.3).
    pub position_tolerance: f64,
    /// 8 (default) or 16 bits per normal/tangent component.
    pub normal_bits: u32,
    /// 8 or 16 (default) bits per vertex-colour channel. Baked light in vertex colours bands at 8.
    pub color_bits: u32,
    /// Compress streams with `EXT_meshopt_compression`.
    pub meshopt: bool,
    /// Merge vertices whose stored attributes are bit-identical after quantization.
    pub weld: bool,
    /// Vertex-cache and vertex-fetch reordering.
    pub reorder: bool,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            quantize: true,
            positions: PositionMode::Quantized,
            position_bits: 0,
            position_tolerance: 0.0005,
            normal_bits: 8,
            color_bits: 16,
            meshopt: true,
            weld: true,
            reorder: true,
        }
    }
}

/// What `pack` did, per mesh, for the report.
#[derive(Debug, Clone, Default)]
pub struct PackLog {
    pub meshes_packed: usize,
    pub meshes_kept: Vec<(String, String)>,
    pub vertices_before: usize,
    pub vertices_after: usize,
    pub triangles_before: usize,
    pub triangles_after: usize,
    pub degenerate_removed: usize,
    /// Worst position error in world units, and which mesh.
    pub worst_position_error: (f64, String),
    pub child_nodes_added: usize,
    pub notes: Vec<String>,
}

#[derive(Clone)]
struct Stream {
    semantic: String,
    /// Output accessor template (componentType, type, normalized).
    component_type: u64,
    ty: &'static str,
    normalized: bool,
    stride: usize,
    /// `count * stride` bytes.
    data: Vec<u8>,
    /// For POSITION outputs: min/max over stored values.
    want_bounds: bool,
}

fn type_name(n: usize) -> &'static str {
    match n {
        1 => "SCALAR",
        2 => "VEC2",
        3 => "VEC3",
        _ => "VEC4",
    }
}

fn pad4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

fn put_component(out: &mut Vec<u8>, ct: u64, v: f64) {
    match ct {
        BYTE => out.push(v.round().clamp(-128.0, 127.0) as i8 as u8),
        UNSIGNED_BYTE => out.push(v.round().clamp(0.0, 255.0) as u8),
        SHORT => out.extend_from_slice(&(v.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes()),
        UNSIGNED_SHORT => out.extend_from_slice(&(v.round().clamp(0.0, 65535.0) as u16).to_le_bytes()),
        UNSIGNED_INT => out.extend_from_slice(&(v.round().clamp(0.0, u32::MAX as f64) as u32).to_le_bytes()),
        _ => out.extend_from_slice(&(v as f32).to_le_bytes()),
    }
}

fn denormalize(ct: u64, v: f64) -> f64 {
    match ct {
        BYTE => v * 127.0,
        UNSIGNED_BYTE => v * 255.0,
        SHORT => v * 32767.0,
        UNSIGNED_SHORT => v * 65535.0,
        _ => v,
    }
}

/// Encode `values` (count * comps) into a stream with the given layout.
fn encode_stream(
    semantic: &str,
    values: &[f64],
    comps: usize,
    ct: u64,
    normalized: bool,
    map: impl Fn(usize, f64) -> f64,
) -> Stream {
    let cs = gltf::component_size(ct).unwrap_or(4);
    let stride = pad4(cs * comps);
    let count = values.len().checked_div(comps).unwrap_or(0);
    let mut data = Vec::with_capacity(count * stride);
    for i in 0..count {
        let start = data.len();
        for c in 0..comps {
            let v = map(c, values[i * comps + c]);
            put_component(&mut data, ct, if normalized { denormalize(ct, v) } else { v });
        }
        data.resize(start + stride, 0);
    }
    Stream {
        semantic: semantic.to_string(),
        component_type: ct,
        ty: type_name(comps),
        normalized,
        stride,
        data,
        want_bounds: semantic == "POSITION",
    }
}

fn in_unit_range(values: &[f64]) -> bool {
    values.iter().all(|&v| (-1e-6..=1.0 + 1e-6).contains(&v))
}

struct MeshQuant {
    min: [f64; 3],
    scale: f64,
}

/// Plan for one input attribute: how to store it.
fn plan_attribute(
    semantic: &str,
    values: &[f64],
    comps: usize,
    src_ct: u64,
    src_norm: bool,
    opts: &PackOptions,
    mq: Option<&MeshQuant>,
) -> Stream {
    let base = semantic.split('_').next().unwrap_or(semantic);
    if semantic == "POSITION" {
        if let Some(q) = mq {
            let s = q.scale;
            let min = q.min;
            return encode_stream(semantic, values, 3, UNSIGNED_SHORT, false, move |c, v| (v - min[c]) / s);
        }
        return encode_stream(semantic, values, comps, FLOAT, false, |_, v| v);
    }
    if !opts.quantize {
        return match base {
            "JOINTS" => encode_stream(semantic, values, comps, src_ct, false, |_, v| v),
            _ => encode_stream(semantic, values, comps, FLOAT, false, |_, v| v),
        };
    }
    match base {
        "NORMAL" | "TANGENT" => {
            let ct = if opts.normal_bits > 8 { SHORT } else { BYTE };
            // renormalise xyz so quantization starts from unit vectors
            let mut v = values.to_vec();
            for chunk in v.chunks_mut(comps) {
                let l = (chunk[0] * chunk[0] + chunk[1] * chunk[1] + chunk[2] * chunk[2]).sqrt();
                if l > 1e-12 {
                    for x in chunk.iter_mut().take(3) {
                        *x /= l;
                    }
                }
            }
            encode_stream(semantic, &v, comps, ct, true, |_, x| x.clamp(-1.0, 1.0))
        }
        "TEXCOORD" if in_unit_range(values) => {
            encode_stream(semantic, values, comps, UNSIGNED_SHORT, true, |_, x| x.clamp(0.0, 1.0))
        }
        "COLOR" if in_unit_range(values) => {
            let ct = if opts.color_bits > 8 { UNSIGNED_SHORT } else { UNSIGNED_BYTE };
            encode_stream(semantic, values, comps, ct, true, |_, x| x.clamp(0.0, 1.0))
        }
        "JOINTS" => encode_stream(semantic, values, comps, src_ct, false, |_, v| v),
        "WEIGHTS" => {
            if src_ct == FLOAT {
                encode_stream(semantic, values, comps, UNSIGNED_SHORT, true, |_, x| x.clamp(0.0, 1.0))
            } else {
                encode_stream(semantic, values, comps, src_ct, src_norm, |_, x| x)
            }
        }
        _ => {
            // Unknown / custom attributes (e.g. `_PC`): keep their original component type.
            encode_stream(semantic, values, comps, src_ct, src_norm, |_, x| x)
        }
    }
}

fn reorder_stream(s: &Stream, remap: &[u32], new_count: usize) -> Stream {
    let mut data = vec![0u8; new_count * s.stride];
    for (old, &new) in remap.iter().enumerate() {
        if new != u32::MAX {
            let n = new as usize;
            data[n * s.stride..(n + 1) * s.stride].copy_from_slice(&s.data[old * s.stride..(old + 1) * s.stride]);
        }
    }
    Stream { data, ..s.clone() }
}

fn stream_bounds(s: &Stream) -> (Vec<f64>, Vec<f64>) {
    let comps = type_components(s.ty).unwrap_or(3);
    let cs = gltf::component_size(s.component_type).unwrap_or(4);
    let mut mn = vec![f64::INFINITY; comps];
    let mut mx = vec![f64::NEG_INFINITY; comps];
    for v in s.data.chunks(s.stride) {
        for c in 0..comps {
            let b = &v[c * cs..c * cs + cs];
            let x = match s.component_type {
                UNSIGNED_SHORT => u16::from_le_bytes([b[0], b[1]]) as f64,
                SHORT => i16::from_le_bytes([b[0], b[1]]) as f64,
                UNSIGNED_BYTE => b[0] as f64,
                BYTE => b[0] as i8 as f64,
                _ => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            };
            mn[c] = mn[c].min(x);
            mx[c] = mx[c].max(x);
        }
    }
    if s.data.is_empty() {
        mn.fill(0.0);
        mx.fill(0.0);
    }
    (mn, mx)
}

struct Writer<'a> {
    bin: BinBuilder,
    accessors: Vec<Value>,
    fallback_len: usize,
    opts: &'a PackOptions,
}

impl Writer<'_> {
    fn write_vertex_stream(&mut self, s: &Stream, count: usize) -> Result<usize, String> {
        let view = if self.opts.meshopt && count > 0 {
            let enc = meshopt::encode_vertex_buffer(&s.data, count, s.stride)?;
            let off = self.fallback_len;
            self.fallback_len += pad4(s.data.len());
            self.bin.push_meshopt_view(&enc, 1, off, count, s.stride, "ATTRIBUTES", Some(ARRAY_BUFFER))
        } else {
            self.bin.push_view(&s.data, Some(s.stride), Some(ARRAY_BUFFER))
        };
        let mut acc = Map::new();
        acc.insert("bufferView".into(), json!(view));
        acc.insert("componentType".into(), json!(s.component_type));
        acc.insert("count".into(), json!(count));
        acc.insert("type".into(), json!(s.ty));
        if s.normalized {
            acc.insert("normalized".into(), json!(true));
        }
        if s.want_bounds {
            let (mn, mx) = stream_bounds(s);
            acc.insert("min".into(), json!(mn));
            acc.insert("max".into(), json!(mx));
        }
        self.accessors.push(Value::Object(acc));
        Ok(self.accessors.len() - 1)
    }

    fn write_indices(&mut self, idx: &[u32], vertex_count: usize, triangles: bool) -> Result<usize, String> {
        let wide = vertex_count > 65535;
        let stride = if wide { 4 } else { 2 };
        let ct = if wide { UNSIGNED_INT } else { UNSIGNED_SHORT };
        let mut raw = Vec::with_capacity(idx.len() * stride);
        for &i in idx {
            if wide {
                raw.extend_from_slice(&i.to_le_bytes());
            } else {
                raw.extend_from_slice(&(i as u16).to_le_bytes());
            }
        }
        let view = if self.opts.meshopt && !idx.is_empty() {
            let (enc, mode) = if triangles {
                (meshopt::encode_index_buffer(idx)?, "TRIANGLES")
            } else {
                (meshopt::encode_index_sequence(idx), "INDICES")
            };
            let off = self.fallback_len;
            self.fallback_len += pad4(raw.len());
            self.bin.push_meshopt_view(&enc, 1, off, idx.len(), stride, mode, Some(ELEMENT_ARRAY_BUFFER))
        } else {
            self.bin.push_view(&raw, None, Some(ELEMENT_ARRAY_BUFFER))
        };
        self.accessors.push(json!({
            "bufferView": view, "componentType": ct, "count": idx.len(), "type": "SCALAR"
        }));
        Ok(self.accessors.len() - 1)
    }
}

fn accessor_layout(doc: &Doc, a: usize) -> (u64, bool) {
    let acc = &arr(&doc.json, "accessors")[a];
    (
        acc.get("componentType").and_then(Value::as_u64).unwrap_or(FLOAT),
        acc.get("normalized").and_then(Value::as_bool).unwrap_or(false),
    )
}

fn obj_indices(v: Option<&Value>) -> Vec<(String, usize)> {
    v.and_then(Value::as_object)
        .map(|o| o.iter().filter_map(|(k, x)| x.as_u64().map(|i| (k.clone(), i as usize))).collect())
        .unwrap_or_default()
}

/// Pack a document. Returns the new document and a log of what changed.
pub fn pack(doc: &Doc, opts: &PackOptions) -> Result<(Doc, PackLog), String> {
    let mut log = PackLog::default();
    let mut json = doc.json.clone();
    let nodes = arr(&doc.json, "nodes").to_vec();
    let meshes = arr(&doc.json, "meshes").to_vec();
    let worlds = gltf::node_world_matrices(&doc.json);

    // Which meshes we can rewrite, and which can take quantized positions.
    let mut mesh_nodes: HashMap<usize, Vec<usize>> = HashMap::new();
    for (ni, n) in nodes.iter().enumerate() {
        if let Some(m) = n.get("mesh").and_then(Value::as_u64) {
            mesh_nodes.entry(m as usize).or_default().push(ni);
        }
    }
    let mut processable = vec![true; meshes.len()];
    let mut quant_pos = vec![false; meshes.len()];
    for (mi, m) in meshes.iter().enumerate() {
        let prims = m.get("primitives").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        if prims.iter().any(|p| p.pointer("/extensions/KHR_draco_mesh_compression").is_some()) {
            processable[mi] = false;
            log.meshes_kept.push((name, "Draco-compressed; kept as is".into()));
            continue;
        }
        if prims.iter().any(|p| p.get("attributes").and_then(|a| a.get("POSITION")).is_none()) {
            processable[mi] = false;
            log.meshes_kept.push((name, "primitive without POSITION; kept as is".into()));
            continue;
        }
        let has_targets = prims.iter().any(|p| p.get("targets").is_some());
        let users = mesh_nodes.get(&mi).cloned().unwrap_or_default();
        let skinned_or_instanced = users.iter().any(|&n| {
            nodes[n].get("skin").is_some() || nodes[n].pointer("/extensions/EXT_mesh_gpu_instancing").is_some()
        });
        quant_pos[mi] = opts.quantize
            && opts.positions == PositionMode::Quantized
            && !has_targets
            && !skinned_or_instanced
            && !users.is_empty();
        if opts.quantize && opts.positions == PositionMode::Quantized && !quant_pos[mi] {
            let why = if has_targets {
                "morph targets"
            } else if skinned_or_instanced {
                "skinned or GPU-instanced"
            } else {
                "not placed in any scene node"
            };
            log.notes.push(format!("mesh '{name}': positions kept as floats ({why})"));
        }
    }

    // Old accessors referenced from anything we won't rewrite.
    let mut keep_acc: BTreeSet<usize> = BTreeSet::new();
    for (mi, m) in meshes.iter().enumerate() {
        if processable[mi] {
            continue;
        }
        for p in m.get("primitives").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            keep_acc.extend(obj_indices(p.get("attributes")).into_iter().map(|x| x.1));
            if let Some(i) = p.get("indices").and_then(Value::as_u64) {
                keep_acc.insert(i as usize);
            }
            for t in p.get("targets").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
                keep_acc.extend(obj_indices(Some(t)).into_iter().map(|x| x.1));
            }
        }
    }
    for a in arr(&doc.json, "animations") {
        for s in a.get("samplers").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            for k in ["input", "output"] {
                if let Some(i) = s.get(k).and_then(Value::as_u64) {
                    keep_acc.insert(i as usize);
                }
            }
        }
    }
    for s in arr(&doc.json, "skins") {
        if let Some(i) = s.get("inverseBindMatrices").and_then(Value::as_u64) {
            keep_acc.insert(i as usize);
        }
    }
    for n in &nodes {
        keep_acc.extend(obj_indices(n.pointer("/extensions/EXT_mesh_gpu_instancing/attributes")).into_iter().map(|x| x.1));
    }

    let mut w = Writer { bin: BinBuilder::default(), accessors: Vec::new(), fallback_len: 0, opts };
    let mut view_map: HashMap<usize, usize> = HashMap::new();
    let mut copy_view = |w: &mut Writer, old: usize| -> Result<usize, String> {
        if let Some(&n) = view_map.get(&old) {
            return Ok(n);
        }
        let bytes = doc.view_bytes(old)?.into_owned();
        let ov = &arr(&doc.json, "bufferViews")[old];
        let stride = ov
            .get("byteStride")
            .and_then(Value::as_u64)
            .map(|s| s as usize)
            .or_else(|| ov.pointer("/extensions/EXT_meshopt_compression/byteStride").and_then(Value::as_u64).filter(|_| ov.get("target").and_then(Value::as_u64) == Some(ARRAY_BUFFER)).map(|s| s as usize));
        let target = ov.get("target").and_then(Value::as_u64);
        let n = w.bin.push_view(&bytes, stride, target);
        view_map.insert(old, n);
        Ok(n)
    };

    // Copy kept accessors verbatim (their views decoded if they were meshopt-compressed).
    let mut acc_map: HashMap<usize, usize> = HashMap::new();
    for &a in &keep_acc {
        let mut acc = arr(&doc.json, "accessors").get(a).cloned().ok_or_else(|| format!("accessor {a} missing"))?;
        if let Some(v) = acc.get("bufferView").and_then(Value::as_u64) {
            acc["bufferView"] = json!(copy_view(&mut w, v as usize)?);
        }
        for k in ["indices", "values"] {
            if let Some(v) = acc.pointer(&format!("/sparse/{k}/bufferView")).and_then(Value::as_u64) {
                let nv = copy_view(&mut w, v as usize)?;
                acc["sparse"][k]["bufferView"] = json!(nv);
            }
        }
        w.accessors.push(acc);
        acc_map.insert(a, w.accessors.len() - 1);
    }
    // Views referenced directly (images, Draco).
    let mut images = arr(&doc.json, "images").to_vec();
    for im in images.iter_mut() {
        if let Some(v) = im.get("bufferView").and_then(Value::as_u64) {
            im["bufferView"] = json!(copy_view(&mut w, v as usize)?);
        }
    }

    // Rewrite meshes.
    let mut new_meshes = meshes.clone();
    let mut used_quant = false;
    for (mi, m) in meshes.iter().enumerate() {
        let mname = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        let prims = m.get("primitives").and_then(Value::as_array).cloned().unwrap_or_default();
        if !processable[mi] {
            let mut np = prims.clone();
            for p in np.iter_mut() {
                remap_prim_accessors(p, &acc_map);
                if let Some(v) = p.pointer("/extensions/KHR_draco_mesh_compression/bufferView").and_then(Value::as_u64) {
                    let nv = copy_view(&mut w, v as usize)?;
                    p["extensions"]["KHR_draco_mesh_compression"]["bufferView"] = json!(nv);
                }
            }
            new_meshes[mi]["primitives"] = Value::Array(np);
            continue;
        }
        // mesh-level position quantization grid
        let mq = if quant_pos[mi] {
            let mut mn = [f64::INFINITY; 3];
            let mut mx = [f64::NEG_INFINITY; 3];
            for p in &prims {
                let pa = p["attributes"]["POSITION"].as_u64().unwrap_or(0) as usize;
                let (v, _) = doc.read_accessor_f64(pa)?;
                for c in v.chunks_exact(3) {
                    for k in 0..3 {
                        mn[k] = mn[k].min(c[k]);
                        mx[k] = mx[k].max(c[k]);
                    }
                }
            }
            let extent = (0..3).map(|k| mx[k] - mn[k]).fold(0.0, f64::max);
            let world_scale = mesh_nodes
                .get(&mi)
                .map(|ns| ns.iter().filter_map(|&n| worlds[n]).map(|m| gltf::max_scale(&m)).fold(0.0, f64::max))
                .unwrap_or(1.0)
                .max(1e-12);
            let bits = if opts.position_bits > 0 {
                opts.position_bits.clamp(8, 16)
            } else {
                // smallest bit count whose worst-case error (half a step along the diagonal) fits the tolerance
                let need = |b: u32| extent * world_scale / ((1u32 << b) - 1) as f64 * 0.5 * 3f64.sqrt();
                let b = (10..=16).find(|&b| need(b) <= opts.position_tolerance).unwrap_or(16);
                if need(b) > opts.position_tolerance {
                    log.notes.push(format!(
                        "mesh '{mname}': {:.2} m across needs more than 16 bits for {:.2} mm; using 16",
                        extent * world_scale,
                        opts.position_tolerance * 1000.0
                    ));
                }
                b
            };
            let levels = ((1u32 << bits) - 1) as f64;
            let scale = if extent > 0.0 && extent.is_finite() { extent / levels } else { 1.0 };
            if mn[0].is_finite() {
                Some(MeshQuant { min: mn, scale })
            } else {
                None
            }
        } else {
            None
        };
        if let Some(q) = &mq {
            used_quant = true;
            let world_scale = mesh_nodes
                .get(&mi)
                .map(|ns| ns.iter().filter_map(|&n| worlds[n]).map(|m| gltf::max_scale(&m)).fold(0.0, f64::max))
                .unwrap_or(1.0);
            let err = q.scale * 0.5 * 3f64.sqrt() * world_scale;
            if err > log.worst_position_error.0 {
                log.worst_position_error = (err, mname.clone());
            }
        }
        let mut new_prims = Vec::with_capacity(prims.len());
        for p in &prims {
            let mode = p.get("mode").and_then(Value::as_u64).unwrap_or(4);
            let attrs = obj_indices(p.get("attributes"));
            let targets: Vec<Vec<(String, usize)>> = p
                .get("targets")
                .and_then(Value::as_array)
                .map(|t| t.iter().map(|x| obj_indices(Some(x))).collect())
                .unwrap_or_default();
            let pos_acc = attrs.iter().find(|(k, _)| k == "POSITION").map(|x| x.1).unwrap_or(0);
            let vcount = arr(&doc.json, "accessors")[pos_acc].get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut indices: Vec<u32> = match p.get("indices").and_then(Value::as_u64) {
                Some(i) => doc.read_indices(i as usize)?,
                None => (0..vcount as u32).collect(),
            };
            if indices.iter().any(|&i| i as usize >= vcount) {
                return Err(format!("mesh '{mname}': index out of range"));
            }
            let triangles = mode == 4;
            log.vertices_before += vcount;
            if triangles {
                log.triangles_before += indices.len() / 3;
            }
            // encode all streams
            let mut streams: Vec<Stream> = Vec::new();
            let mut sorted_attrs = attrs.clone();
            sorted_attrs.sort();
            for (sem, a) in &sorted_attrs {
                let (vals, comps) = doc.read_accessor_f64(*a)?;
                let (ct, norm) = accessor_layout(doc, *a);
                let s = plan_attribute(sem, &vals, comps, ct, norm, opts, mq.as_ref());
                used_quant |= needs_quantization_ext(&s);
                streams.push(s);
            }
            let mut target_streams: Vec<Vec<Stream>> = Vec::new();
            for t in &targets {
                let mut ts = Vec::new();
                let mut st = t.clone();
                st.sort();
                for (sem, a) in &st {
                    let (vals, comps) = doc.read_accessor_f64(*a)?;
                    let mut s = encode_stream(sem, &vals, comps, FLOAT, false, |_, v| v);
                    s.want_bounds = sem == "POSITION";
                    ts.push(s);
                }
                target_streams.push(ts);
            }
            // weld identical vertices
            let mut count = vcount;
            if opts.weld && count > 0 {
                let mut seen: HashMap<Vec<u8>, u32> = HashMap::with_capacity(count);
                let mut remap = vec![0u32; count];
                let mut next = 0u32;
                let mut key = Vec::new();
                for (v, r) in remap.iter_mut().enumerate() {
                    key.clear();
                    for s in streams.iter().chain(target_streams.iter().flatten()) {
                        key.extend_from_slice(&s.data[v * s.stride..(v + 1) * s.stride]);
                    }
                    *r = *seen.entry(key.clone()).or_insert_with(|| {
                        next += 1;
                        next - 1
                    });
                }
                if (next as usize) < count {
                    // keep the first vertex of each group
                    let mut first = vec![u32::MAX; count];
                    for (v, &r) in remap.iter().enumerate() {
                        if first[r as usize] == u32::MAX {
                            first[r as usize] = v as u32;
                        }
                    }
                    let mut keep_map = vec![u32::MAX; count];
                    for (r, &v) in first.iter().enumerate().take(next as usize) {
                        keep_map[v as usize] = r as u32;
                    }
                    streams = streams.iter().map(|s| reorder_stream(s, &keep_map, next as usize)).collect();
                    target_streams = target_streams
                        .iter()
                        .map(|ts| ts.iter().map(|s| reorder_stream(s, &keep_map, next as usize)).collect())
                        .collect();
                    for i in indices.iter_mut() {
                        *i = remap[*i as usize];
                    }
                    count = next as usize;
                }
            }
            if triangles {
                let before = indices.len();
                let mut kept = Vec::with_capacity(before);
                for t in indices.chunks_exact(3) {
                    if t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
                        kept.extend_from_slice(t);
                    }
                }
                log.degenerate_removed += (before - kept.len()) / 3;
                indices = kept;
            }
            if opts.reorder && count > 0 {
                if triangles {
                    indices = optimize::optimize_vertex_cache(&indices, count);
                }
                let (ni, remap, n) = optimize::optimize_vertex_fetch(&indices, count);
                if n < count || remap.iter().enumerate().any(|(i, &r)| r as usize != i) {
                    streams = streams.iter().map(|s| reorder_stream(s, &remap, n)).collect();
                    target_streams =
                        target_streams.iter().map(|ts| ts.iter().map(|s| reorder_stream(s, &remap, n)).collect()).collect();
                    indices = ni;
                    count = n;
                }
            }
            log.vertices_after += count;
            if triangles {
                log.triangles_after += indices.len() / 3;
            }
            // write
            let mut np = p.clone();
            let mut attr_obj = Map::new();
            for s in &streams {
                attr_obj.insert(s.semantic.clone(), json!(w.write_vertex_stream(s, count)?));
            }
            np["attributes"] = Value::Object(attr_obj);
            if !target_streams.is_empty() {
                let mut tl = Vec::new();
                for ts in &target_streams {
                    let mut o = Map::new();
                    for s in ts {
                        o.insert(s.semantic.clone(), json!(w.write_vertex_stream(s, count)?));
                    }
                    tl.push(Value::Object(o));
                }
                np["targets"] = Value::Array(tl);
            }
            let ia = w.write_indices(&indices, count, triangles)?;
            np["indices"] = json!(ia);
            new_prims.push(np);
        }
        new_meshes[mi]["primitives"] = Value::Array(new_prims);
        log.meshes_packed += 1;

        if let Some(q) = &mq {
            // Move the mesh to a child node carrying the dequantization transform, so the
            // original node keeps its name, transform and pivot.
            for &ni in mesh_nodes.get(&mi).map(Vec::as_slice).unwrap_or(&[]) {
                let parent_name = nodes[ni].get("name").and_then(Value::as_str).map(str::to_string);
                let child_name = format!("{}_mesh", parent_name.clone().unwrap_or_else(|| format!("node{ni}")));
                let s = q.scale;
                let child = json!({
                    "name": child_name,
                    "mesh": mi,
                    "matrix": [s, 0.0, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, s, 0.0, q.min[0], q.min[1], q.min[2], 1.0],
                    "extras": { "nf.dequant": true }
                });
                let nodes_out = arr_mut(&mut json, "nodes");
                nodes_out.push(child);
                let ci = nodes_out.len() - 1;
                let parent = &mut nodes_out[ni];
                if let Some(o) = parent.as_object_mut() {
                    o.remove("mesh");
                    // morph weights live on the mesh node; meshes with targets are never quantized
                    let children = o.entry("children").or_insert_with(|| json!([]));
                    if let Some(c) = children.as_array_mut() {
                        c.insert(0, json!(ci));
                    }
                }
                log.child_nodes_added += 1;
            }
        }
    }

    // Instancing attribute references on nodes.
    if let Some(ns) = json.get_mut("nodes").and_then(Value::as_array_mut) {
        for n in ns.iter_mut() {
            if let Some(a) = n.pointer_mut("/extensions/EXT_mesh_gpu_instancing/attributes").and_then(Value::as_object_mut) {
                for (_, v) in a.iter_mut() {
                    if let Some(old) = v.as_u64() {
                        if let Some(new) = acc_map.get(&(old as usize)) {
                            *v = json!(*new);
                        }
                    }
                }
            }
        }
    }
    if let Some(anims) = json.get_mut("animations").and_then(Value::as_array_mut) {
        for a in anims.iter_mut() {
            if let Some(ss) = a.get_mut("samplers").and_then(Value::as_array_mut) {
                for s in ss.iter_mut() {
                    gltf::remap_index(s, "input", &acc_map);
                    gltf::remap_index(s, "output", &acc_map);
                }
            }
        }
    }
    if let Some(skins) = json.get_mut("skins").and_then(Value::as_array_mut) {
        for s in skins.iter_mut() {
            gltf::remap_index(s, "inverseBindMatrices", &acc_map);
        }
    }

    let Writer { bin, accessors, fallback_len, .. } = w;
    json["meshes"] = Value::Array(new_meshes);
    json["accessors"] = Value::Array(accessors);
    json["bufferViews"] = Value::Array(bin.views);
    if !images.is_empty() {
        json["images"] = Value::Array(images);
    }
    let mut buffers = vec![json!({ "byteLength": bin.bytes.len() })];
    if opts.meshopt && fallback_len > 0 {
        buffers.push(json!({ "byteLength": fallback_len, "extensions": { "EXT_meshopt_compression": { "fallback": true } } }));
    }
    json["buffers"] = Value::Array(buffers);

    // Extension bookkeeping.
    remove_extension(&mut json, "EXT_meshopt_compression");
    remove_extension(&mut json, "KHR_mesh_quantization");
    if opts.meshopt && fallback_len > 0 {
        gltf::use_extension(&mut json, "EXT_meshopt_compression", true);
    }
    if used_quant {
        gltf::use_extension(&mut json, "KHR_mesh_quantization", true);
    }
    stamp_generator(&mut json);
    let out = Doc { json, buffers: vec![bin.bytes, Vec::new()] };
    Ok((out, log))
}

/// True when a stream's storage is only legal with `KHR_mesh_quantization`.
fn needs_quantization_ext(s: &Stream) -> bool {
    let fam = s.semantic.split('_').next().unwrap_or("");
    match fam {
        "POSITION" | "NORMAL" | "TANGENT" => s.component_type != FLOAT,
        "TEXCOORD" => s.component_type != FLOAT && !(s.normalized && matches!(s.component_type, UNSIGNED_BYTE | UNSIGNED_SHORT)),
        _ => false,
    }
}

fn remap_prim_accessors(p: &mut Value, map: &HashMap<usize, usize>) {
    if let Some(a) = p.get_mut("attributes").and_then(Value::as_object_mut) {
        for (_, v) in a.iter_mut() {
            if let Some(n) = v.as_u64().and_then(|o| map.get(&(o as usize))) {
                *v = json!(*n);
            }
        }
    }
    gltf::remap_index(p, "indices", map);
    if let Some(ts) = p.get_mut("targets").and_then(Value::as_array_mut) {
        for t in ts.iter_mut() {
            if let Some(o) = t.as_object_mut() {
                for (_, v) in o.iter_mut() {
                    if let Some(n) = v.as_u64().and_then(|o| map.get(&(o as usize))) {
                        *v = json!(*n);
                    }
                }
            }
        }
    }
}

fn remove_extension(json: &mut Value, name: &str) {
    for key in ["extensionsUsed", "extensionsRequired"] {
        if let Some(list) = json.get_mut(key).and_then(Value::as_array_mut) {
            list.retain(|v| v.as_str() != Some(name));
            if list.is_empty() {
                if let Some(o) = json.as_object_mut() {
                    o.remove(key);
                }
            }
        }
    }
}

fn stamp_generator(json: &mut Value) {
    let asset = json.as_object_mut().map(|o| o.entry("asset").or_insert_with(|| json!({"version": "2.0"})));
    if let Some(a) = asset.and_then(Value::as_object_mut) {
        let prev = a.get("generator").and_then(Value::as_str).unwrap_or("").to_string();
        let tag = format!("nf-web {}", env!("CARGO_PKG_VERSION"));
        if !prev.contains("nf-web") {
            let g = if prev.is_empty() { tag } else { format!("{prev}; {tag}") };
            a.insert("generator".into(), json!(g));
        }
    }
}

/// Summary of attribute bytes by kind, for reports: semantic family -> bytes (uncompressed).
pub fn attribute_bytes(doc: &Doc) -> BTreeMap<String, usize> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    let accs = arr(&doc.json, "accessors");
    let size = |a: usize| -> usize {
        accs.get(a)
            .map(|x| {
                let ct = x.get("componentType").and_then(Value::as_u64).unwrap_or(FLOAT);
                let ty = x.get("type").and_then(Value::as_str).unwrap_or("SCALAR");
                let c = x.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
                c * element_size(ct, ty).unwrap_or(4)
            })
            .unwrap_or(0)
    };
    let mut seen = BTreeSet::new();
    for m in arr(&doc.json, "meshes") {
        for p in m.get("primitives").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            for (k, a) in obj_indices(p.get("attributes")) {
                if seen.insert(a) {
                    let fam = k.split('_').next().unwrap_or(&k).to_string();
                    let fam = if fam.is_empty() { k.clone() } else { fam };
                    *out.entry(fam).or_default() += size(a);
                }
            }
            if let Some(i) = p.get("indices").and_then(Value::as_u64) {
                if seen.insert(i as usize) {
                    *out.entry("indices".into()).or_default() += size(i as usize);
                }
            }
            for t in p.get("targets").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
                for (_, a) in obj_indices(Some(t)) {
                    if seen.insert(a) {
                        *out.entry("morph targets".into()).or_default() += size(a);
                    }
                }
            }
        }
    }
    out
}
