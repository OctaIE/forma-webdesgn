//! Index and vertex reordering: Forsyth's linear-speed vertex cache optimisation followed by
//! vertex fetch ordering. Both are lossless (same triangles, same winding) and make the GPU
//! reuse recently shaded vertices as well as making meshopt compression more effective.

const CACHE_SIZE: usize = 32;
const CACHE_DECAY_POWER: f32 = 1.5;
const LAST_TRI_SCORE: f32 = 0.75;
const VALENCE_BOOST_SCALE: f32 = 2.0;
const VALENCE_BOOST_POWER: f32 = 0.5;

fn vertex_score(cache_pos: i32, live_tris: u32) -> f32 {
    if live_tris == 0 {
        return -1.0;
    }
    let mut score = 0.0f32;
    if cache_pos >= 0 {
        if cache_pos < 3 {
            score = LAST_TRI_SCORE;
        } else {
            let s = 1.0 - (cache_pos - 3) as f32 / (CACHE_SIZE - 3) as f32;
            score = s.powf(CACHE_DECAY_POWER);
        }
    }
    score + VALENCE_BOOST_SCALE * (live_tris as f32).powf(-VALENCE_BOOST_POWER)
}

/// Reorder triangles for post-transform vertex cache efficiency.
pub fn optimize_vertex_cache(indices: &[u32], vertex_count: usize) -> Vec<u32> {
    let tri_count = indices.len() / 3;
    if tri_count == 0 {
        return indices.to_vec();
    }
    // adjacency: vertex -> triangles
    let mut live = vec![0u32; vertex_count];
    for &v in indices {
        live[v as usize] += 1;
    }
    let mut offsets = vec![0usize; vertex_count + 1];
    for v in 0..vertex_count {
        offsets[v + 1] = offsets[v] + live[v] as usize;
    }
    let mut fill = offsets.clone();
    let mut adj = vec![0u32; indices.len()];
    for (t, tri) in indices.chunks_exact(3).enumerate() {
        for &v in tri {
            adj[fill[v as usize]] = t as u32;
            fill[v as usize] += 1;
        }
    }
    let mut cache_pos = vec![-1i32; vertex_count];
    let mut vscore: Vec<f32> = (0..vertex_count).map(|v| vertex_score(-1, live[v])).collect();
    let mut emitted = vec![false; tri_count];
    let mut tscore: Vec<f32> = indices.chunks_exact(3).map(|t| t.iter().map(|&v| vscore[v as usize]).sum()).collect();
    let mut out = Vec::with_capacity(indices.len());
    let mut cache: Vec<u32> = Vec::with_capacity(CACHE_SIZE + 3);
    let mut scan = 0usize; // fallback scan pointer for disconnected pieces
    let mut best: Option<usize> = None;
    for _ in 0..tri_count {
        let t = match best {
            Some(t) if !emitted[t] => t,
            _ => {
                // pick the best not-yet-emitted triangle from the cache neighbourhood or scan
                let mut bt = None;
                let mut bs = f32::MIN;
                for &v in &cache {
                    let v = v as usize;
                    for &tt in &adj[offsets[v]..offsets[v + 1]] {
                        let tt = tt as usize;
                        if !emitted[tt] && tscore[tt] > bs {
                            bs = tscore[tt];
                            bt = Some(tt);
                        }
                    }
                }
                match bt {
                    Some(t) => t,
                    None => {
                        while emitted[scan] {
                            scan += 1;
                        }
                        scan
                    }
                }
            }
        };
        emitted[t] = true;
        let tri = [indices[t * 3], indices[t * 3 + 1], indices[t * 3 + 2]];
        out.extend_from_slice(&tri);
        // update live counts and remove t from adjacency lists
        for &v in &tri {
            let v = v as usize;
            let live_range = offsets[v]..offsets[v] + live[v] as usize;
            if let Some(p) = adj[live_range].iter().position(|&x| x as usize == t) {
                live[v] -= 1;
                let end = offsets[v] + live[v] as usize;
                adj.swap(offsets[v] + p, end);
            }
        }
        // move tri vertices to the front of the cache
        let mut new_cache: Vec<u32> = tri.to_vec();
        for &v in &cache {
            if !tri.contains(&v) {
                new_cache.push(v);
            }
        }
        let evicted: Vec<u32> = if new_cache.len() > CACHE_SIZE { new_cache.split_off(CACHE_SIZE) } else { Vec::new() };
        cache = new_cache;
        for &v in &evicted {
            cache_pos[v as usize] = -1;
        }
        for (i, &v) in cache.iter().enumerate() {
            cache_pos[v as usize] = i as i32;
        }
        // rescore touched vertices and their live triangles
        best = None;
        let mut best_score = f32::MIN;
        for &v in cache.iter().chain(evicted.iter()) {
            let vu = v as usize;
            let ns = vertex_score(cache_pos[vu], live[vu]);
            let d = ns - vscore[vu];
            vscore[vu] = ns;
            for &tt in &adj[offsets[vu]..offsets[vu] + live[vu] as usize] {
                let tt = tt as usize;
                tscore[tt] += d;
            }
        }
        for &v in &cache {
            let vu = v as usize;
            for &tt in &adj[offsets[vu]..offsets[vu] + live[vu] as usize] {
                let tt = tt as usize;
                if !emitted[tt] && tscore[tt] > best_score {
                    best_score = tscore[tt];
                    best = Some(tt);
                }
            }
        }
    }
    out
}

/// Renumber vertices in order of first use. Returns `(new_indices, remap)` where
/// `remap[old] = new` (or `u32::MAX` for unused vertices) and the new vertex count.
pub fn optimize_vertex_fetch(indices: &[u32], vertex_count: usize) -> (Vec<u32>, Vec<u32>, usize) {
    let mut remap = vec![u32::MAX; vertex_count];
    let mut next = 0u32;
    let out = indices
        .iter()
        .map(|&v| {
            let r = &mut remap[v as usize];
            if *r == u32::MAX {
                *r = next;
                next += 1;
            }
            *r
        })
        .collect();
    (out, remap, next as usize)
}

/// Average cache miss ratio (vertices transformed per triangle) for a FIFO cache of `size`.
pub fn acmr(indices: &[u32], size: usize) -> f64 {
    let tris = indices.len() / 3;
    if tris == 0 {
        return 0.0;
    }
    let mut fifo: std::collections::VecDeque<u32> = std::collections::VecDeque::with_capacity(size);
    let mut misses = 0usize;
    for &v in indices {
        if !fifo.contains(&v) {
            misses += 1;
            if fifo.len() == size {
                fifo.pop_front();
            }
            fifo.push_back(v);
        }
    }
    misses as f64 / tris as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(n: u32) -> Vec<u32> {
        let mut idx = Vec::new();
        for y in 0..n {
            for x in 0..n {
                let a = y * (n + 1) + x;
                idx.extend_from_slice(&[a, a + 1, a + n + 2, a, a + n + 2, a + n + 1]);
            }
        }
        // shuffle triangles deterministically
        let tris: Vec<[u32; 3]> = idx.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
        let mut order: Vec<usize> = (0..tris.len()).collect();
        let mut s = 12345u64;
        for i in (1..order.len()).rev() {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, (s >> 33) as usize % (i + 1));
        }
        order.into_iter().flat_map(|i| tris[i]).collect()
    }

    #[test]
    fn cache_optimisation_keeps_triangles_and_improves_acmr() {
        let n = 50;
        let idx = grid(n);
        let vc = ((n + 1) * (n + 1)) as usize;
        let opt = optimize_vertex_cache(&idx, vc);
        let mut a: Vec<[u32; 3]> = idx.chunks(3).map(canon).collect();
        let mut b: Vec<[u32; 3]> = opt.chunks(3).map(canon).collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b, "same triangles with same winding");
        let before = acmr(&idx, 16);
        let after = acmr(&opt, 16);
        assert!(after < before * 0.5 && after < 1.0, "acmr {before} -> {after}");
    }

    fn canon(t: &[u32]) -> [u32; 3] {
        // rotate so the smallest index is first (winding preserved)
        let m = (0..3).min_by_key(|&i| t[i]).unwrap_or(0);
        [t[m], t[(m + 1) % 3], t[(m + 2) % 3]]
    }

    #[test]
    fn fetch_remap_is_first_use_order() {
        let (idx, remap, n) = optimize_vertex_fetch(&[5, 2, 9, 2, 9, 7], 10);
        assert_eq!(idx, vec![0, 1, 2, 1, 2, 3]);
        assert_eq!(n, 4);
        assert_eq!(remap[5], 0);
        assert_eq!(remap[0], u32::MAX);
    }
}
