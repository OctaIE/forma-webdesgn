//! `nf`: the Sculta NF command line (book chapter 3.3). Wraps the add-on crates.

use nf_web::{pack, report, Doc, PackOptions, PositionMode};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "nf: Sculta NF tools

  nf eval [script.sculta|-] [--out file.glb|.step|.3mf|.stl|.obj|.svg|.png ...] [--render preview.png]
          [--size 512] [--view quad|front|right|top|iso] [--scene] [--web out.web.glb] [--critique]
          [--no-strict] [--no-fs] [--fs-root DIR] [--unit m|cm|mm] [--json]
      Sculta-Pipe plus the NF ops: font, text_outline, svg_outline, puff, round_extrude, pillow.
      --out may repeat. --web exports the scene GLB and packs it for the web in one step.

  nf spec [--topic type|soft|deform|curves|uv|remesh|scene]
      The Sculta-Pipe reference with the NF additions.

  nf pack <in.glb|in.gltf> [-o out.glb] [--budget hero|page|none] [--report out.json]
          [--positions quantized|float] [--pos-tol-mm 0.5 | --pos-bits 8..16] [--normal-bits 8|16] [--color-bits 8|16]
          [--no-meshopt] [--no-quantize] [--no-weld] [--no-reorder] [--no-compress-estimate]
      Shrink any glTF for the web: quantize, weld, reorder, meshopt-compress. Prints a budget report.
      Default output: <in>.web.glb next to the input. Position bits are chosen per mesh so the
      worst error stays under --pos-tol-mm (world millimetres, default 0.5).

  nf report <file.glb> [--budget hero|page|none] [--json]
      Measure a model against web budgets without changing it.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("pack") => cmd_pack(&args[1..]),
        Some("report") => cmd_report(&args[1..]),
        Some("eval") => cmd_eval(&args[1..]),
        Some("spec") => cmd_spec(&args[1..]),
        Some("-h" | "--help" | "help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nf: {e}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

impl Args {
    fn parse(raw: &[String], with_value: &[&str]) -> Result<Self, String> {
        let mut positional = Vec::new();
        let mut flags = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            let a = &raw[i];
            if a.starts_with('-') && a.len() > 1 {
                let (k, inline) = match a.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (a.clone(), None),
                };
                if with_value.contains(&k.as_str()) {
                    let v = match inline {
                        Some(v) => v,
                        None => {
                            i += 1;
                            raw.get(i).cloned().ok_or_else(|| format!("{k} needs a value"))?
                        }
                    };
                    flags.push((k, Some(v)));
                } else {
                    flags.push((k, inline));
                }
            } else {
                positional.push(a.clone());
            }
            i += 1;
        }
        Ok(Self { positional, flags })
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(f, _)| f == k).and_then(|(_, v)| v.as_deref())
    }
    fn all(&self, k: &str) -> Vec<&str> {
        self.flags.iter().filter(|(f, _)| f == k).filter_map(|(_, v)| v.as_deref()).collect()
    }
    fn has(&self, k: &str) -> bool {
        self.flags.iter().any(|(f, _)| f == k)
    }
    fn check_known(&self, known: &[&str]) -> Result<(), String> {
        match self.flags.iter().find(|(f, _)| !known.contains(&f.as_str())) {
            Some((f, _)) => Err(format!("unknown option '{f}' (known: {})", known.join(", "))),
            None => Ok(()),
        }
    }
}

fn parse_bits(a: &Args, k: &str, default: u32, lo: u32, hi: u32) -> Result<u32, String> {
    match a.get(k) {
        None => Ok(default),
        Some(v) => {
            let n: u32 = v.parse().map_err(|_| format!("{k}: expected a number, got '{v}'"))?;
            if (lo..=hi).contains(&n) {
                Ok(n)
            } else {
                Err(format!("{k}: {n} is outside {lo}..={hi}"))
            }
        }
    }
}

fn budget_arg(a: &Args) -> Result<Option<report::Budget>, String> {
    match a.get("--budget").unwrap_or("hero") {
        "none" => Ok(None),
        name => report::budget(name).map(Some).ok_or_else(|| format!("unknown budget '{name}' (hero, page, none)")),
    }
}

fn cmd_pack(raw: &[String]) -> Result<(), String> {
    let valued = ["-o", "--out", "--budget", "--report", "--positions", "--pos-bits", "--pos-tol-mm", "--normal-bits", "--color-bits"];
    let a = Args::parse(raw, &valued)?;
    let mut known = valued.to_vec();
    known.extend_from_slice(&["--no-meshopt", "--no-quantize", "--no-weld", "--no-reorder", "--no-compress-estimate"]);
    a.check_known(&known)?;
    let input = PathBuf::from(a.positional.first().ok_or("pack: missing input file")?);
    let output = a.get("-o").or_else(|| a.get("--out")).map(PathBuf::from).unwrap_or_else(|| {
        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
        input.with_file_name(format!("{stem}.web.glb"))
    });
    let opts = PackOptions {
        quantize: !a.has("--no-quantize"),
        positions: match a.get("--positions").unwrap_or("quantized") {
            "quantized" | "q" | "int" => PositionMode::Quantized,
            "float" | "f" => PositionMode::Float,
            other => return Err(format!("--positions: expected quantized or float, got '{other}'")),
        },
        position_bits: if a.get("--pos-bits").is_some() { parse_bits(&a, "--pos-bits", 14, 8, 16)? } else { 0 },
        position_tolerance: match a.get("--pos-tol-mm") {
            Some(v) => v.parse::<f64>().ok().filter(|x| *x > 0.0).ok_or_else(|| format!("--pos-tol-mm: expected a positive number, got '{v}'"))? / 1000.0,
            None => 0.0005,
        },
        normal_bits: parse_bits(&a, "--normal-bits", 8, 8, 16)?,
        color_bits: parse_bits(&a, "--color-bits", 16, 8, 16)?,
        meshopt: !a.has("--no-meshopt"),
        weld: !a.has("--no-weld"),
        reorder: !a.has("--no-reorder"),
    };
    let budget = budget_arg(&a)?;
    let compress = !a.has("--no-compress-estimate");
    let in_bytes = std::fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
    let doc = Doc::from_bytes(&in_bytes, input.parent())?;
    let t0 = std::time::Instant::now();
    let (out_doc, log) = pack::pack(&doc, &opts)?;
    let out_bytes = out_doc.to_glb()?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    std::fs::write(&output, &out_bytes).map_err(|e| format!("{}: {e}", output.display()))?;
    let before = report::stats(&doc, &in_bytes, input.parent(), compress);
    let reread = Doc::from_bytes(&out_bytes, output.parent())?;
    let after = report::stats(&reread, &out_bytes, output.parent(), compress);
    let title = format!("{} -> {}  ({ms:.0} ms)", display_name(&input), display_name(&output));
    print!("{}", report::render_text(&title, Some(&before), &after, budget.as_ref(), Some(&log)));
    if let Some(rp) = a.get("--report") {
        let j = report::to_json(Some(&before), &after, budget.as_ref(), Some(&log));
        std::fs::write(rp, serde_json::to_string_pretty(&j).map_err(|e| e.to_string())?).map_err(|e| format!("{rp}: {e}"))?;
    }
    Ok(())
}

fn cmd_report(raw: &[String]) -> Result<(), String> {
    let a = Args::parse(raw, &["--budget"])?;
    a.check_known(&["--budget", "--json", "--no-compress-estimate"])?;
    let input = PathBuf::from(a.positional.first().ok_or("report: missing input file")?);
    let bytes = std::fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
    let doc = Doc::from_bytes(&bytes, input.parent())?;
    let s = report::stats(&doc, &bytes, input.parent(), !a.has("--no-compress-estimate"));
    let budget = budget_arg(&a)?;
    if a.has("--json") {
        let j = report::to_json(None, &s, budget.as_ref(), None);
        println!("{}", serde_json::to_string_pretty(&j).map_err(|e| e.to_string())?);
    } else {
        print!("{}", report::render_text(&display_name(&input), None, &s, budget.as_ref(), None));
    }
    Ok(())
}

fn display_name(p: &Path) -> String {
    p.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string()
}

const NF_SPEC: &str = "NF ops (nf eval; details: nf spec --topic type|soft):
f = font(\"x.ttf\", wght=900, opsz=144, axes=\"TAG=v\") w = text_outline(\"Hi\", font=f, height=1, tracking=, align=, max_width=)
logo = svg_outline(\"x.svg\", height=1, layer=\"id\", fill_rule=auto) puff(o, depth=, edge=, profile=round|soft|cushion|dome)
round_extrude(o, depth=0.2, r=0.04, segs=5, profile=circle|chamfer|cove|ogee) pillow(o, depth, r, bulge=)
o = text_outline/svg_outline value or [(x,y),...] with holes=; parts=\"name\" -> one part per glyph; text/svg stand in XZ.";

fn cmd_spec(raw: &[String]) -> Result<(), String> {
    let a = Args::parse(raw, &["--topic"])?;
    a.check_known(&["--topic"])?;
    nf_ops::register()?;
    match a.get("--topic") {
        Some(t) => println!("{}", sculta_lang::spec_topic(t)?),
        None => println!("{}\n{NF_SPEC}", sculta_lang::SPEC_PIPE),
    }
    Ok(())
}

fn cmd_eval(raw: &[String]) -> Result<(), String> {
    let valued = ["-o", "--out", "--render", "--size", "--view", "--web", "--fs-root", "--unit"];
    let a = Args::parse(raw, &valued)?;
    let mut known = valued.to_vec();
    known.extend_from_slice(&["--scene", "--no-strict", "--strict", "--no-fs", "--critique", "--json"]);
    a.check_known(&known)?;
    if a.positional.len() > 1 {
        return Err(format!("eval: only one script file is accepted (got {})", a.positional.join(", ")));
    }
    let src = match a.positional.first().map(String::as_str) {
        None | Some("-") => {
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).map_err(|e| format!("stdin: {e}"))?;
            buf
        }
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?,
    };
    nf_ops::register()?;
    let mut scene = sculta_core::Scene::new();
    scene.strict_manifold = !a.has("--no-strict");
    scene.allow_fs_import = !a.has("--no-fs");
    scene.fs_import_root = a.get("--fs-root").map(PathBuf::from);
    if let Some(u) = a.get("--unit") {
        scene.unit = sculta_core::Unit::parse(u)?;
    }
    let size: usize = match a.get("--size") {
        Some(v) => v.parse().ok().filter(|n| (16..=4096).contains(n)).ok_or_else(|| format!("--size: expected 16..4096, got '{v}'"))?,
        None => 512,
    };
    let view = a.get("--view").unwrap_or("quad");
    let all_parts = a.has("--scene");
    let obs = sculta_lang::eval_script(&mut scene, sculta_lang::Dialect::Pipe, &src)?;
    let objects = scene.part_names().len() + scene.total_instance_count();
    let mut outs: Vec<&str> = a.all("-o");
    outs.extend(a.all("--out"));
    if !all_parts && objects > 1 && (!outs.is_empty() || a.has("--render")) {
        eprintln!(
            "NOTE: {objects} objects, but only the last part ('{}') is exported/rendered; pass --scene for all of them",
            scene.last_part_name().unwrap_or("?")
        );
    }
    for out in outs.iter().copied().chain(a.get("--render")) {
        let p = Path::new(out);
        let is_png = p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("png"));
        let is_svg = p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        let res = match (is_png, is_svg, all_parts) {
            (true, _, true) => scene.render_preview_scene_view(p, size, view).map(drop),
            (true, _, false) => scene.render_preview_view(p, None, size, view).map(drop),
            (_, true, true) => scene.export_blueprint_svg_scene(p).map(drop),
            (_, true, false) => scene.export_blueprint_svg(p, None).map(drop),
            (_, _, true) => scene.export_scene_path(p).map(drop),
            (_, _, false) => scene.export(p, None).map(drop),
        };
        res.map_err(|e| format!("{out}: {e}"))?;
    }
    let mut web_line = None;
    if let Some(web) = a.get("--web") {
        let tmp = std::env::temp_dir().join(format!("nf-eval-{}.glb", std::process::id()));
        let res = if all_parts { scene.export_scene_path(&tmp).map(drop) } else { scene.export(&tmp, None).map(drop) };
        res.map_err(|e| format!("--web: {e}"))?;
        let bytes = std::fs::read(&tmp).map_err(|e| format!("--web: {e}"))?;
        let _ = std::fs::remove_file(&tmp);
        let doc = Doc::from_bytes(&bytes, None)?;
        let (packed, _) = pack::pack(&doc, &PackOptions::default())?;
        let out = packed.to_glb()?;
        std::fs::write(web, &out).map_err(|e| format!("{web}: {e}"))?;
        web_line = Some(format!("web: {web} {} -> {} bytes", bytes.len(), out.len()));
    }
    let lint = a.has("--critique").then(|| scene.lint(sculta_core::LintOptions::default()));
    if a.has("--json") {
        let mut v = serde_json::to_value(&obs).map_err(|e| e.to_string())?;
        if let (Some(o), Some(l)) = (v.as_object_mut(), &lint) {
            o.insert("lint".into(), serde_json::to_value(l).map_err(|e| e.to_string())?);
        }
        println!("{v}");
    } else {
        println!("{}", obs.text);
        if let Some(crit) = lint.as_ref().and_then(|l| l.critique_text()) {
            println!("{crit}");
        }
        if let Some(w) = web_line {
            println!("{w}");
        }
    }
    if scene.strict_manifold && !obs.ok {
        return Err("result is not watertight (strict)".into());
    }
    Ok(())
}
