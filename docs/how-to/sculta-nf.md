# Sculta NF: type, soft shapes and web files

Sculta NF is a set of add-on crates on top of Sculta. They add real fonts, SVG logos, soft
"inflated" solids and small web files. Sculta itself is unchanged, apart from one small
extension hook. Every NF crate is opt-in: none is in `default-members`, so `cargo build` and the
`sculta` / `sculta-mcp` binaries behave exactly as before.

| Crate | What it adds |
|---|---|
| `nf-type` | Font parsing (TrueType, CFF, variable fonts, WOFF, TTC), kerning, text layout, SVG parsing, and nonzero/even-odd fill-rule resolution into clean 2D regions |
| `nf-soft` | Soft solids from 2D regions: `puff` (inflate), `round_extrude` (rounded edges), `pillow` |
| `nf-ops` | Registers the ops above as Sculta-Pipe functions |
| `nf-web` | `nf pack` (quantize, weld, reorder, meshopt-compress any glTF) and `nf report` (web budgets) |
| `nf-cli` | The `nf` binary: `nf eval`, `nf spec`, `nf pack`, `nf report` |

The only change inside Sculta is `sculta-lang/src/registry.rs`, plus the lines in `pipeline.rs`
and `lib.rs` that consult it. Extensions are looked up only after a name has failed to match
a built-in, and built-in names cannot be registered. Existing scripts therefore run exactly as
before.

## Build

```bash
cargo build --release -p nf-cli
```

The binary is `target/release/nf`. The NF crates use no dependencies beyond those Sculta already
has (serde_json for the CLI).

## Puffy letters in one script

```text
f = font("fonts/Fraunces.ttf", wght=900, opsz=144, SOFT=100)
word = text_outline("pips", font=f, height=2.32, tracking=-0.02)
n = puff(word, depth=0.46, edge=0.10, profile="soft", parts="toy", at=(-1.62, 0, 2.5))
```

```bash
nf eval pips.sculta --scene --critique --out pips.glb --render pips.png --web pips.web.glb
```

- `font(...)` takes variable-font axes as keywords: `wght`, `wdth`, `opsz`, `slnt`, `ital`,
  `GRAD`, `SOFT`, `WONK`, `XTRA` and others. Put any other axis in `axes="TAG=v,TAG=v"`.
  `instance="Bold"` picks a named instance, and `index=` picks a face inside a `.ttc`.
  Naming an axis the font doesn't have is an error, and the message lists the axes it does have.
- `text_outline(...)` lays out kerned text:
  - Size: `height=` (cap height) or `size=` (em size).
  - Spacing: `tracking=` (em), `leading=` (× em).
  - Lines: `align=left|center|right`, `max_width=` (wraps at spaces), `case=upper|lower`.
  - A literal `\n` in the string starts a new line.
  - The first baseline starts at (0, 0) and lines stack downward.
  - Overlapping contours are filled nonzero, as browsers fill them, so Fraunces' "p" keeps its
    stem/bowl overlap.
- `parts="toy"` makes one part per glyph (`toy_0`, `toy_1`, ...), all in group `toy`, and
  returns the glyph count. Without `parts=`, the op returns one merged mesh.
- Text and SVG outlines stand up in the XZ plane, facing -Y (the front view). Raw point lists
  lie flat in XY, like `extrude2d`. Override either with `plane="xy"|"xz"`.
- All glyphs in one `puff` call share one mesh resolution and one inflation scale. Equal
  strokes therefore swell equally across letters.

## Logos

```text
logo = svg_outline("brand/logo.svg", height=1.0, layer="mark")
badge = round_extrude(logo, depth=0.2, r=0.04)
```

- Supported SVG:
  - Paths: all commands, arcs included.
  - Shapes: `rect` (rounded corners included), `circle`, `ellipse`, `polygon`, `polyline`,
    `line`.
  - Structure: transforms, `<use>`, and `<style>` class rules.
  - Strokes become filled outlines, with their joins and caps.
- One entry per fill colour, so a two-colour logo becomes two parts with
  `parts="logo"`, each with its colour as a material. Shapes of the same colour are unioned;
  `merge=false` keeps each element separate.
- `fill_rule="auto"` follows the file. It warns only when even-odd would cut the overlap of
  loops that actually cross (overlapping strokes). Nested loops, which is how tracers draw
  holes, stay quiet. Override with `fill_rule="nonzero"|"evenodd"`.
- Text, images and other unsupported elements are listed in a warning, not silently dropped.

## Soft shapes from plain points

```text
a = puff([(0,0),(2,0),(2,1),(0,1)], holes=[[(0.5,0.3),(1.5,0.3),(1.5,0.7),(0.5,0.7)]], depth=0.2)
tile = round_extrude([(0,0),(1,0),(1,1),(0,1)], 0.3, 0.05, 4, top_only=true)
toast = pillow([(0,0),(1.5,0),(1.5,1),(0,1)], 0.3, 0.1)
```

Points may run in either direction, and self-overlapping input is filled nonzero.

| Op | Shape | Main arguments |
|---|---|---|
| `puff` | Inflated pillow; thin strokes stay proportionally thin | `depth` (per side), `edge` (flat side wall), `profile=round\|soft\|cushion\|dome\|[(t,h),...]`, `sides=both\|top`, `res` |
| `round_extrude` | Flat faces, rounded edge of radius `r` | `depth` (total), `r`, `segs`, `profile=circle\|chamfer\|cove\|ogee\|[(t,h),...]`, `top_only` |
| `pillow` | `round_extrude` whose faces bulge | `depth`, `r`, `bulge=0.3*r` |

All three produce closed, watertight meshes tagged `top`, `bottom` and `side`. `puff` solves
the Poisson "membrane" equation on a constrained Delaunay mesh of the outline. It does not
remesh voxels and then blur them, so corners stay crisp and the result does not depend on a
grid.

## Files and sandboxing

`font(...)` and `svg_outline(...)` read files the way `load()` does:
1. They look in request assets first (`Scene::assets`).
2. They read from disk only when filesystem import is allowed. `nf eval --no-fs` disables it,
   and `--fs-root DIR` keeps reads inside `DIR`.

`text_outline` warns when a font's OS/2 `fsType` restricts embedding, so the licence gets
checked before a model made from it ships.

## Spec for agents

```bash
nf spec               # Sculta-Pipe reference + the NF ops line
nf spec --topic type  # fonts, text, SVG
nf spec --topic soft  # puff, round_extrude, pillow
```

## Web files

```bash
nf pack model.glb --budget hero          # -> model.web.glb + budget report
nf report model.web.glb --json
nf eval scene.sculta --scene --web scene.web.glb   # export + pack in one step
```

`scripts/nf/verify-glb.mjs` loads the original and the packed file with three.js's own
`GLTFLoader` and meshopt decoder. It then checks that both draw the same geometry.

## How it was checked

- Glyph outlines, advances and bounds were compared with fontTools (`AreaPen`, `BoundsPen`,
  `getGlyphSet(location=...)`):
  - Static TrueType and CFF fonts.
  - A variable font at several axis locations.
  - WOFF, `.ttc` collections, and a 6-axis variable font.
  - No mismatches; the only difference was a bbox on fonts with one-point hinting contours,
    which are dropped.
- Layout was compared with Chrome (HarfBuzz) by measuring the same strings in the browser.
  Kerning, tracking, variable instances and `rvrn` feature variations matched within
  0.01 px at 100 px.
- Every NF result in the tests is checked as watertight and manifold by Sculta's own
  invariants. The tests use an in-memory font (`nf-type/tests/support/testfont.rs`), so no
  font files are committed.

## Known limits

- No GSUB ligatures or complex-script shaping. Fine for Latin display text, but not a
  substitute for HarfBuzz on Arabic, Indic or similar scripts.
- No WOFF2 (needs Brotli), no CFF2, no `seac` accented CFF glyphs.
- The book recommended `ttf-parser` and `rustybuzz`. NF uses its own parser instead, to stay
  dependency-free and offline-buildable. Swapping in those crates later (for full shaping)
  only touches `nf-type`.
- SVG: no `<text>`, images, masks or clip paths. Gradient and pattern fills keep their shape
  but become mid grey.
- Pieces that touch only at a point cannot become a valid solid. Strict mode rejects them. This
  happens, for example, when even-odd cuts the overlap out of crossing strokes; use
  `fill_rule="nonzero"`.
- Script values can't be indexed, so per-glyph work is done with `parts=`, not with loops over
  glyphs.
