//! Stage V2.1 CLI: generate physical SkyAtmosphere LUTs, score them against
//! captured UE 5.8.3 LUTs, write preview PNGs + raw bins + a text report.

use std::{fs::File, io::BufWriter, path::{Path, PathBuf}};

use ark_vk_renderer::sky_atmosphere::*;

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn write_png(path: &Path, lut: &LutImage, mode: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), lut.width as u32, lut.height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut rgba = Vec::with_capacity(lut.data.len() * 4);
    for px in &lut.data {
        for c in 0..3 {
            let v = px[c];
            let shown = match mode {
                "ms" => (v * 8.0).clamp(0.0, 1.0),
                "sky" => {
                    let x = v.max(0.0);
                    x / (1.0 + x)
                }
                _ => v.clamp(0.0, 1.0),
            };
            rgba.push((ark_vk_renderer::combine_lut::linear_to_srgb(shown) * 255.0).round() as u8);
        }
        rgba.push(255);
    }
    let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
    writer.write_image_data(&rgba).map_err(|e| format!("png write: {e}"))
}

fn write_raw(path: &Path, lut: &LutImage) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut bytes = Vec::with_capacity(lut.data.len() * 12);
    for px in &lut.data {
        for c in px {
            bytes.extend(c.to_le_bytes());
        }
    }
    std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
}

fn score_line(name: &str, generated: &LutImage, ref_dir: &Path, lines: &mut Vec<String>) -> String {
    let raw = ref_dir.join(format!("{name}.raw.bin"));
    let meta = ref_dir.join(format!("{name}.meta.json"));
    if !raw.exists() {
        let s = format!("{name}: SKIP (missing {})", raw.display());
        lines.push(s.clone());
        return s;
    }
    match load_captured_lut(raw.to_str().unwrap_or(""), meta.to_str().unwrap_or("")) {
        Ok(reference) => match score_lut(generated, &reference) {
            Ok(score) => {
                let s = format!(
                    "{name}: rmse={:.6} mae={:.6} cosine={:.6} ssim={:.6} mean_rgb_ratio=[{:.4},{:.4},{:.4}]",
                    score.rmse, score.mean_abs_err, score.cosine_similarity, score.ssim, score.mean_rgb_ratio[0], score.mean_rgb_ratio[1], score.mean_rgb_ratio[2]
                );
                lines.push(s.clone());
                s
            }
            Err(e) => {
                let s = format!("{name}: ERROR {e}");
                lines.push(s.clone());
                s
            }
        },
        Err(e) => {
            let s = format!("{name}: ERROR {e}");
            lines.push(s.clone());
            s
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        eprintln!("usage: sky_lut_test [--ref-dir <dir>] [--out-dir <dir>] [--snapshot <arkvksp2>] [--sun-elevation-deg <f>] [--ground-albedo <f>] [--check-gpu]");
        return Ok(());
    }
    let ref_dir = PathBuf::from(arg_val(&args, "--ref-dir").unwrap_or_else(|| r"C:\Users\Jk101\.cache\openark\aov-ref".to_string()));
    let out_dir = PathBuf::from(arg_val(&args, "--out-dir").unwrap_or_else(|| r"C:\Users\Jk101\AppData\Local\Temp\opencode\stage-v2-sky".to_string()));
    let mut params = SkyAtmosphereParams::default();
    if let Some(v) = arg_val(&args, "--ground-albedo") {
        let albedo: f32 = v.parse().map_err(|_| format!("bad --ground-albedo {v}"))?;
        params.ground_albedo = [albedo; 3];
    }
    if let Some(v) = arg_val(&args, "--sun-elevation-deg") {
        params.sun_elevation_deg = v.parse().map_err(|_| format!("bad --sun-elevation-deg {v}"))?;
    }
    if let Some(snap_path) = arg_val(&args, "--snapshot") {
        let snap = ark_vk_renderer::snapshot::SceneSnapshotV2::load_from_file(Path::new(&snap_path))?;
        let sd = snap.base.packet.sun_direction;
        let len = (sd[0] * sd[0] + sd[1] * sd[1] + sd[2] * sd[2]).sqrt().max(1e-9);
        params.sun_elevation_deg = (sd[2] / len).clamp(-1.0, 1.0).asin().to_degrees();
        println!("sky_lut_test: snapshot sun_direction={sd:?} -> elevation {:.3} deg", params.sun_elevation_deg);
    }
    println!("sky_lut_test: params bottom={} top={} rayleigh={:?} mie_g={} ozone={:?} albedo={:?} sun_elevation_deg={:.3} sun_irradiance={}", params.bottom_radius_km, params.top_radius_km, params.rayleigh_scattering, params.mie_anisotropy, params.ozone_absorption, params.ground_albedo, params.sun_elevation_deg, params.sun_irradiance);

    let trans = generate_transmittance_lut(&params);
    let ms = generate_multi_scattering_lut(&params);
    let sky = generate_sky_view_lut(&params, &ms);
    let sh = sky_sh_from_lut(&sky);

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("sky_lut_test report sun_elevation_deg={:.6} ground_albedo={:?}", params.sun_elevation_deg, params.ground_albedo));
    for (name, lut, mode) in [("transmittance_lut", &trans, "trans"), ("multi_scattering_lut", &ms, "ms"), ("sky_view_lut", &sky, "sky")] {
        write_png(&out_dir.join(format!("generated_{name}.png")), lut, mode)?;
        write_raw(&out_dir.join(format!("generated_{name}.raw.bin")), lut)?;
        println!("sky_lut_test: {}", score_line(name, lut, &ref_dir, &mut lines));
    }
    if args.iter().any(|a| a == "--check-gpu") {
        match wgsl::generate_transmittance_gpu(&params) {
            Ok(gpu) => {
                let mut max_err = 0f32;
                for (a, b) in trans.data.iter().zip(&gpu.data) {
                    for c in 0..3 {
                        max_err = max_err.max((a[c] - b[c]).abs());
                    }
                }
                let s = format!("gpu_transmittance_parity: max_abs_err={max_err:.8} (<1e-3: {})", max_err < 1e-3);
                println!("sky_lut_test: {s}");
                lines.push(s);
            }
            Err(e) => println!("sky_lut_test: gpu_transmittance_parity SKIP ({e})"),
        }
    }
    for (k, coeff) in sh.iter().enumerate() {
        let s = format!("sky_sh[{k}] = [{:.8}, {:.8}, {:.8}]", coeff[0], coeff[1], coeff[2]);
        println!("sky_lut_test: {s}");
        lines.push(s);
    }
    let up = eval_sky_sh_irradiance(&sh, [0.0, 0.0, 1.0]);
    let down = eval_sky_sh_irradiance(&sh, [0.0, 0.0, -1.0]);
    lines.push(format!("sky_sh_irradiance_up = [{:.8}, {:.8}, {:.8}]", up[0], up[1], up[2]));
    lines.push(format!("sky_sh_irradiance_down = [{:.8}, {:.8}, {:.8}]", down[0], down[1], down[2]));
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("create out dir: {e}"))?;
    std::fs::write(out_dir.join("sky_lut_report.txt"), lines.join("\n") + "\n").map_err(|e| format!("write report: {e}"))?;
    println!("sky_lut_test: wrote previews/raw/report to {}", out_dir.display());
    Ok(())
}
