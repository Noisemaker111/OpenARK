//! OpenARK Mod Studio CLI (`ark-studio`):
//!   ark-studio --scene <manifest.studio.json> [--still <out.png>] [--clip <out.mp4>]
//!              [--side-by-side <ref.png> <out.png>] [--time <s>] [--fps <n>] [--size WxH] [--no-hud] [--json]
//!   ark-studio --library [--json]
//!   ark-studio --write-default-scenes <dir>
//!   ark-studio --window [--scene <manifest.studio.json>]

use ark_studio::app;
use ark_studio::assets::StudioAssets;
use ark_studio::audio;
use ark_studio::manifest::{FxSpec, StudioSceneManifest, print_library};
use ark_studio::renderer::{OrbitCam, StudioRenderer};
use ark_studio::scene::{SpotPreset, StudioConfig, SurvivorGear, eval_dodo_discover};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use ui_raster::Image;

fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s.split_once('x').ok_or("--size WxH")?;
    Ok((w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?))
}

fn manifest_to_cfg(m: &StudioSceneManifest, show_hud: bool) -> StudioConfig {
    let (stage, shiny, level) = match m.fx {
        FxSpec::DinoDiscover { stage, shiny, level } => (stage, shiny, level),
        _ => (1, false, 1),
    };
    StudioConfig {
        species_bp: m.actor.bp.clone(),
        species_class: m.actor.class_name.clone(),
        dino_colors: m.actor.colors,
        stage, shiny, level,
        spot: m.spot,
        gear: m.survivor.gear,
        duration_s: m.duration_s,
        show_hud,
        show_cost_overlay: show_hud,
    }
}

fn stitch_side_by_side(left_path: &Path, right_path: &Path, out_path: &Path, left_label: &str) -> Result<(), String> {
    let left = Image::read_png(left_path).map_err(|e| format!("{}: {e}", left_path.display()))?;
    let right = Image::read_png(right_path).map_err(|e| format!("{}: {e}", right_path.display()))?;
    let target_h = 720u32;
    let resize = |img: &Image, th: u32| -> Image {
        let tw = ((img.w as f32 * th as f32) / img.h.max(1) as f32).round() as u32;
        let mut rgba = Vec::with_capacity((tw * th * 4) as usize);
        for y in 0..th {
            let sy = (y as f32 + 0.5) / th as f32;
            for x in 0..tw {
                let sx = (x as f32 + 0.5) / tw as f32;
                let s = img.sample(sx, sy);
                rgba.extend_from_slice(&[(s[0] * 255.0) as u8, (s[1] * 255.0) as u8, (s[2] * 255.0) as u8, 255]);
            }
        }
        Image { w: tw, h: th, rgba }
    };
    let l = resize(&left, target_h);
    let r = resize(&right, target_h);
    let gap = 8u32;
    let bar_h = 48u32;
    let w = l.w + gap + r.w;
    let h = target_h + bar_h;
    let mut rgba = vec![14u8; (w * h * 4) as usize];
    for px in rgba.chunks_exact_mut(4) { px[3] = 255; }
    for y in 0..target_h {
        let dy = ((y + bar_h) * w * 4) as usize;
        let ly = (y * l.w * 4) as usize;
        let ry = (y * r.w * 4) as usize;
        rgba[dy..dy + (l.w * 4) as usize].copy_from_slice(&l.rgba[ly..ly + (l.w * 4) as usize]);
        let rdx = dy + ((l.w + gap) * 4) as usize;
        rgba[rdx..rdx + (r.w * 4) as usize].copy_from_slice(&r.rgba[ry..ry + (r.w * 4) as usize]);
    }
    let out = Image { w, h, rgba };
    let mut list = ark_ui::draw_cmd::DrawList::new(w as f32, h as f32);
    let badge = |list: &mut ark_ui::draw_cmd::DrawList, x: f32, bw: f32, text: &str, col: ark_ui::color::Color| {
        list.fill_rect(x, 0.0, bw, bar_h as f32, ark_ui::color::Color::rgba(0.05, 0.07, 0.10, 1.0));
        list.fill_rect(x, bar_h as f32 - 3.0, bw, 3.0, col);
        list.draw_styled_text(x + bw * 0.5, bar_h as f32 * 0.5, text, ark_ui::draw_cmd::TextStyle::HeaderGoBold, ark_ui::geom::FontKind::Small, 0.85, ark_ui::color::Color::rgba(0.97, 0.98, 1.0, 1.0), ark_ui::draw_cmd::TextAlign::Center, true);
    };
    badge(&mut list, 0.0, l.w as f32, left_label, ark_ui::color::Color::rgba(0.36, 0.78, 0.98, 1.0));
    badge(&mut list, (l.w + gap) as f32, r.w as f32, "OPENARK MOD STUDIO (REAL ARK ASSETS)", ark_ui::color::Color::rgba(0.98, 0.78, 0.34, 1.0));
    let fonts = ark_ui::preview::Fonts::system();
    let texs = ark_ui::preview::Textures::load(None);
    ark_ui::preview::render(&list, &texs, &fonts, Some(&out)).write_png(out_path)
}

fn export_clip(
    renderer: &mut StudioRenderer,
    assets: &StudioAssets,
    manifest: &StudioSceneManifest,
    cam: &OrbitCam,
    fps: u32,
    show_hud: bool,
    out_mp4: &Path,
) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("openark-studio-frames-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;

    let cfg = manifest_to_cfg(manifest, show_hud);
    let frames = (manifest.duration_s * fps as f32).round().max(1.0) as usize;
    let mut total_ms = 0.0f32;
    let mut total_gpu = 0.0f32;
    let mut total_cpu = 0.0f32;
    for i in 0..frames {
        let t = i as f32 / fps as f32;
        let p = (t / manifest.duration_s.max(0.1)).clamp(0.0, 1.0);
        let fx = eval_dodo_discover(&cfg, p, t);
        let mut c = OrbitCam { ..*cam };
        c.yaw_deg = cam.yaw_deg + (p - 0.5) * manifest.orbit_sweep_deg;
        c.dist = cam.dist - (p * std::f32::consts::PI).sin() * 24.0;
        let stats = renderer.render_frame(assets, manifest, &c, &fx, show_hud);
        total_cpu += stats.cpu_ms;
        total_gpu += stats.gpu_ms;
        total_ms += stats.cpu_ms + stats.gpu_ms;
        renderer.readback_image().write_png(&tmp.join(format!("f{i:04}.png")))?;
    }
    println!(
        "rendered {frames} frames (avg {:.1} ms/frame: cpu {:.1} ms, gpu {:.1} ms, ~{:.0} FPS)",
        total_ms / frames as f32,
        total_cpu / frames as f32,
        total_gpu / frames as f32,
        1000.0 / (total_ms / frames as f32).max(0.1),
    );

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error", "-framerate", &fps.to_string(), "-i"]).arg(tmp.join("f%04d.png"));
    let mut inputs = 1usize;
    let mut mix_labels = Vec::new();
    let mut filter = String::new();

    if manifest.include_magic_bed {
        let bed_wav = tmp.join("magic_bed.wav");
        audio::write_magic_bed_wav(&bed_wav, manifest.duration_s)?;
        cmd.arg("-i").arg(&bed_wav);
        mix_labels.push(format!("[{inputs}:a]"));
        inputs += 1;
    }

    for (bi, beat) in manifest.audio_beats.iter().enumerate() {
        if let Ok(bytes) = audio::extract_uasset_ogg(&assets.content, &beat.asset_path) {
            let p = tmp.join(format!("cue_{bi}.ogg"));
            if std::fs::write(&p, bytes).is_ok() {
                let ms = (manifest.duration_s * beat.at_01.clamp(0.0, 0.99) * 1000.0).round() as u32;
                cmd.arg("-i").arg(&p);
                filter.push_str(&format!("[{inputs}:a]adelay={ms}|{ms},volume={:.2}[c{bi}];", beat.volume));
                mix_labels.push(format!("[c{bi}]"));
                inputs += 1;
            }
        }
    }

    if mix_labels.is_empty() {
        cmd.args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "20", "-movflags", "+faststart"]);
    } else {
        filter.push_str(&format!("{}amix=inputs={}:duration=longest:normalize=0[aout]", mix_labels.join(""), mix_labels.len()));
        cmd.args(["-filter_complex", &filter, "-map", "0:v", "-map", "[aout]", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "20", "-c:a", "aac", "-shortest", "-movflags", "+faststart"]);
    }
    cmd.arg(out_mp4);
    let status = cmd.status().map_err(|e| format!("ffmpeg: {e}"))?;
    let _ = std::fs::remove_dir_all(&tmp);
    if !status.success() { return Err(format!("ffmpeg exited {status}")); }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "ark-studio — OpenARK GPU mod studio (real local ARK models, mipmaps, ocean, GPU skinning, carved runes, audio)\n\
             \n\
               --scene <file.studio.json>          load a mod-studio scene manifest (default: Dodo discovery)\n\
               --window                            open live interactive studio window (orbit/scrub/slow-mo)\n\
               --still <out.png>                   render one high-res frame\n\
               --clip <out.mp4>                    render animated clip with real local ARK .ogg audio\n\
               --side-by-side <ref.png> <out.png>  stitch real in-game ref beside studio still\n\
               --library                           list reusable studio pieces with measured per-frame costs\n\
               --write-default-scenes <dir>        write starter Dodo Discover + Raptor Ping manifests\n\
               --time <s> / --duration <s> / --fps <n> / --size WxH / --spot / --gear / --stage / --shiny / --no-hud / --json"
        );
        return Ok(());
    }

    let json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "--library") {
        print_library(json);
        return Ok(());
    }

    let mut manifest = StudioSceneManifest::dodo_discover_default();
    let mut open_window = false;
    let mut still_out: Option<PathBuf> = None;
    let mut clip_out: Option<PathBuf> = None;
    let mut sbs: Option<(PathBuf, PathBuf)> = None;
    let mut time_s = 5.14f32;
    let mut fps = 30u32;
    let (mut w, mut h) = (1280u32, 720u32);
    let mut show_hud = true;
    let mut cam_yaw_ov: Option<f32> = None;
    let mut cam_pitch_ov: Option<f32> = None;
    let mut cam_dist_ov: Option<f32> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--scene" => { manifest = StudioSceneManifest::load(Path::new(args.get(i + 1).ok_or("--scene <path>")?))?; i += 2; }
            "--write-default-scenes" => {
                let dir = PathBuf::from(args.get(i + 1).ok_or("--write-default-scenes <dir>")?);
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                for m in [StudioSceneManifest::dodo_discover_default(), StudioSceneManifest::raptor_ping_default()] {
                    let p = dir.join(format!("{}.studio.json", m.name));
                    std::fs::write(&p, serde_json::to_string_pretty(&m).unwrap()).map_err(|e| e.to_string())?;
                    println!("wrote {}", p.display());
                }
                return Ok(());
            }
            "--window" => { open_window = true; i += 1; }
            "--still" => { still_out = Some(PathBuf::from(args.get(i + 1).ok_or("--still <path>")?)); i += 2; }
            "--clip" => { clip_out = Some(PathBuf::from(args.get(i + 1).ok_or("--clip <path>")?)); i += 2; }
            "--side-by-side" => {
                sbs = Some((PathBuf::from(args.get(i + 1).ok_or("--side-by-side <ref> <out>")?), PathBuf::from(args.get(i + 2).ok_or("--side-by-side <ref> <out>")?)));
                i += 3;
            }
            "--time" => { time_s = args.get(i + 1).ok_or("--time <s>")?.parse().map_err(|_| "bad --time")?; i += 2; }
            "--duration" => { manifest.duration_s = args.get(i + 1).ok_or("--duration <s>")?.parse().map_err(|_| "bad --duration")?; i += 2; }
            "--fps" => { fps = args.get(i + 1).ok_or("--fps <n>")?.parse().map_err(|_| "bad --fps")?; i += 2; }
            "--size" => { (w, h) = parse_size(args.get(i + 1).ok_or("--size WxH")?)?; i += 2; }
            "--spot" => { manifest.spot = SpotPreset::from_name(args.get(i + 1).ok_or("--spot")?); i += 2; }
            "--gear" => { manifest.survivor.gear = SurvivorGear::from_name(args.get(i + 1).ok_or("--gear")?); i += 2; }
            "--stage" => {
                let st = args.get(i + 1).ok_or("--stage")?.parse::<u8>().map_err(|_| "bad --stage")?.clamp(1, 5);
                if let FxSpec::DinoDiscover { ref mut stage, .. } = manifest.fx { *stage = st; }
                i += 2;
            }
            "--shiny" => {
                if let FxSpec::DinoDiscover { ref mut shiny, .. } = manifest.fx { *shiny = true; }
                i += 1;
            }
            "--cam-yaw" => { cam_yaw_ov = Some(args.get(i + 1).ok_or("--cam-yaw")?.parse().map_err(|_| "bad --cam-yaw")?); i += 2; }
            "--cam-pitch" => { cam_pitch_ov = Some(args.get(i + 1).ok_or("--cam-pitch")?.parse().map_err(|_| "bad --cam-pitch")?); i += 2; }
            "--cam-dist" => { cam_dist_ov = Some(args.get(i + 1).ok_or("--cam-dist")?.parse().map_err(|_| "bad --cam-dist")?); i += 2; }
            "--no-hud" => { show_hud = false; i += 1; }
            "--json" => { i += 1; }
            other => return Err(format!("unknown flag: {other}")),
        }
    }

    if open_window { return app::StudioApp::run(manifest); }

    let mut cam = OrbitCam::from_spec(manifest.camera);
    if let Some(y) = cam_yaw_ov { cam.yaw_deg = y; }
    if let Some(p) = cam_pitch_ov { cam.pitch_deg = p; }
    if let Some(d) = cam_dist_ov { cam.dist = d; }

    let load_t0 = Instant::now();
    let assets = StudioAssets::load(&manifest)?;
    let (mut renderer, _surface) = StudioRenderer::new(&assets, &manifest, w, h, None)?;
    let load_ms = load_t0.elapsed().as_secs_f32() * 1000.0;
    let cfg = manifest_to_cfg(&manifest, show_hud);

    if let Some(ref out_path) = still_out {
        let p = (time_s / manifest.duration_s.max(0.1)).clamp(0.0, 1.0);
        let fx = eval_dodo_discover(&cfg, p, time_s);
        let _ = renderer.render_frame(&assets, &manifest, &cam, &fx, show_hud);
        let stats = renderer.render_frame(&assets, &manifest, &cam, &fx, show_hud);
        renderer.readback_image().write_png(out_path)?;
        let budget_ok = stats.gpu_ms <= manifest.budgets.max_gpu_ms && stats.cpu_ms <= manifest.budgets.max_cpu_ms && stats.draw_calls <= manifest.budgets.max_draws && stats.triangles <= manifest.budgets.max_tris;
        if json {
            println!("{}", serde_json::json!({ "scene": manifest.name, "out": out_path, "load_ms": load_ms, "stats": stats, "budget_ok": budget_ok, "notes": assets.notes }));
        } else {
            println!(
                "ark-studio [{}] {} | load {:.0} ms | frame {:.1} ms (cpu {:.2}, gpu {:.2}, ~{:.0} FPS) | {} draws | {} tris | {} bones | {:.1} MB vram | budget {}",
                manifest.name, out_path.display(), load_ms, stats.cpu_ms + stats.gpu_ms, stats.cpu_ms, stats.gpu_ms, stats.fps_est, stats.draw_calls, stats.triangles, stats.bones, stats.textures_mb,
                if budget_ok { "PASS" } else { "OVER" }
            );
            for n in &assets.notes { println!("note: {n}"); }
        }
    }
    if let Some((ref_p, out_p)) = sbs {
        let studio_p = still_out.as_deref().ok_or("--side-by-side needs --still <studio.png>")?;
        let label = if manifest.spot == SpotPreset::Beach { "REAL IN-GAME (THE SOUTHERN ISLET)" } else { "REAL IN-GAME (THE ISLAND)" };
        stitch_side_by_side(&ref_p, studio_p, &out_p, label)?;
        println!("ark-studio side-by-side {}", out_p.display());
    }
    if let Some(out_mp4) = clip_out {
        export_clip(&mut renderer, &assets, &manifest, &cam, fps, show_hud, &out_mp4)?;
        println!("ark-studio clip {}", out_mp4.display());
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ark-studio: {e}");
        std::process::exit(1);
    }
}
