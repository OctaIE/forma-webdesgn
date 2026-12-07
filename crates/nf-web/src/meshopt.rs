//! Pure-Rust implementation of the meshoptimizer buffer codecs used by glTF's
//! `EXT_meshopt_compression` (vertex codec v0/v1 decode, v0 encode; index codec v1;
//! index sequence codec v1; decode filters).
//!
//! The format follows the public specification and the reference decoder shipped with
//! meshoptimizer (MIT). Writing it in Rust keeps `nf-web` free of C++ build dependencies,
//! so it can also run in WebAssembly or a Worker (book chapter 9.4).

const VERTEX_HEADER: u8 = 0xa0;
const INDEX_HEADER: u8 = 0xe0;
const SEQUENCE_HEADER: u8 = 0xd0;
const BYTE_GROUP: usize = 16;
const BLOCK_BYTES: usize = 8192;
const BLOCK_MAX: usize = 256;
const TAIL_V0: usize = 32;

fn vertex_block_size(stride: usize) -> usize {
    ((BLOCK_BYTES / stride) & !(BYTE_GROUP - 1)).min(BLOCK_MAX)
}

#[inline]
fn zigzag8(v: u8) -> u8 {
    (((v as i8) >> 7) as u8) ^ (v << 1)
}

#[inline]
fn unzigzag8(v: u8) -> u8 {
    (v >> 1) ^ (0u8.wrapping_sub(v & 1))
}

/// Size of a 16-byte group encoded with `bits` per value (0, 2, 4, 8).
fn group_size(group: &[u8], bits: u32) -> usize {
    match bits {
        0 => {
            if group.iter().all(|&b| b == 0) {
                0
            } else {
                usize::MAX
            }
        }
        8 => BYTE_GROUP,
        _ => {
            let sentinel = (1u32 << bits) - 1;
            let packed = BYTE_GROUP * bits as usize / 8;
            packed + group.iter().filter(|&&b| b as u32 >= sentinel).count()
        }
    }
}

fn encode_group(out: &mut Vec<u8>, group: &[u8], bits: u32) {
    match bits {
        0 => {}
        8 => out.extend_from_slice(group),
        _ => {
            let sentinel = (1u8 << bits) - 1;
            let per_byte = 8 / bits as usize;
            let mut extra = Vec::new();
            for chunk in group.chunks(per_byte) {
                let mut byte = 0u8;
                for &v in chunk {
                    let enc = if v >= sentinel {
                        extra.push(v);
                        sentinel
                    } else {
                        v
                    };
                    byte = (byte << bits) | enc;
                }
                out.push(byte);
            }
            out.extend_from_slice(&extra);
        }
    }
}

fn encode_bytes(out: &mut Vec<u8>, buffer: &[u8]) {
    debug_assert!(buffer.len() % BYTE_GROUP == 0);
    let groups = buffer.len() / BYTE_GROUP;
    let header_at = out.len();
    out.resize(header_at + groups.div_ceil(4), 0);
    for g in 0..groups {
        let group = &buffer[g * BYTE_GROUP..(g + 1) * BYTE_GROUP];
        let (mut best_mode, mut best_size) = (3u8, BYTE_GROUP);
        for (mode, bits) in [(0u8, 0u32), (1, 2), (2, 4)] {
            let size = group_size(group, bits);
            if size < best_size {
                best_mode = mode;
                best_size = size;
            }
        }
        out[header_at + g / 4] |= best_mode << ((g % 4) * 2);
        encode_group(out, group, [0, 2, 4, 8][best_mode as usize]);
    }
}

/// Encode a vertex buffer (`count * stride` bytes, `stride % 4 == 0`, `stride <= 256`)
/// with the v0 vertex codec. Works best after vertex reordering and quantization.
pub fn encode_vertex_buffer(data: &[u8], count: usize, stride: usize) -> Result<Vec<u8>, String> {
    if stride == 0 || stride > 256 || stride % 4 != 0 {
        return Err(format!("meshopt vertex stride must be a multiple of 4 in 4..=256 (got {stride})"));
    }
    if data.len() != count * stride {
        return Err("meshopt vertex data length mismatch".into());
    }
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    out.push(VERTEX_HEADER);
    let mut last = vec![0u8; stride];
    if count > 0 {
        last.copy_from_slice(&data[..stride]);
    }
    let first = last.clone();
    let block = vertex_block_size(stride);
    let mut buf = vec![0u8; BLOCK_MAX];
    let mut offset = 0;
    while offset < count {
        let n = block.min(count - offset);
        let aligned = n.div_ceil(BYTE_GROUP) * BYTE_GROUP;
        for k in 0..stride {
            let mut p = last[k];
            for i in 0..n {
                let v = data[(offset + i) * stride + k];
                buf[i] = zigzag8(v.wrapping_sub(p));
                p = v;
            }
            buf[n..aligned].fill(0);
            encode_bytes(&mut out, &buf[..aligned]);
        }
        last.copy_from_slice(&data[(offset + n - 1) * stride..(offset + n) * stride]);
        offset += n;
    }
    if stride < TAIL_V0 {
        out.resize(out.len() + TAIL_V0 - stride, 0);
    }
    out.extend_from_slice(&first);
    Ok(out)
}

/// Decode a vertex buffer encoded with codec v0 or v1.
pub fn decode_vertex_buffer(src: &[u8], count: usize, stride: usize) -> Result<Vec<u8>, String> {
    if stride == 0 || stride > 256 || stride % 4 != 0 {
        return Err(format!("bad vertex stride {stride}"));
    }
    let header = *src.first().ok_or("empty meshopt vertex stream")?;
    if header & 0xf0 != VERTEX_HEADER {
        return Err(format!("not a meshopt vertex stream (header {header:#x})"));
    }
    let version = header & 0x0f;
    if version > 1 {
        return Err(format!("unsupported meshopt vertex codec version {version}"));
    }
    let tail = if version == 0 { stride } else { stride + stride / 4 };
    if src.len() < 1 + tail {
        return Err("truncated meshopt vertex stream".into());
    }
    let tail_at = src.len() - tail;
    let mut last = src[tail_at..tail_at + stride].to_vec();
    let channels = if version == 0 { Vec::new() } else { src[tail_at + stride..tail_at + tail].to_vec() };
    let modes: [[u32; 4]; 3] = [[0, 2, 4, 8], [0, 1, 2, 4], [1, 2, 4, 8]];
    let max_block = ((0x2000 / stride) & !0x0f).min(0x100);
    let mut out = vec![0u8; count * stride];
    let mut deltas = vec![0u8; max_block * stride];
    let mut s = 1usize;
    let rd = |i: usize| -> Result<u8, String> { src.get(i).copied().ok_or_else(|| "truncated meshopt vertex stream".to_string()) };
    let mut base = 0;
    while base < count {
        let n = (count - base).min(max_block);
        let groups = n.div_ceil(16);
        let header_bytes = groups.div_ceil(4);
        let control_at = s;
        if version == 1 {
            s += stride / 4;
        }
        deltas.fill(0);
        for byte in 0..stride {
            let dbase = byte * n;
            let control = if version == 0 { 0 } else { (rd(control_at + byte / 4)? >> ((byte & 3) * 2)) & 3 };
            if control == 2 {
                continue;
            } else if control == 3 {
                for e in 0..n {
                    deltas[dbase + e] = rd(s + e)?;
                }
                s += n;
                continue;
            }
            let hdr = s;
            s += header_bytes;
            for g in 0..groups {
                let mode = (rd(hdr + g / 4)? >> ((g & 3) * 2)) & 3;
                let bits = modes[if version == 0 { 0 } else { control as usize + 1 }][mode as usize];
                let doff = dbase + g * 16;
                let m_count = 16.min(n.saturating_sub(g * 16));
                let mut put = |m: usize, v: u8| {
                    if m < m_count {
                        deltas[doff + m] = v;
                    }
                };
                match bits {
                    0 => {}
                    8 => {
                        for m in 0..16 {
                            put(m, rd(s + m)?);
                        }
                        s += 16;
                    }
                    1 | 2 | 4 => {
                        let packed = s;
                        s += 16 * bits as usize / 8;
                        let sentinel = (1u32 << bits) - 1;
                        for m in 0..16 {
                            let v = if bits == 1 {
                                (rd(packed + m / 8)? >> (m & 7)) & 1
                            } else if bits == 2 {
                                (rd(packed + m / 4)? >> (6 - (m & 3) * 2)) & 3
                            } else {
                                (rd(packed + m / 2)? >> (4 - (m & 1) * 4)) & 0x0f
                            };
                            let v = if v as u32 == sentinel {
                                let x = rd(s)?;
                                s += 1;
                                x
                            } else {
                                v
                            };
                            put(m, v);
                        }
                    }
                    _ => return Err("bad meshopt group mode".into()),
                }
            }
        }
        for e in 0..n {
            let dst = (base + e) * stride;
            let mut bg = 0;
            while bg < stride {
                let cm = if version == 0 { 0 } else { channels[bg / 4] & 3 };
                match cm {
                    0 => {
                        for b in bg..bg + 4 {
                            let v = last[b].wrapping_add(unzigzag8(deltas[b * n + e]));
                            last[b] = v;
                            out[dst + b] = v;
                        }
                    }
                    1 => {
                        for b in (bg..bg + 4).step_by(2) {
                            let d = deltas[b * n + e] as u16 | ((deltas[(b + 1) * n + e] as u16) << 8);
                            let d = (d >> 1) ^ 0u16.wrapping_sub(d & 1);
                            let t = (last[b] as u16 | ((last[b + 1] as u16) << 8)).wrapping_add(d);
                            last[b] = t as u8;
                            last[b + 1] = (t >> 8) as u8;
                            out[dst + b] = t as u8;
                            out[dst + b + 1] = (t >> 8) as u8;
                        }
                    }
                    2 => {
                        let d = u32::from_le_bytes([
                            deltas[bg * n + e],
                            deltas[(bg + 1) * n + e],
                            deltas[(bg + 2) * n + e],
                            deltas[(bg + 3) * n + e],
                        ]);
                        let rot = (channels[bg / 4] >> 4) as u32;
                        let t = u32::from_le_bytes([last[bg], last[bg + 1], last[bg + 2], last[bg + 3]]) ^ d.rotate_right(rot);
                        let tb = t.to_le_bytes();
                        last[bg..bg + 4].copy_from_slice(&tb);
                        out[dst + bg..dst + bg + 4].copy_from_slice(&tb);
                    }
                    _ => return Err("bad meshopt channel mode".into()),
                }
                bg += 4;
            }
        }
        base += n;
    }
    let tail_padded = tail.max(if version == 0 { 32 } else { 24 });
    if s + tail_padded != src.len() {
        return Err(format!("meshopt vertex stream size mismatch ({} != {})", s + tail_padded, src.len()));
    }
    Ok(out)
}

/// The aux-code table written at the end of every index stream (the decoder reads it back
/// from the stream, so any table without 0xF nibbles and with a leading 0 is valid).
const DEFAULT_CODEAUX: [u8; 16] = [
    0x00, 0x76, 0x87, 0x56, 0x67, 0x78, 0xa9, 0x86, 0x65, 0x89, 0x68, 0x98, 0x01, 0x69, 0x00, 0x00,
];

fn push_vbyte(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn encode_index(out: &mut Vec<u8>, index: u32, last: u32) {
    let d = index.wrapping_sub(last);
    push_vbyte(out, (d << 1) ^ (((d as i32) >> 31) as u32));
}

struct Fifos {
    edges: [(u32, u32); 16],
    edge_off: usize,
    verts: [u32; 16],
    vert_off: usize,
}

impl Fifos {
    fn new() -> Self {
        Self { edges: [(u32::MAX, u32::MAX); 16], edge_off: 0, verts: [u32::MAX; 16], vert_off: 0 }
    }
    fn get_edge(&self, a: u32, b: u32, c: u32) -> Option<(usize, usize)> {
        for i in 0..16 {
            let (e0, e1) = self.edges[(self.edge_off + 15 - i) & 15];
            if e0 == a && e1 == b {
                return Some((i, 0));
            }
            if e0 == b && e1 == c {
                return Some((i, 1));
            }
            if e0 == c && e1 == a {
                return Some((i, 2));
            }
        }
        None
    }
    fn push_edge(&mut self, a: u32, b: u32) {
        self.edges[self.edge_off] = (a, b);
        self.edge_off = (self.edge_off + 1) & 15;
    }
    fn get_vert(&self, v: u32) -> Option<usize> {
        (0..16).find(|&i| self.verts[(self.vert_off + 15 - i) & 15] == v)
    }
    fn push_vert(&mut self, v: u32) {
        self.verts[self.vert_off] = v;
        self.vert_off = (self.vert_off + 1) & 15;
    }
}

const TRI_ORDER: [[usize; 3]; 3] = [[0, 1, 2], [1, 2, 0], [2, 0, 1]];

fn encode_index_buffer_with_table(indices: &[u32], table: &[u8; 16], histogram: &mut [u32; 256]) -> Vec<u8> {
    let tri_count = indices.len() / 3;
    let mut code = Vec::with_capacity(tri_count + 1);
    code.push(INDEX_HEADER | 1);
    let mut data = Vec::with_capacity(tri_count * 2);
    let mut f = Fifos::new();
    let (mut next, mut last) = (0u32, 0u32);
    const FECMAX: usize = 13;
    for t in indices.chunks_exact(3) {
        let fer = f.get_edge(t[0], t[1], t[2]);
        if let Some((fe, rot)) = fer.filter(|(fe, _)| *fe < 15) {
            let o = TRI_ORDER[rot];
            let (a, b, c) = (t[o[0]], t[o[1]], t[o[2]]);
            let fc = f.get_vert(c);
            let mut fec = match fc {
                Some(i) if (1..FECMAX).contains(&i) => i,
                _ if c == next => {
                    next += 1;
                    0
                }
                _ => 15,
            };
            if fec == 15 {
                if c.wrapping_add(1) == last {
                    fec = 13;
                    last = c;
                } else if c == last.wrapping_add(1) {
                    fec = 14;
                    last = c;
                }
            }
            code.push(((fe as u8) << 4) | fec as u8);
            if fec == 15 {
                encode_index(&mut data, c, last);
                last = c;
            }
            if fec == 0 || fec >= FECMAX {
                f.push_vert(c);
            }
            f.push_edge(c, b);
            f.push_edge(a, c);
        } else {
            let rot = if t[1] == next {
                1
            } else if t[2] == next {
                2
            } else {
                0
            };
            let o = TRI_ORDER[rot];
            let (a, b, c) = (t[o[0]], t[o[1]], t[o[2]]);
            let mut reset = false;
            if a == 0 && b == 1 && c == 2 && next > 0 {
                reset = true;
                next = 0;
                f.verts = [u32::MAX; 16];
            }
            let fb = f.get_vert(b);
            let fc = f.get_vert(c);
            let fea = if a == next {
                next += 1;
                0u8
            } else {
                15
            };
            let feb = match fb {
                Some(i) if i < 14 => i as u8 + 1,
                _ if b == next => {
                    next += 1;
                    0
                }
                _ => 15,
            };
            let fec = match fc {
                Some(i) if i < 14 => i as u8 + 1,
                _ if c == next => {
                    next += 1;
                    0
                }
                _ => 15,
            };
            let codeaux = (feb << 4) | fec;
            histogram[codeaux as usize] += 1;
            let ti = table[..14].iter().position(|&x| x == codeaux);
            match ti {
                Some(i) if fea == 0 && !reset => code.push(0xf0 | i as u8),
                _ => {
                    code.push(0xf0 | 14 | fea);
                    data.push(codeaux);
                }
            }
            if fea == 15 {
                encode_index(&mut data, a, last);
                last = a;
            }
            if feb == 15 {
                encode_index(&mut data, b, last);
                last = b;
            }
            if fec == 15 {
                encode_index(&mut data, c, last);
                last = c;
            }
            if fea == 0 || fea == 15 {
                f.push_vert(a);
            }
            if feb == 0 || feb == 15 {
                f.push_vert(b);
            }
            if fec == 0 || fec == 15 {
                f.push_vert(c);
            }
            f.push_edge(b, a);
            f.push_edge(c, b);
            f.push_edge(a, c);
        }
    }
    code.extend_from_slice(&data);
    code.extend_from_slice(table);
    code
}

/// Encode a triangle-list index buffer with the v1 index codec. Two passes: the second uses
/// an aux-code table tuned to this mesh's own symbol frequencies.
pub fn encode_index_buffer(indices: &[u32]) -> Result<Vec<u8>, String> {
    if indices.len() % 3 != 0 {
        return Err("meshopt index codec needs a triangle list (count % 3 == 0)".into());
    }
    let mut hist = [0u32; 256];
    let first = encode_index_buffer_with_table(indices, &DEFAULT_CODEAUX, &mut hist);
    // Most frequent codes without a 0xF nibble; 0x00 must stay at slot 0.
    let mut cands: Vec<(u32, u8)> = (1..=255u8)
        .filter(|&c| c & 0x0f != 0x0f && c >> 4 != 0x0f)
        .map(|c| (hist[c as usize], c))
        .filter(|(n, _)| *n > 0)
        .collect();
    cands.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut table = [0u8; 16];
    for (i, (_, c)) in cands.iter().take(13).enumerate() {
        table[i + 1] = *c;
    }
    let mut scratch = [0u32; 256];
    let second = encode_index_buffer_with_table(indices, &table, &mut scratch);
    Ok(if second.len() < first.len() { second } else { first })
}

/// Decode a v1 triangle index stream to `u32` indices.
pub fn decode_index_buffer(src: &[u8], count: usize) -> Result<Vec<u32>, String> {
    if src.first().copied() != Some(INDEX_HEADER | 1) {
        return Err("not a meshopt v1 index stream".into());
    }
    if count % 3 != 0 || src.len() < 1 + count / 3 + 16 {
        return Err("truncated meshopt index stream".into());
    }
    let tri = count / 3;
    let mut code = 1usize;
    let mut data = 1 + tri;
    let aux = src.len() - 16;
    let mut out = Vec::with_capacity(count);
    let (mut next, mut last) = (0u32, 0u32);
    let mut edges = [0u32; 32];
    let mut verts = [0u32; 16];
    fn push<const N: usize>(f: &mut [u32; N], v: u32) {
        f.copy_within(0..N - 1, 1);
        f[0] = v;
    }
    let rd = |i: usize| -> Result<u8, String> { src.get(i).copied().ok_or_else(|| "truncated meshopt index stream".to_string()) };
    let leb = |data: &mut usize| -> Result<u32, String> {
        let mut n = 0u32;
        let mut shift = 0;
        loop {
            let b = rd(*data)?;
            *data += 1;
            n |= ((b & 0x7f) as u32).wrapping_shl(shift);
            if b < 0x80 {
                return Ok(n);
            }
            shift += 7;
            if shift > 35 {
                return Err("bad varint in meshopt index stream".into());
            }
        }
    };
    let dez = |v: u32| -> u32 { if v & 1 != 0 { !(v >> 1) } else { v >> 1 } };
    for _ in 0..tri {
        let c0 = rd(code)?;
        code += 1;
        let (b0, b1) = (c0 >> 4, c0 & 0x0f);
        if b0 < 15 {
            let a = edges[(b0 as usize) * 2];
            let b = edges[(b0 as usize) * 2 + 1];
            let c = match b1 {
                0 => {
                    let c = next;
                    next += 1;
                    push(&mut verts, c);
                    c
                }
                1..=12 => verts[b1 as usize],
                13 => {
                    last = last.wrapping_sub(1);
                    push(&mut verts, last);
                    last
                }
                14 => {
                    last = last.wrapping_add(1);
                    push(&mut verts, last);
                    last
                }
                _ => {
                    last = last.wrapping_add(dez(leb(&mut data)?));
                    push(&mut verts, last);
                    last
                }
            };
            push(&mut edges, b);
            push(&mut edges, c);
            push(&mut edges, c);
            push(&mut edges, a);
            out.extend_from_slice(&[a, b, c]);
        } else {
            let (a, b, c);
            if b1 < 14 {
                let e = rd(aux + b1 as usize)?;
                let (z, w) = (e >> 4, e & 0x0f);
                a = next;
                next += 1;
                b = if z == 0 {
                    next += 1;
                    next - 1
                } else {
                    verts[z as usize - 1]
                };
                c = if w == 0 {
                    next += 1;
                    next - 1
                } else {
                    verts[w as usize - 1]
                };
                push(&mut verts, a);
                if z == 0 {
                    push(&mut verts, b);
                }
                if w == 0 {
                    push(&mut verts, c);
                }
            } else {
                let e = rd(data)?;
                data += 1;
                if e == 0 {
                    next = 0;
                }
                let (z, w) = (e >> 4, e & 0x0f);
                a = if b1 == 14 {
                    next += 1;
                    next - 1
                } else {
                    last = last.wrapping_add(dez(leb(&mut data)?));
                    last
                };
                b = match z {
                    0 => {
                        next += 1;
                        next - 1
                    }
                    15 => {
                        last = last.wrapping_add(dez(leb(&mut data)?));
                        last
                    }
                    _ => verts[z as usize - 1],
                };
                c = match w {
                    0 => {
                        next += 1;
                        next - 1
                    }
                    15 => {
                        last = last.wrapping_add(dez(leb(&mut data)?));
                        last
                    }
                    _ => verts[w as usize - 1],
                };
                push(&mut verts, a);
                if z == 0 || z == 15 {
                    push(&mut verts, b);
                }
                if w == 0 || w == 15 {
                    push(&mut verts, c);
                }
            }
            push(&mut edges, a);
            push(&mut edges, b);
            push(&mut edges, b);
            push(&mut edges, c);
            push(&mut edges, c);
            push(&mut edges, a);
            out.extend_from_slice(&[a, b, c]);
        }
    }
    Ok(out)
}

/// Encode an arbitrary index sequence (points, lines, strips) with the sequence codec.
pub fn encode_index_sequence(indices: &[u32]) -> Vec<u8> {
    let mut out = vec![SEQUENCE_HEADER | 1];
    let mut last = [0u32; 2];
    let mut current = 0usize;
    for &v in indices {
        // Pick the base closer to v (two interleaved "last" values help strips/lines).
        let d0 = v.wrapping_sub(last[0]) as i32;
        let d1 = v.wrapping_sub(last[1]) as i32;
        let cand = if d1.unsigned_abs() < d0.unsigned_abs() { 1 } else { 0 };
        let _ = current;
        let d = v.wrapping_sub(last[cand]);
        let zz = (d << 1) ^ (((d as i32) >> 31) as u32);
        push_vbyte(&mut out, (zz << 1) | cand as u32);
        last[cand] = v;
        current = cand;
    }
    out.extend_from_slice(&[0u8; 4]);
    out
}

/// Decode an index sequence stream.
pub fn decode_index_sequence(src: &[u8], count: usize) -> Result<Vec<u32>, String> {
    if src.first().copied() != Some(SEQUENCE_HEADER | 1) {
        return Err("not a meshopt v1 index sequence".into());
    }
    let mut p = 1usize;
    let mut last = [0u32; 2];
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let mut n = 0u32;
        let mut shift = 0u32;
        loop {
            let b = *src.get(p).ok_or("truncated meshopt index sequence")?;
            p += 1;
            n |= ((b & 0x7f) as u32).wrapping_shl(shift);
            if b < 0x80 {
                break;
            }
            shift += 7;
        }
        let which = (n & 1) as usize;
        let v = n >> 1;
        let d = if v & 1 != 0 { !(v >> 1) } else { v >> 1 };
        last[which] = last[which].wrapping_add(d);
        out.push(last[which]);
    }
    Ok(out)
}

/// Decode one `EXT_meshopt_compression` buffer view to raw (uncompressed, filtered) bytes.
pub fn decode_gltf_buffer(src: &[u8], count: usize, stride: usize, mode: &str, filter: &str) -> Result<Vec<u8>, String> {
    let mut out = match mode {
        "ATTRIBUTES" => decode_vertex_buffer(src, count, stride)?,
        "TRIANGLES" | "INDICES" => {
            let idx = if mode == "TRIANGLES" { decode_index_buffer(src, count)? } else { decode_index_sequence(src, count)? };
            let mut o = Vec::with_capacity(count * stride);
            for v in idx {
                match stride {
                    2 => o.extend_from_slice(&(v as u16).to_le_bytes()),
                    4 => o.extend_from_slice(&v.to_le_bytes()),
                    _ => return Err(format!("bad index stride {stride}")),
                }
            }
            o
        }
        other => return Err(format!("unknown meshopt mode {other}")),
    };
    apply_filter(&mut out, count, stride, filter)?;
    Ok(out)
}

fn apply_filter(data: &mut [u8], count: usize, stride: usize, filter: &str) -> Result<(), String> {
    match filter {
        "NONE" | "" => Ok(()),
        "OCTAHEDRAL" => {
            if stride != 4 && stride != 8 {
                return Err("OCTAHEDRAL filter needs stride 4 or 8".into());
            }
            let two = stride == 8;
            let max = if two { 32767.0 } else { 127.0 };
            for i in 0..count {
                let rd = |d: &[u8], k: usize| -> f64 {
                    if two {
                        i16::from_le_bytes([d[i * 8 + k * 2], d[i * 8 + k * 2 + 1]]) as f64
                    } else {
                        d[i * 4 + k] as i8 as f64
                    }
                };
                let one = rd(data, 2);
                let mut x = rd(data, 0) / one;
                let mut y = rd(data, 1) / one;
                let z = 1.0 - x.abs() - y.abs();
                let t = (-z).max(0.0);
                x -= if x >= 0.0 { t } else { -t };
                y -= if y >= 0.0 { t } else { -t };
                let h = max / (x * x + y * y + z * z).sqrt();
                for (k, v) in [x, y, z].into_iter().enumerate() {
                    let q = (v * h).round();
                    if two {
                        data[i * 8 + k * 2..i * 8 + k * 2 + 2].copy_from_slice(&(q as i16).to_le_bytes());
                    } else {
                        data[i * 4 + k] = q as i8 as u8;
                    }
                }
            }
            Ok(())
        }
        "QUATERNION" => {
            if stride != 8 {
                return Err("QUATERNION filter needs stride 8".into());
            }
            for i in 0..count {
                let g = |k: usize| i16::from_le_bytes([data[i * 8 + k * 2], data[i * 8 + k * 2 + 1]]);
                let iw = g(3);
                let maxc = (iw & 3) as usize;
                let s = std::f64::consts::FRAC_1_SQRT_2 / ((iw | 3) as f64);
                let x = g(0) as f64 * s;
                let y = g(1) as f64 * s;
                let z = g(2) as f64 * s;
                let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
                let mut q = [0i16; 4];
                q[(maxc + 1) % 4] = (x * 32767.0).round() as i16;
                q[(maxc + 2) % 4] = (y * 32767.0).round() as i16;
                q[(maxc + 3) % 4] = (z * 32767.0).round() as i16;
                q[maxc] = (w * 32767.0).round() as i16;
                for (k, v) in q.iter().enumerate() {
                    data[i * 8 + k * 2..i * 8 + k * 2 + 2].copy_from_slice(&v.to_le_bytes());
                }
            }
            Ok(())
        }
        "EXPONENTIAL" => {
            for c in data.chunks_exact_mut(4) {
                let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                let e = v >> 24;
                let m = (v << 8) >> 8;
                let f = (2.0f64).powi(e) * m as f64;
                c.copy_from_slice(&(f as f32).to_le_bytes());
            }
            Ok(())
        }
        "COLOR" => {
            if stride != 4 && stride != 8 {
                return Err("COLOR filter needs stride 4 or 8".into());
            }
            let two = stride == 8;
            let max_int = ((1u32 << (stride * 2)) - 1) as f64;
            for i in 0..count {
                let (y, co, cg, ai) = if two {
                    let g = |k: usize| [data[i * 8 + k * 2], data[i * 8 + k * 2 + 1]];
                    (
                        u16::from_le_bytes(g(0)) as i32,
                        i16::from_le_bytes(g(1)) as i32,
                        i16::from_le_bytes(g(2)) as i32,
                        u16::from_le_bytes(g(3)) as u32,
                    )
                } else {
                    (data[i * 4] as i32, data[i * 4 + 1] as i8 as i32, data[i * 4 + 2] as i8 as i32, data[i * 4 + 3] as u32)
                };
                let abit = 31 - ai.max(1).leading_zeros() as i32;
                let as_ = ((1u32 << (abit + 1)) - 1) as i32;
                let r = y + co - cg;
                let g = y + cg;
                let b = y - co - cg;
                let mut a = (ai as i32) & (as_ >> 1);
                a = (a << 1) | (a & 1);
                let ss = max_int / as_ as f64;
                let vals = [r, g, b, a].map(|v| (v as f64 * ss).round());
                for (k, v) in vals.iter().enumerate() {
                    if two {
                        data[i * 8 + k * 2..i * 8 + k * 2 + 2].copy_from_slice(&(*v as u16).to_le_bytes());
                    } else {
                        data[i * 4 + k] = *v as u8;
                    }
                }
            }
            Ok(())
        }
        other => Err(format!("unknown meshopt filter {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> u32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*seed >> 33) as u32
    }

    #[test]
    fn vertex_roundtrip_various_strides_and_counts() {
        let mut seed = 7u64;
        for &stride in &[4usize, 8, 12, 16, 32, 64] {
            for &count in &[0usize, 1, 15, 16, 17, 255, 256, 257, 1000, 3000] {
                let mut data = vec![0u8; count * stride];
                for (i, b) in data.iter_mut().enumerate() {
                    // smooth-ish data with noise, like real attributes
                    *b = ((i / stride) as u32 * 3 + (lcg(&mut seed) % 5)) as u8;
                }
                let enc = encode_vertex_buffer(&data, count, stride).unwrap();
                let dec = decode_vertex_buffer(&enc, count, stride).unwrap();
                assert_eq!(dec, data, "stride {stride} count {count}");
            }
        }
    }

    /// The triangle codec may rotate a triangle's vertices (winding is preserved).
    fn same_triangles(a: &[u32], b: &[u32]) -> bool {
        let canon = |t: &[u32]| {
            let m = (0..3).min_by_key(|&i| (t[i], t[(i + 1) % 3])).unwrap_or(0);
            [t[m], t[(m + 1) % 3], t[(m + 2) % 3]]
        };
        a.len() == b.len() && a.chunks(3).zip(b.chunks(3)).all(|(x, y)| canon(x) == canon(y))
    }

    #[test]
    fn index_roundtrip_grid_and_random() {
        // a grid mesh: lots of shared edges
        let n = 40u32;
        let mut idx = Vec::new();
        for y in 0..n {
            for x in 0..n {
                let a = y * (n + 1) + x;
                let b = a + 1;
                let c = a + n + 1;
                let d = c + 1;
                idx.extend_from_slice(&[a, b, d, a, d, c]);
            }
        }
        let enc = encode_index_buffer(&idx).unwrap();
        assert!(enc.len() < idx.len(), "grid should compress well: {} vs {}", enc.len(), idx.len() * 4);
        assert!(same_triangles(&decode_index_buffer(&enc, idx.len()).unwrap(), &idx));
        let mut seed = 3u64;
        let rnd: Vec<u32> = (0..3000).map(|_| lcg(&mut seed) % 500).collect();
        let enc = encode_index_buffer(&rnd).unwrap();
        assert!(same_triangles(&decode_index_buffer(&enc, rnd.len()).unwrap(), &rnd));
        // restart at 0,1,2 after other vertices exercises the reset code
        let mut r = vec![0, 1, 2, 2, 1, 3, 4, 5, 6, 0, 1, 2, 7, 8, 9];
        r.extend_from_slice(&[0, 1, 2]);
        let enc = encode_index_buffer(&r).unwrap();
        assert!(same_triangles(&decode_index_buffer(&enc, r.len()).unwrap(), &r));
    }

    #[test]
    fn sequence_roundtrip() {
        let mut seed = 9u64;
        let s: Vec<u32> = (0..500).map(|i| if i % 2 == 0 { i } else { lcg(&mut seed) % 100_000 }).collect();
        let enc = encode_index_sequence(&s);
        assert_eq!(decode_index_sequence(&enc, s.len()).unwrap(), s);
    }
}
