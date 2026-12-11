//! Sub-1s hot-reloading RTX 3070 scene replay + deterministic byte-level visual parity verifier.
//! Loads a captured live `TheIsland_WP` `SceneSnapshot` (v1 `ARKVKSP1` or v2 `ARKVKSP2` with rich
//! PBR materials, Nanite decoded meshes, Landscape weightmaps, clutter batches & Slate overlays),
//! precomputes `RefParityCache` (with raw `.rgba` sidecar so cold reference load takes ~2 ms),
//! evaluates full 1080p Rayon-parallel `SSIM`, `CIELAB ΔE`, `Laplacian HF`, `Sobel` edge
//! correlation, contrast/luma, and worst-64×64 tile diagnosis in ~15 ms, and emits a 3-panel
//! side-by-side + amplified ΔE heatmap contact sheet PNG (`--diff-out`).
//!
//! Modes:
//! - One-shot (`--wgsl <path> [--clouds-wgsl <path>] --ref <png> --diff-out <png>`): cold load + GPU render + parity + diff sheet (<1 s); `--clouds-wgsl` hot-loads a custom volumetric clouds shader (Stage 3H.1, embedded default when omitted)
//! - Warm hot-bench (`--bench-hot`): proves zero-teardown WGSL hot-reload + render + parity (~70 ms!)
//! - Event-driven stdin daemon (`--stdin --wgsl <path>`): keeps VRAM + `RefParityCache` resident and
//!   blocks on stdin lines (driven by OS `fs.watch` in `render-dev.ts watch` — zero polling, zero sleep!).

#[path = "ark_vk_replay/helpers.rs"]
mod helpers;

#[cfg(test)]
#[path = "ark_vk_replay/tests.rs"]
mod tests;

use helpers::*;

use std::{
    io::{BufRead, Write},
    path::PathBuf,
    time::Instant,
};

use ark_vk_renderer::{
    live::LiveBackend,
    parity::{analyze_parity_cached, build_parity_diff_contact_sheet, RefParityCache, ISLAND_REGIONS},
    snapshot::SceneSnapshotV2,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let scene_path =
        PathBuf::from(arg_val(&args, "--scene").unwrap_or_else(|| ".runs/renderer/island-scene.bin".into()));
    let wgsl_path = arg_val(&args, "--wgsl").map(PathBuf::from);
    let clouds_wgsl_path = arg_val(&args, "--clouds-wgsl").map(PathBuf::from);
    let out_path = arg_val(&args, "--out").map(PathBuf::from);
    let ref_path = arg_val(&args, "--ref").map(PathBuf::from);
    let pair_path = arg_val(&args, "--pair").map(PathBuf::from);
    let compare_path = arg_val(&args, "--compare").map(PathBuf::from);
    let diff_out = arg_val(&args, "--diff-out").map(PathBuf::from);
    let diff_scale: u32 = arg_val(&args, "--diff-scale")
        .and_then(|s| s.parse().ok())
        .unwrap_or(2)
        .max(1);
    let json_out = arg_val(&args, "--json-out").map(PathBuf::from);
    let json_stdout = args.iter().any(|a| a == "--json");
    let bench_hot = args.iter().any(|a| a == "--bench-hot");
    let stdin_daemon = args.iter().any(|a| a == "--stdin");
    let max_gpu_ms: Option<f64> = arg_val(&args, "--max-gpu-ms").and_then(|s| s.parse().ok());
    let min_score: Option<f64> = arg_val(&args, "--min-score").and_then(|s| s.parse().ok());
    let frames: usize = arg_val(&args, "--frames")
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
        .max(2);

    // Direct PNG-to-PNG parity & 3-panel ΔE contact sheet mode (`--ref <ue5.png> --pair <rust.png>`).
    if let Some(cand_path) = pair_path {
        let Some(rp) = ref_path else {
            eprintln!("ERROR: --pair requires --ref <baseline.png>");
            std::process::exit(2);
        };
        let t0 = Instant::now();
        let (ref_res, cand_res) = rayon::join(|| read_png_rgba(&rp), || read_png_rgba(&cand_path));
        let (rw, rh, ref_rgba) = ref_res.unwrap_or_else(|e| {
            eprintln!("ERROR reading ref: {e}");
            std::process::exit(1);
        });
        let (cw, ch, cand_rgba) = cand_res.unwrap_or_else(|e| {
            eprintln!("ERROR reading pair candidate: {e}");
            std::process::exit(1);
        });
        if rw != cw || rh != ch {
            eprintln!("ERROR size mismatch: ref {}x{} != pair {}x{}", rw, rh, cw, ch);
            std::process::exit(1);
        }
        let cache = RefParityCache::from_rgba(rw, rh, ref_rgba);
        let report = analyze_parity_cached(&cache, &cand_rgba, ISLAND_REGIONS);
        let mut diff_written_path: Option<String> = None;
        if let Some(dp) = &diff_out {
            let (sw, sh, sheet) = build_parity_diff_contact_sheet(&cache, &cand_rgba, &report, diff_scale);
            write_png(dp, sw, sh, &sheet).unwrap_or_else(|e| {
                eprintln!("ERROR writing diff sheet: {e}");
                std::process::exit(1);
            });
            diff_written_path = Some(dp.display().to_string());
        }
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let json = report.to_json_with_meta(0.0, Some(total_ms), diff_written_path.as_deref());
        if let Some(jp) = &json_out {
            if let Some(parent) = jp.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::write(jp, &json) {
                eprintln!("ERROR writing json {}: {e}", jp.display());
                std::process::exit(1);
            }
        }
        if json_stdout {
            println!("{json}");
        } else {
            println!("byte_parity ({total_ms:.1}ms, direct PNG pair {}x{}):", rw, rh);
            print!("{}", report.format_table());
            if let Some(dp) = diff_written_path {
                println!("diff_contact_sheet: {dp}");
            }
        }
        return;
    }

    let t0 = Instant::now();
    let (snap_res, ref_res) = rayon::join(
        || SceneSnapshotV2::load_from_file(&scene_path),
        || {
            ref_path.as_ref().map(|rp| {
                let tr = Instant::now();
                let (rw, rh, rgba, from_raw) = load_ref_rgba_fast(rp)?;
                let load_ref_ms = tr.elapsed().as_secs_f64() * 1000.0;
                let tc = Instant::now();
                let cache = RefParityCache::from_rgba(rw, rh, rgba);
                let cache_ms = tc.elapsed().as_secs_f64() * 1000.0;
                Ok::<_, String>((cache, load_ref_ms, cache_ms, from_raw))
            })
        },
    );
    let snap_v2 = snap_res.unwrap_or_else(|e| {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    });
    let snap = &snap_v2.base;
    let replay_packet = if snap_v2.clutter_batches.is_empty() {
        None
    } else {
        Some(snap_v2.build_replay_packet())
    };
    let packet = replay_packet.as_ref().unwrap_or(&snap.packet);
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let (ref_cache, ref_load_ms, ref_cache_ms, ref_from_raw) = match ref_res {
        Some(Ok((c, lm, cm, raw))) => {
            if c.width != snap.width || c.height != snap.height {
                eprintln!(
                    "ERROR ref size {}x{} != snapshot {}x{}",
                    c.width, c.height, snap.width, snap.height
                );
                std::process::exit(1);
            }
            (Some(c), lm, cm, raw)
        }
        Some(Err(e)) => {
            eprintln!("ERROR reading ref: {e}");
            std::process::exit(1);
        }
        None => (None, 0.0, 0.0, false),
    };

    let wgsl_override = wgsl_path.as_ref().map(|p| {
        std::fs::read_to_string(p).unwrap_or_else(|e| {
            eprintln!("ERROR reading WGSL {}: {e}", p.display());
            std::process::exit(1);
        })
    });
    // Stage 3H.1: optional volumetric clouds WGSL hot-load, mirroring `--wgsl`
    // (embedded `VOLUMETRIC_CLOUDS_WGSL` when omitted — backwards-compatible).
    let clouds_wgsl_override = clouds_wgsl_path.as_ref().map(|p| {
        std::fs::read_to_string(p).unwrap_or_else(|e| {
            eprintln!("ERROR reading clouds WGSL {}: {e}", p.display());
            std::process::exit(1);
        })
    });

    let t1 = Instant::now();
    let mut backend = match (&wgsl_override, &clouds_wgsl_override) {
        (Some(src), Some(csrc)) => LiveBackend::new_with_wgsl_and_clouds(snap.width, snap.height, src, Some(csrc)),
        (Some(src), None) => LiveBackend::new_with_wgsl(snap.width, snap.height, src),
        // No `--wgsl`: `new` embeds live.wgsl; the clouds override is applied
        // immediately after construction below via `reload_clouds_wgsl`.
        (None, _) => LiveBackend::new(snap.width, snap.height),
    }
    .unwrap_or_else(|e| {
        eprintln!("ERROR creating Vulkan backend: {e}");
        std::process::exit(1);
    });
    if wgsl_override.is_none() {
        if let Some(csrc) = &clouds_wgsl_override {
            backend.reload_clouds_wgsl(csrc).unwrap_or_else(|e| {
                eprintln!("ERROR hot-loading clouds WGSL: {e}");
                std::process::exit(1);
            });
        }
    }

    apply_snapshot_v2(&mut backend, &snap_v2);
    let init_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let tr = Instant::now();
    let (med_gpu_ms, min_gpu_ms, max_gpu_ms_obs, rgba) =
        render_steady(&mut backend, packet, frames).unwrap_or_else(|e| {
            eprintln!("ERROR rendering frame: {e}");
            std::process::exit(1);
        });
    let render_wall_ms = tr.elapsed().as_secs_f64() * 1000.0;
    // Stage 3J.2: capture exact per-pass GPU timestamps from the timed frames.
    let pass_gpu = PassGpuSnapshot::capture(&backend);

    if let Some(op) = &out_path {
        write_png(op, snap.width, snap.height, &rgba).unwrap_or_else(|e| {
            eprintln!("ERROR: {e}");
            std::process::exit(1);
        });
    }

    let mut gate_failed = false;
    if let Some(limit) = max_gpu_ms {
        if med_gpu_ms > limit {
            eprintln!("GATE FAIL: gpu_ms {med_gpu_ms:.3} > limit {limit:.3}");
            gate_failed = true;
        }
    }

    if !json_stdout {
        let v2_tag = if snap_v2.version >= 2 {
            format!(
                " v2(umat={} mbind={} mat={} nanite={} land_wt={} clutter={} slate={} params={})",
                snap_v2.universal_materials.len(),
                snap_v2.material_bindings.len(),
                snap_v2.materials.len(),
                snap_v2.nanite_meshes.len(),
                snap_v2.landscape_weightmaps.len(),
                snap_v2.clutter_batches.len(),
                u8::from(snap_v2.slate_overlay.is_some()),
                u8::from(snap_v2.frame_params.is_some()),
            )
        } else {
            String::new()
        };
        println!(
            "ark_vk_replay ok: adapter=\"{}\" v{} {}x{} meshes={} skel={} tex={} draws={} inst={}{} load={:.0}ms(ref={:.0}ms/{},pre={:.0}ms) init={:.0}ms render={:.0}ms gpu_ms={:.3} (min={:.3} max={:.3})",
            backend.adapter,
            snap_v2.version,
            snap.width,
            snap.height,
            snap.meshes.len() + snap_v2.nanite_meshes.len(),
            snap.skinned_meshes.len(),
            snap.textures.len(),
            packet.draws.len() + packet.skinned_draws.len() + packet.landscape_draws.len(),
            packet.instances.len() + packet.skinned_instances.len(),
            v2_tag,
            load_ms,
            ref_load_ms,
            if ref_from_raw { "raw" } else { "png" },
            ref_cache_ms,
            init_ms,
            render_wall_ms,
            med_gpu_ms,
            min_gpu_ms,
            max_gpu_ms_obs,
        );
        println!("{}", pass_gpu.format_line());
    }

    let mut prev_score = 0.0f64;
    if let Some(ref cache) = ref_cache {
        let t_par = Instant::now();
        let report = analyze_parity_cached(cache, &rgba, ISLAND_REGIONS);
        let par_ms = t_par.elapsed().as_secs_f64() * 1000.0;
        prev_score = report.overall().map(|r| r.score_100).unwrap_or(0.0);

        let mut diff_written_path: Option<String> = None;
        let mut diff_ms = 0.0f64;
        if let Some(dp) = &diff_out {
            let td = Instant::now();
            let (sw, sh, sheet) = build_parity_diff_contact_sheet(cache, &rgba, &report, diff_scale);
            if let Err(e) = write_png(dp, sw, sh, &sheet) {
                eprintln!("WARN diff contact sheet write failed: {e}");
            } else {
                diff_ms = td.elapsed().as_secs_f64() * 1000.0;
                diff_written_path = Some(dp.display().to_string());
            }
        }

        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let json = inject_pass_gpu_ms(
            &report.to_json_with_meta(med_gpu_ms, Some(total_ms), diff_written_path.as_deref()),
            &pass_gpu,
        );

        if let Some(jp) = &json_out {
            if let Some(parent) = jp.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::write(jp, &json) {
                eprintln!("ERROR writing json {}: {e}", jp.display());
                std::process::exit(1);
            }
        }

        if json_stdout {
            println!("{json}");
        } else {
            println!("byte_parity ({par_ms:.1}ms, rayon):");
            print!("{}", report.format_table());
            if let Some(ref dp) = diff_written_path {
                println!(
                    "diff_contact_sheet: {dp} ({diff_ms:.1}ms, 1/{diff_scale}x [UE5 ref | Rust render | ΔE heatmap + worst-5 tiles]) total={total_ms:.0}ms"
                );
            }
        }

        if let (Some(floor), Some(all)) = (min_score, report.overall()) {
            if all.score_100 < floor {
                eprintln!(
                    "GATE FAIL: overall parity score {:.1}% < floor {:.1}% ({})",
                    all.score_100, floor, all.diagnosis
                );
                gate_failed = true;
            }
        }

        if let Some(cp) = &compare_path {
            let mut stacked = Vec::with_capacity(cache.rgba.len() + rgba.len());
            stacked.extend_from_slice(&cache.rgba);
            stacked.extend_from_slice(&rgba);
            if let Err(e) = write_png(cp, cache.width, cache.height * 2, &stacked) {
                eprintln!("WARN compare write failed: {e}");
            }
        }
    } else if json_out.is_some() || json_stdout {
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let escaped_adapter = backend.adapter.replace('\\', "\\\\").replace('"', "\\\"");
        let summary = inject_pass_gpu_ms(
            &format!(
                "{{\"width\":{},\"height\":{},\"version\":{},\"adapter\":\"{}\",\"gpu_ms\":{:.3},\"replay_ms\":{:.1},\"regions\":[],\"worst_tiles\":[]}}\n",
                snap.width, snap.height, snap_v2.version, escaped_adapter, med_gpu_ms, total_ms
            ),
            &pass_gpu,
        );
        if let Some(jp) = &json_out {
            if let Some(parent) = jp.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::write(jp, &summary) {
                eprintln!("ERROR writing json {}: {e}", jp.display());
                std::process::exit(1);
            }
        }
        if json_stdout {
            print!("{summary}");
        }
    }

    // Prove zero-teardown WGSL hot-reload -> GPU render -> Rayon byte parity latency in ms!
    if bench_hot {
        if let Some(src) = &wgsl_override {
            let th = Instant::now();
            // Stage 3H.1: also prove the `--clouds-wgsl` hot path when given.
            if let Some(csrc) = &clouds_wgsl_override {
                backend.reload_clouds_wgsl(csrc).unwrap_or_else(|e| {
                    eprintln!("HOT CLOUDS RELOAD ERROR: {e}");
                    std::process::exit(1);
                });
            }
            let reload_ms = backend.reload_wgsl(src).unwrap_or_else(|e| {
                eprintln!("HOT RELOAD ERROR: {e}");
                std::process::exit(1);
            });
            let tr2 = Instant::now();
            let (hot_gpu_ms, _, _, hot_rgba) = render_steady(&mut backend, packet, 2).unwrap_or_else(|e| {
                eprintln!("HOT RENDER ERROR: {e}");
                std::process::exit(1);
            });
            let hot_render_ms = tr2.elapsed().as_secs_f64() * 1000.0;
            let tp2 = Instant::now();
            let score = ref_cache
                .as_ref()
                .map(|c| {
                    analyze_parity_cached(c, &hot_rgba, ISLAND_REGIONS)
                        .overall()
                        .map(|r| r.score_100)
                        .unwrap_or(0.0)
                })
                .unwrap_or(0.0);
            let hot_par_ms = tp2.elapsed().as_secs_f64() * 1000.0;
            let total_hot_ms = th.elapsed().as_secs_f64() * 1000.0;
            println!(
                "hot_reload_bench: total={total_hot_ms:.1}ms (wgsl_compile={reload_ms:.1}ms render_2f={hot_render_ms:.1}ms byte_parity={hot_par_ms:.1}ms gpu_ms={hot_gpu_ms:.3} score={score:.1}%)"
            );
            // Stage 3J.2: refresh per-pass breakdown from the hot-reload frames.
            println!("{}", PassGpuSnapshot::capture(&backend).format_line());
        }
    }

    // Event-driven persistent daemon: blocks on stdin lines (zero polling, zero sleep!).
    if stdin_daemon {
        let Some(wp) = wgsl_path else {
            eprintln!("ERROR: --stdin requires --wgsl <path>");
            std::process::exit(2);
        };
        let _ = std::io::stdout().flush();
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(cmd_line) = line else { break };
            let trimmed = cmd_line.trim();
            if trimmed == "quit" || trimmed == "exit" {
                break;
            }
            let target_path = if trimmed.is_empty() || trimmed == "reload" {
                wp.clone()
            } else {
                PathBuf::from(trimmed)
            };
            let Ok(src) = std::fs::read_to_string(&target_path) else {
                eprintln!("[HOT READ FAIL] {}", target_path.display());
                continue;
            };
            let th = Instant::now();
            match backend.reload_wgsl(&src) {
                Ok(reload_ms) => {
                    // Stage 3H.1: re-read + hot-reload the clouds WGSL alongside
                    // live.wgsl when `--clouds-wgsl <path>` was given (failures are
                    // logged, not fatal — the previous clouds shader stays live).
                    if let Some(cp) = &clouds_wgsl_path {
                        match std::fs::read_to_string(cp) {
                            Ok(csrc) => {
                                if let Err(e) = backend.reload_clouds_wgsl(&csrc) {
                                    eprintln!("[HOT CLOUDS WGSL FAIL] {e}");
                                }
                            }
                            Err(e) => eprintln!("[HOT CLOUDS READ FAIL] {e}"),
                        }
                    }
                    match render_steady(&mut backend, packet, 2) {
                        Ok((g_med, _, _, frame_rgba)) => {
                            if let Some(ref cache) = ref_cache {
                                let tp = Instant::now();
                                let rep = analyze_parity_cached(cache, &frame_rgba, ISLAND_REGIONS);
                                let par_ms = tp.elapsed().as_secs_f64() * 1000.0;
                                let mut diff_written: Option<String> = None;
                                if let Some(dp) = &diff_out {
                                    let (sw, sh, sheet) =
                                        build_parity_diff_contact_sheet(cache, &frame_rgba, &rep, diff_scale);
                                    if write_png(dp, sw, sh, &sheet).is_ok() {
                                        diff_written = Some(dp.display().to_string());
                                    }
                                }
                                let tot_ms = th.elapsed().as_secs_f64() * 1000.0;
                                let cur_score = rep.overall().map(|r| r.score_100).unwrap_or(0.0);
                                let delta = cur_score - prev_score;
                                prev_score = cur_score;
                                println!(
                                    "\n[HOT {:.0}ms | wgsl={:.0}ms par={:.0}ms | gpu={:.3}ms | score={:.1}% ({:+.1}%)]",
                                    tot_ms, reload_ms, par_ms, g_med, cur_score, delta
                                );
                                print!("{}", rep.format_table());
                                if let Some(jp) = &json_out {
                                    let _ = std::fs::write(
                                        jp,
                                        rep.to_json_with_meta(g_med, Some(tot_ms), diff_written.as_deref()),
                                    );
                                }
                            } else {
                                let tot_ms = th.elapsed().as_secs_f64() * 1000.0;
                                println!("[HOT {:.0}ms | wgsl={:.0}ms | gpu={:.3}ms]", tot_ms, reload_ms, g_med);
                            }
                        }
                        Err(e) => eprintln!("[HOT RENDER FAIL] {e}"),
                    }
                }
                Err(e) => eprintln!("[HOT WGSL FAIL] {e}"),
            }
            let _ = std::io::stdout().flush();
        }
    }

    if gate_failed {
        std::process::exit(2);
    }
}
