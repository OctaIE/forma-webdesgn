//! WOFF 1.0 to sfnt, with a small zlib inflater (RFC 1950/1951).

use crate::reader::{Res, R};

struct Bits<'a> {
    d: &'a [u8],
    p: usize,
    bit: u32,
    nb: u32,
}

impl<'a> Bits<'a> {
    fn need(&mut self, n: u32) -> Res<()> {
        while self.nb < n {
            let b = *self.d.get(self.p).ok_or("compressed data truncated")? as u32;
            self.p += 1;
            self.bit |= b << self.nb;
            self.nb += 8;
        }
        Ok(())
    }
    fn get(&mut self, n: u32) -> Res<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = self.bit & ((1u32 << n) - 1);
        self.bit >>= n;
        self.nb -= n;
        Ok(v)
    }
    fn align(&mut self) {
        self.bit = 0;
        self.nb = 0;
    }
}

struct Huff {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huff {
    fn new(lengths: &[u8]) -> Huff {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut offs = [0u16; 16];
        for i in 1..16 {
            offs[i] = offs[i - 1] + counts[i - 1];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Huff { counts, symbols }
    }
    fn decode(&self, b: &mut Bits) -> Res<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.get(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return self.symbols.get((index + (code - first)) as usize).copied().ok_or_else(|| "bad huffman code".to_string());
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("bad huffman code".into())
    }
}

const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// Inflate a zlib stream.
pub fn zlib_decompress(d: &[u8], size_hint: usize) -> Res<Vec<u8>> {
    if d.len() < 2 || d[0] & 0x0F != 8 || (((d[0] as u16) << 8) | d[1] as u16) % 31 != 0 {
        return Err("not a zlib stream".into());
    }
    let mut b = Bits { d, p: 2, bit: 0, nb: 0 };
    let mut out: Vec<u8> = Vec::with_capacity(size_hint);
    loop {
        let last = b.get(1)?;
        let ty = b.get(2)?;
        match ty {
            0 => {
                b.align();
                let mut r = R::at(d, b.p);
                let len = r.u8()? as usize | (r.u8()? as usize) << 8;
                r.skip(2);
                out.extend_from_slice(r.bytes(len)?);
                b.p = r.p;
            }
            1 | 2 => {
                let (lit, dist) = if ty == 1 {
                    let mut l = [0u8; 288];
                    for (i, v) in l.iter_mut().enumerate() {
                        *v = match i {
                            0..=143 => 8,
                            144..=255 => 9,
                            256..=279 => 7,
                            _ => 8,
                        };
                    }
                    (Huff::new(&l), Huff::new(&[5u8; 30]))
                } else {
                    let hlit = b.get(5)? as usize + 257;
                    let hdist = b.get(5)? as usize + 1;
                    let hclen = b.get(4)? as usize + 4;
                    const ORD: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                    let mut cl = [0u8; 19];
                    for &o in ORD.iter().take(hclen) {
                        cl[o] = b.get(3)? as u8;
                    }
                    let ch = Huff::new(&cl);
                    let mut lens = Vec::with_capacity(hlit + hdist);
                    while lens.len() < hlit + hdist {
                        let s = ch.decode(&mut b)?;
                        match s {
                            0..=15 => lens.push(s as u8),
                            16 => {
                                let prev = *lens.last().ok_or("bad code lengths")?;
                                for _ in 0..3 + b.get(2)? {
                                    lens.push(prev);
                                }
                            }
                            17 => lens.extend(std::iter::repeat_n(0, 3 + b.get(3)? as usize)),
                            _ => lens.extend(std::iter::repeat_n(0, 11 + b.get(7)? as usize)),
                        }
                    }
                    (Huff::new(&lens[..hlit]), Huff::new(&lens[hlit..hlit + hdist]))
                };
                loop {
                    let s = lit.decode(&mut b)? as usize;
                    if s < 256 {
                        out.push(s as u8);
                    } else if s == 256 {
                        break;
                    } else {
                        let k = s - 257;
                        if k >= 29 {
                            return Err("bad length code".into());
                        }
                        let len = LBASE[k] as usize + b.get(LEXT[k] as u32)? as usize;
                        let ds = dist.decode(&mut b)? as usize;
                        if ds >= 30 {
                            return Err("bad distance code".into());
                        }
                        let dd = DBASE[ds] as usize + b.get(DEXT[ds] as u32)? as usize;
                        if dd > out.len() {
                            return Err("distance too far back".into());
                        }
                        let start = out.len() - dd;
                        for j in 0..len {
                            out.push(out[start + j]);
                        }
                    }
                }
            }
            _ => return Err("bad deflate block type".into()),
        }
        if last == 1 {
            break;
        }
    }
    Ok(out)
}

/// Convert a WOFF 1.0 file to a plain sfnt (TTF/OTF) byte vector.
pub fn decode_woff(d: &[u8]) -> Res<Vec<u8>> {
    let mut r = R::new(d);
    r.skip(4);
    let flavor = r.u32()?;
    r.skip(4);
    let n = r.u16()? as usize;
    let mut out = Vec::new();
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    let mut es = 0u16;
    while (1usize << (es + 1)) <= n {
        es += 1;
    }
    let sr = (1u16 << es) * 16;
    out.extend_from_slice(&sr.to_be_bytes());
    out.extend_from_slice(&es.to_be_bytes());
    out.extend_from_slice(&((n as u16) * 16 - sr).to_be_bytes());
    let mut r = R::at(d, 44);
    let mut entries = Vec::with_capacity(n);
    for _ in 0..n {
        let tag = r.tag()?;
        let off = r.u32()? as usize;
        let clen = r.u32()? as usize;
        let olen = r.u32()? as usize;
        let csum = r.u32()?;
        entries.push((tag, off, clen, olen, csum));
    }
    let mut data_at = 12 + 16 * n;
    let mut body = Vec::new();
    for (tag, off, clen, olen, csum) in &entries {
        let src = d.get(*off..off + clen).ok_or("WOFF table outside the file")?;
        let tbl = if clen < olen { zlib_decompress(src, *olen)? } else { src.to_vec() };
        if tbl.len() != *olen {
            return Err("WOFF table has the wrong decompressed size".into());
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&csum.to_be_bytes());
        out.extend_from_slice(&(data_at as u32).to_be_bytes());
        out.extend_from_slice(&(*olen as u32).to_be_bytes());
        body.extend_from_slice(&tbl);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        data_at = 12 + 16 * n + body.len();
    }
    out.extend_from_slice(&body);
    Ok(out)
}
