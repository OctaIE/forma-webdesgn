// Verify that a packed GLB (nf pack) draws the same geometry as the original, using three.js's
// own GLTFLoader and meshopt decoder — the code a page actually runs.
//
//   THREE_ROOT=/path/to/node_modules/three node scripts/nf/verify-glb.mjs original.glb packed.glb
//
// Compares world-space geometry per object (nearest named node, `_mesh` suffix ignored):
// triangle count, surface area, signed volume (catches flipped winding), bounds, mean UV and
// mean normal. Exits 1 when anything differs by more than the tolerances below.
// Geometry may move by up to TOL_M world metres (nf pack's default position tolerance is 0.5 mm);
// override with TOL_MM=... when packing with a different --pos-tol-mm.
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import path from 'node:path';

const root = process.env.THREE_ROOT;
if (!root || process.argv.length < 4) {
  console.error('usage: THREE_ROOT=/path/to/node_modules/three node verify-glb.mjs original.glb packed.glb');
  process.exit(2);
}
const imp = (p) => import(pathToFileURL(path.join(root, p)).href);
const THREE = await imp('build/three.module.js');
const { GLTFLoader } = await imp('examples/jsm/loaders/GLTFLoader.js');
const { MeshoptDecoder } = await imp('examples/jsm/libs/meshopt_decoder.module.js');
await MeshoptDecoder.ready;

async function load(file) {
  const buf = readFileSync(file);
  const ab = buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
  const loader = new GLTFLoader();
  loader.setMeshoptDecoder(MeshoptDecoder);
  const t0 = performance.now();
  const gltf = await new Promise((res, rej) => loader.parse(ab, '', res, rej));
  const ms = performance.now() - t0;
  gltf.scene.updateMatrixWorld(true);
  return { gltf, ms };
}

function key(o) {
  let n = o;
  while (n && !n.name) n = n.parent;
  return (n?.name || '(root)').replace(/_mesh$/, '');
}

function meshes(scene) {
  const out = [];
  scene.traverse((o) => { if (o.isMesh) out.push(o); });
  return out;
}

// Signed volume is measured about each object's own centre (taken from the original file), so
// open surfaces far from the origin don't get a huge lever arm.
function measure(scene, centers) {
  const out = new Map();
  const a = new THREE.Vector3(), b = new THREE.Vector3(), c = new THREE.Vector3();
  const ab = new THREE.Vector3(), ac = new THREE.Vector3(), cr = new THREE.Vector3();
  const nrm = new THREE.Matrix3();
  const ms = meshes(scene);
  for (const o of ms) {
    const pos = o.geometry.attributes.position, k = key(o);
    const s = out.get(k) || { tris: 0, verts: 0, area: 0, vol: 0, agree: 0, withN: 0, min: [Infinity, Infinity, Infinity], max: [-Infinity, -Infinity, -Infinity], uv: [0, 0], uvn: 0, n: [0, 0, 0], nn: 0 };
    for (let i = 0; i < pos.count; i++) {
      a.fromBufferAttribute(pos, i).applyMatrix4(o.matrixWorld);
      for (let k2 = 0; k2 < 3; k2++) { s.min[k2] = Math.min(s.min[k2], a.getComponent(k2)); s.max[k2] = Math.max(s.max[k2], a.getComponent(k2)); }
    }
    out.set(k, s);
  }
  for (const o of ms) {
    const g = o.geometry, pos = g.attributes.position, idx = g.index, k = key(o), s = out.get(k);
    const ctr = (centers && centers.get(k)) || s.min.map((v, i) => (v + s.max[i]) / 2);
    const m = o.matrixWorld;
    nrm.getNormalMatrix(m);
    const tri = idx ? idx.count / 3 : pos.count / 3;
    const get = (i, v) => v.fromBufferAttribute(pos, i).applyMatrix4(m).sub({ x: ctr[0], y: ctr[1], z: ctr[2] });
    for (let t = 0; t < tri; t++) {
      const i0 = idx ? idx.getX(3 * t) : 3 * t, i1 = idx ? idx.getX(3 * t + 1) : 3 * t + 1, i2 = idx ? idx.getX(3 * t + 2) : 3 * t + 2;
      get(i0, a); get(i1, b); get(i2, c);
      ab.subVectors(b, a); ac.subVectors(c, a); cr.crossVectors(ab, ac);
      s.area += cr.length() / 2;
      const na = g.attributes.normal;
      if (na && cr.lengthSq() > 0) {
        // winding check: does the face normal agree with the shading normals?
        const fn = cr.clone();
        const vn = new THREE.Vector3();
        for (const i of [i0, i1, i2]) vn.add(new THREE.Vector3().fromBufferAttribute(na, i).applyMatrix3(nrm).normalize());
        s.withN++;
        if (fn.dot(vn) > 0) s.agree++;
      }
      s.vol += a.dot(cr.crossVectors(b, c)) / 6;
    }
    s.tris += tri;
    s.verts += pos.count;
    // Mean UV / normal over triangle corners (independent of welding and vertex order).
    const uv = g.attributes.uv, na = g.attributes.normal;
    for (let t = 0; t < tri * 3; t++) {
      const i = idx ? idx.getX(t) : t;
      if (uv) { s.uv[0] += uv.getX(i); s.uv[1] += uv.getY(i); s.uvn++; }
      if (na) { a.fromBufferAttribute(na, i).applyMatrix3(nrm).normalize(); s.n[0] += a.x; s.n[1] += a.y; s.n[2] += a.z; s.nn++; }
    }
  }
  return out;
}

const [fa, fb] = process.argv.slice(2);
const A = await load(fa), B = await load(fb);
const ma = measure(A.gltf.scene, null);
const centers = new Map([...ma].map(([k, v]) => [k, v.min.map((x, i) => (x + v.max[i]) / 2)]));
const mb = measure(B.gltf.scene, centers);
let worst = { area: 0, vol: 0, bbox: 0, uv: 0, n: 0 }, bad = [];
const rel = (x, y) => Math.abs(x - y) / Math.max(Math.abs(x), Math.abs(y), 1e-9);
const TOL_M = (Number(process.env.TOL_MM) || 0.5) * 1.2e-3;
for (const [k, s] of ma) {
  const t = mb.get(k);
  if (!t) { bad.push(`${k}: missing in packed file`); continue; }
  const size = Math.max(...s.max.map((v, i) => v - s.min[i]), 1e-9);
  // Normalised so 1.0 means "as large as moving every vertex by the tolerance could explain".
  // Vertex moves of up to TOL change each triangle's area by ~perimeter x TOL with random sign;
  // the total perimeter of a mesh is ~4 sqrt(tris x area), so the sum grows like that / sqrt(tris) x 3.
  const areaSlack = Math.max(s.area * 2e-3, 12 * Math.sqrt(s.area) * TOL_M, 1e-12);
  const dArea = Math.abs(s.area - t.area) / areaSlack;
  const dVol = Math.abs(s.vol - t.vol) / Math.max(s.area * TOL_M * 2 + Math.abs(s.vol) * 2e-3, 1e-15);
  const dWind = s.withN ? Math.abs(s.agree / s.withN - t.agree / Math.max(t.withN, 1)) / 0.01 : 0;
  const dBox = Math.max(...s.min.map((v, i) => Math.abs(v - t.min[i])), ...s.max.map((v, i) => Math.abs(v - t.max[i]))) / Math.max(TOL_M, size * 1e-4);
  const dUv = s.uvn ? Math.hypot(s.uv[0] / s.uvn - t.uv[0] / t.uvn, s.uv[1] / s.uvn - t.uv[1] / t.uvn) : 0;
  const dN = s.nn ? Math.hypot(...s.n.map((v, i) => v / s.nn - t.n[i] / t.nn)) : 0;
  worst = { area: Math.max(worst.area, dArea), vol: Math.max(worst.vol, dVol), bbox: Math.max(worst.bbox, dBox), wind: Math.max(worst.wind || 0, dWind), uv: Math.max(worst.uv, dUv), n: Math.max(worst.n, dN) };
  const tooFew = t.tris < s.tris * 0.999 || t.tris > s.tris;
  if (tooFew || dArea > 1 || dVol > 1 || dBox > 1 || dWind > 1 || dUv > 2e-3 || dN > 2e-2)
    bad.push(`${k}: tris ${s.tris}->${t.tris} area ${dArea.toFixed(2)} vol ${dVol.toFixed(2)} bbox ${dBox.toFixed(2)} winding ${dWind.toFixed(2)} uv ${dUv.toExponential(1)} normal ${dN.toExponential(1)}`);
}
for (const k of mb.keys()) if (!ma.has(k)) bad.push(`${k}: only in packed file`);
const tris = (m) => [...m.values()].reduce((x, s) => x + s.tris, 0);
console.log(`${path.basename(fa)} -> ${path.basename(fb)}: ${ma.size} objects, triangles ${tris(ma)} -> ${tris(mb)}, load ${A.ms.toFixed(0)} ms -> ${B.ms.toFixed(0)} ms`);
console.log(`  worst diff (1.0 = limit): area ${worst.area.toFixed(2)}, signed volume ${worst.vol.toFixed(2)}, bounds ${worst.bbox.toFixed(2)}, winding ${(worst.wind || 0).toFixed(2)}; mean uv ${worst.uv.toExponential(1)}, mean normal ${worst.n.toExponential(1)}`);
if (bad.length) { console.log('  FAIL'); for (const l of bad.slice(0, 20)) console.log('   ', l); process.exit(1); }
console.log('  PASS');
