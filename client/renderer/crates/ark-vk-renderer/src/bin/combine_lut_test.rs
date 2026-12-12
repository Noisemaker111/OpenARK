//! Stage V1 Test 2 CLI: HDR SceneColor + (captured or generated) 32^3
//! CombineLUTs -> LDR PNG, scored vs UE5 final LDR (mean dE < 1.0, SSIM >= 0.995).

use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
};

use ark_vk_renderer::combine_lut::*;

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn fail<T>(msg: String) -> Result<T, String> {
    Err(msg)
}

fn write_png_rgba(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
    writer.write_image_data(rgba).map_err(|e| format!("png write: {e}"))
}

fn read_png_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let dec = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = dec.read_info().map_err(|e| format!("png info: {e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("png decode: {e}"))?;
    if info.bit_depth != png::BitDepth::Eight {
        return Err(format!("unsupported png bit depth {:?}", info.bit_depth));
    }
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => raw.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => raw.iter().flat_map(|v| [*v, *v, *v, 255]).collect(),
        png::ColorType::GrayscaleAlpha => raw.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        other => return Err(format!("unsupported png color type {other:?}")),
    };
    Ok((info.width, info.height, rgba))
}

fn load_raw(raw: &str, meta_path: &str) -> Result<(RawMeta, Vec<[f32; 4]>), String> {
    let meta_text = std::fs::read_to_string(meta_path).map_err(|e| format!("read {meta_path}: {e}"))?;
    let meta = parse_meta_json(&meta_text)?;
    let bytes = std::fs::read(raw).map_err(|e| format!("read {raw}: {e}"))?;
    let texels = decode_raw(&bytes, &meta)?;
    Ok((meta, texels))
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") || args.len() < 2 {
        eprintln!(
            "usage: combine_lut_test --hdr-raw <raw> --hdr-meta <json> [--lut-raw <raw> --lut-meta <json>] [--lut-from-pp <pp.json>] [--lut-encoding ue5-log|srgb|linear] [--lut-output linear|srgb] [--exposure-mult 1.0] [--ref-ldr <png>] [--ref-raw <bin> --ref-meta <json>] --out <png> [--json-out <json>] [--cpu-only]"
        );
        return if args.len() < 2 {
            fail("missing required --hdr-raw/--hdr-meta/--out".into())
        } else {
            Ok(())
        };
    }
    let hdr_raw = arg_val(&args, "--hdr-raw").ok_or("--hdr-raw required")?;
    let hdr_meta = arg_val(&args, "--hdr-meta").ok_or("--hdr-meta required")?;
    let out_path = PathBuf::from(arg_val(&args, "--out").ok_or("--out required")?);
    let enc_name = arg_val(&args, "--lut-encoding").unwrap_or_else(|| "ue5-log".into());
    let enc = LutEncoding::parse(&enc_name).ok_or_else(|| format!("bad --lut-encoding {enc_name}"))?;
    let exposure: f32 = arg_val(&args, "--exposure-mult")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);
    let lut_output_srgb = arg_val(&args, "--lut-output").as_deref() == Some("srgb");
    let cpu_only = args.iter().any(|a| a == "--cpu-only");

    let (meta, hdr) = load_raw(&hdr_raw, &hdr_meta)?;
    if meta.depth != 1 {
        return Err(format!("hdr depth {} != 1 (expected Texture2D)", meta.depth));
    }
    let lut: Vec<f32> = if let (Some(raw), Some(mp)) = (arg_val(&args, "--lut-raw"), arg_val(&args, "--lut-meta")) {
        let (lmeta, texels) = load_raw(&raw, &mp)?;
        if texels.len() != LUT_TEXELS {
            return Err(format!(
                "lut texels {} != {LUT_TEXELS} ({}x{}x{})",
                texels.len(),
                lmeta.width,
                lmeta.height,
                lmeta.depth
            ));
        }
        texels.iter().flat_map(|p| *p).collect()
    } else {
        let pp = match arg_val(&args, "--lut-from-pp") {
            Some(path) => {
                let text = std::fs::read_to_string(&path).map_err(|e| format!("read {path}: {e}"))?;
                parse_film_settings_json(&text)
            }
            None => FilmSettings::default(),
        };
        build_lut(&pp, enc)
    };

    let device_name = if cpu_only {
        "cpu-reference".to_string()
    } else {
        "wgpu-vulkan (fallback cpu on error)".to_string()
    };
    let rgba = if cpu_only {
        apply_lut_cpu(&hdr, &lut, enc, exposure, lut_output_srgb)
    } else {
        match run_lut_gpu(&hdr, meta.width, meta.height, &lut, enc, exposure, lut_output_srgb) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("WARN: GPU path failed ({e}); falling back to CPU reference");
                apply_lut_cpu(&hdr, &lut, enc, exposure, lut_output_srgb)
            }
        }
    };
    write_png_rgba(&out_path, meta.width, meta.height, &rgba)?;

    // Reference: raw 10-bit capture (--ref-raw/--ref-meta) preferred over PNG
    // (no 8-bit PNG quantization or alpha artifacts); either is exclusive.
    let ref_rgba: Option<Vec<u8>> = if let Some(raw) = arg_val(&args, "--ref-raw") {
        let mp = arg_val(&args, "--ref-meta").ok_or("--ref-meta required with --ref-raw")?;
        let (rmeta, texels) = load_raw(&raw, &mp)?;
        if rmeta.width != meta.width || rmeta.height != meta.height || rmeta.depth != 1 {
            return Err(format!(
                "ref size {}x{}x{} != hdr {}x{}",
                rmeta.width, rmeta.height, rmeta.depth, meta.width, meta.height
            ));
        }
        // d3d12-capture's R10G10B10A2 readback stores BGR (staging artifact;
        // its PNG + frame are screen-true RGB, p460 HDR raw is RGB). Swap back
        // so --ref-raw compares against true RGB like --ref-ldr does.
        Some(
            texels
                .iter()
                .flat_map(|p| {
                    [
                        (p[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (p[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (p[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                        255,
                    ]
                })
                .collect(),
        )
    } else if let Some(ref_path) = arg_val(&args, "--ref-ldr") {
        let (rw, rh, v) = read_png_rgba(&PathBuf::from(&ref_path))?;
        if rw != meta.width || rh != meta.height {
            return Err(format!("ref size {rw}x{rh} != hdr {}x{}", meta.width, meta.height));
        }
        Some(v)
    } else {
        None
    };
    if let Some(ref_rgba) = ref_rgba {
        let rep = residual_report(&rgba, &ref_rgba, meta.width, meta.height)?;
        let s = rep.score;
        let gate = if s.gate_pass() { "PASS" } else { "FAIL" };
        let score_line = format!(
            "mean_de={:.4} p95_de={:.4} max_de={:.4} ssim={:.6} gate={gate} (need mean_de<1.0 && ssim>=0.995)",
            s.mean_de, s.p95_de, s.max_de, s.ssim
        );
        let bias_line = format!(
            "bias_rgb=[{:.5},{:.5},{:.5}] bucket_bias(dark/mid/bright)=[{:.5},{:.5},{:.5}] bucket_n=[{},{},{}]",
            rep.bias_rgb[0],
            rep.bias_rgb[1],
            rep.bias_rgb[2],
            rep.bucket_bias[0],
            rep.bucket_bias[1],
            rep.bucket_bias[2],
            rep.bucket_counts[0],
            rep.bucket_counts[1],
            rep.bucket_counts[2]
        );
        if let Some(json_path) = arg_val(&args, "--json-out") {
            let json = format!(
                "{{\"mean_de\":{:.6},\"p95_de\":{:.6},\"max_de\":{:.6},\"ssim\":{:.6},\"gate_pass\":{},\"bias_rgb\":[{:.6},{:.6},{:.6}],\"bucket_bias\":[{:.6},{:.6},{:.6}],\"bucket_counts\":[{},{} ,{}],\"encoding\":\"{}\",\"exposure_mult\":{},\"width\":{},\"height\":{},\"device\":\"{}\"}}\n",
                s.mean_de,
                s.p95_de,
                s.max_de,
                s.ssim,
                s.gate_pass(),
                rep.bias_rgb[0],
                rep.bias_rgb[1],
                rep.bias_rgb[2],
                rep.bucket_bias[0],
                rep.bucket_bias[1],
                rep.bucket_bias[2],
                rep.bucket_counts[0],
                rep.bucket_counts[1],
                rep.bucket_counts[2],
                enc.name(),
                exposure,
                meta.width,
                meta.height,
                device_name.replace('"', "'")
            );
            std::fs::write(&json_path, json).map_err(|e| format!("write {json_path}: {e}"))?;
        }
        println!("combine_lut_test: {score_line}");
        println!("combine_lut_test: {bias_line}");
    } else {
        println!(
            "combine_lut_test: wrote {} ({}x{}, encoding={})",
            out_path.display(),
            meta.width,
            meta.height,
            enc.name()
        );
    }
    Ok(())
}
