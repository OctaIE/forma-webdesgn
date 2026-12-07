//! In-memory TrueType test font shared by nf-type and nf-ops tests (no font files in the repo).
#![allow(dead_code, reason = "each test crate uses only some helpers")]

fn be16(v: &mut Vec<u8>, x: i32) {
    v.extend_from_slice(&(x as u16).to_be_bytes());
}
fn be32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}

fn sfnt(mut tables: Vec<(&[u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|t| *t.0);
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, tables.len() as i32);
    out.extend_from_slice(&[0; 6]);
    let mut off = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        be32(&mut out, 0);
        be32(&mut out, off as u32);
        be32(&mut out, data.len() as u32);
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        off = 12 + 16 * tables.len() + body.len();
    }
    out.extend_from_slice(&body);
    out
}

/// Simple glyph from contours of (x, y, on_curve).
fn simple(contours: &[Vec<(i32, i32, bool)>]) -> Vec<u8> {
    let pts: Vec<&(i32, i32, bool)> = contours.iter().flatten().collect();
    let mut g = Vec::new();
    be16(&mut g, contours.len() as i32);
    let (x0, x1) = (pts.iter().map(|p| p.0).min().unwrap_or(0), pts.iter().map(|p| p.0).max().unwrap_or(0));
    let (y0, y1) = (pts.iter().map(|p| p.1).min().unwrap_or(0), pts.iter().map(|p| p.1).max().unwrap_or(0));
    for v in [x0, y0, x1, y1] {
        be16(&mut g, v);
    }
    let mut end = -1i32;
    for c in contours {
        end += c.len() as i32;
        be16(&mut g, end);
    }
    be16(&mut g, 0); // no instructions
    for p in &pts {
        g.push(u8::from(p.2));
    }
    let mut last = 0;
    for p in &pts {
        be16(&mut g, p.0 - last);
        last = p.0;
    }
    last = 0;
    for p in &pts {
        be16(&mut g, p.1 - last);
        last = p.1;
    }
    g
}

fn rect(x0: i32, y0: i32, x1: i32, y1: i32, cw: bool) -> Vec<(i32, i32, bool)> {
    let mut v = vec![(x0, y0, true), (x1, y0, true), (x1, y1, true), (x0, y1, true)];
    if cw {
        v.reverse();
    }
    v
}

/// Glyphs: 0 .notdef (empty), 1 'A' two overlapping squares (same direction), 2 'B' square
/// with a hole, 3 'C' = composite of A shifted 300 right, 4 'D' four off-curve points.
pub fn build(variable: bool) -> Vec<u8> {
    let glyphs: Vec<Vec<u8>> = vec![
        Vec::new(),
        simple(&[rect(0, 0, 200, 200, true), rect(100, 100, 300, 300, true)]),
        simple(&[rect(0, 0, 400, 400, true), rect(100, 100, 300, 300, false)]),
        {
            let mut g = Vec::new();
            be16(&mut g, -1);
            for v in [300, 0, 600, 300] {
                be16(&mut g, v);
            }
            be16(&mut g, 0x0001 | 0x0002 | 0x0200); // words, xy values, use my metrics
            be16(&mut g, 1);
            be16(&mut g, 300);
            be16(&mut g, 0);
            g
        },
        simple(&[vec![(0, 0, false), (0, 600, false), (600, 600, false), (600, 0, false)]]),
    ];
    let advances = [500, 400, 600, 450, 700];
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for g in &glyphs {
        be32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    be32(&mut loca, glyf.len() as u32);
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&(glyphs.len() as u16).to_be_bytes());
    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0000_5000);
    be16(&mut maxp, glyphs.len() as i32);
    let mut hmtx = Vec::new();
    for (i, a) in advances.iter().enumerate() {
        be16(&mut hmtx, *a);
        be16(&mut hmtx, [0, 0, 0, 300, 0][i]);
    }
    // cmap format 4: 'A'..'D' -> 1..4
    let mut cmap = Vec::new();
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 12);
    let mut sub = Vec::new();
    be16(&mut sub, 4);
    be16(&mut sub, 32);
    be16(&mut sub, 0);
    be16(&mut sub, 4); // segCountX2
    for v in [4, 1, 0] {
        be16(&mut sub, v);
    }
    for v in [0x44, 0xFFFF, 0, 0x41, 0xFFFF] {
        be16(&mut sub, v);
    }
    be16(&mut sub, 1 - 0x41);
    be16(&mut sub, 1);
    be16(&mut sub, 0);
    be16(&mut sub, 0);
    cmap.extend_from_slice(&sub);
    // kern: A,B = -50
    let mut kern = Vec::new();
    for v in [0, 1, 0, 20, 0x0001, 1, 6, 0, 0, 1, 2, -50] {
        be16(&mut kern, v);
    }
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"head", head),
        (b"hhea", hhea),
        (b"maxp", maxp),
        (b"hmtx", hmtx),
        (b"cmap", cmap),
        (b"loca", loca),
        (b"glyf", glyf),
        (b"kern", kern),
    ];
    if variable {
        // one axis: wght 100..400..900; glyph B: outline +20 x, advance +100 at wght 900
        let mut fvar = Vec::new();
        be32(&mut fvar, 0x0001_0000);
        for v in [16, 2, 1, 20, 1, 8] {
            be16(&mut fvar, v);
        }
        fvar.extend_from_slice(b"wght");
        for v in [100, 400, 900] {
            be32(&mut fvar, (v as u32) << 16);
        }
        be16(&mut fvar, 0);
        be16(&mut fvar, 256);
        be16(&mut fvar, 257);
        be16(&mut fvar, 0);
        be32(&mut fvar, 900 << 16);
        let mut data = Vec::new();
        be16(&mut data, 1); // one tuple, no shared points
        be16(&mut data, 10); // serialized data starts after the 10-byte header
        be16(&mut data, 0); // variationDataSize, patched below
        be16(&mut data, 0x8000);
        be16(&mut data, 16384); // peak 1.0
        let mut deltas = Vec::new();
        deltas.push(0x40 | 11);
        for i in 0..12 {
            be16(&mut deltas, if i < 8 { 20 } else if i == 9 { 100 } else { 0 });
        }
        deltas.push(0x80 | 11); // y: all zero
        let size = deltas.len();
        data[4..6].copy_from_slice(&(size as u16).to_be_bytes());
        data.extend_from_slice(&deltas);
        let n = glyphs.len();
        let mut gvar = Vec::new();
        be16(&mut gvar, 1);
        be16(&mut gvar, 0);
        be16(&mut gvar, 1);
        be16(&mut gvar, 0);
        let offsets_len = 4 * (n + 1);
        be32(&mut gvar, (20 + offsets_len) as u32);
        be16(&mut gvar, n as i32);
        be16(&mut gvar, 1);
        be32(&mut gvar, (20 + offsets_len) as u32);
        for g in 0..=n {
            be32(&mut gvar, if g <= 2 { 0 } else { data.len() as u32 });
        }
        gvar.extend_from_slice(&data);
        tables.push((b"fvar", fvar));
        tables.push((b"gvar", gvar));
    }
    sfnt(tables)
}

