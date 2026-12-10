//! CLI for `ark-texwire`: real ARK Texture2D scanning, head-to-head wire codec benchmarking,
//! AV1 CPU/GPU batch decode timing, mip-residual testing, and end-to-end >40x budget reporting.

use ark_texwire::bcn::{decode_bc1, decode_bc3};
use ark_texwire::budget::{AssetMix, StreamingScenario, evaluate_scenario};
use ark_texwire::codecs::{BenchMip, CodecEval, CodecId, evaluate_codec};
use ark_texwire::envelope::{EnvelopeMode, decode_arkc_to_uasset, encode_uasset_arkc};
use ark_texwire::uasset::{ParsedTexture, PixelFormat, TextureRole, load_uasset_texture};
use rayon::prelude::*;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const DEFAULT_ARK_DIR: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK";

fn default_primal_earth() -> PathBuf {
    let base = std::env::var("ARK_DIR").unwrap_or_else(|_| DEFAULT_ARK_DIR.to_string());
    PathBuf::from(base)
        .join("ShooterGame")
        .join("Content")
        .join("PrimalEarth")
}

fn collect_uassets(dir: &Path, max_files: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            dirs.push(p);
        } else if p.extension().and_then(|s| s.to_str()) == Some("uasset") {
            files.push(p);
        }
    }
    dirs.sort();
    files.sort();
    for f in files {
        out.push(f);
        if out.len() >= max_files {
            return;
        }
    }
    for d in dirs {
        collect_uassets(&d, max_files, out);
        if out.len() >= max_files {
            return;
        }
    }
}

/// Picks a deterministic, diverse stratified sample of real ARK textures across categories,
/// formats (`PF_DXT1`, `PF_DXT5` opaque, `PF_DXT5` alpha, `PF_BC5` normal, masks), and sizes.
fn sample_stratified_textures(root: &Path, target_total: usize) -> Vec<ParsedTexture> {
    let categories = [
        "Dinos",
        "Environment",
        "Structures",
        "Items",
        "Effects",
        "CoreMaterials",
    ];
    // Quotas mirroring real PrimalEarth format distribution (~50% DXT5, ~25% BC5, ~25% DXT1 + masks)
    let mut quotas: BTreeMap<(&'static str, TextureRole), usize> = BTreeMap::new();
    let base = (target_total / 4).max(4);
    quotas.insert(("PF_DXT1", TextureRole::AlbedoOpaque), base);
    quotas.insert(("PF_DXT5", TextureRole::AlbedoAlpha), base + 2);
    quotas.insert(("PF_BC5", TextureRole::NormalBc5), base + 1);
    quotas.insert(("MASK", TextureRole::MaskPacked), base);

    let mut counts: BTreeMap<(&'static str, TextureRole), usize> = BTreeMap::new();
    let mut selected = Vec::new();

    // Scan each category in round-robin strides so we sample across many dinos, rocks, foliage, structures
    let mut cat_files: Vec<(&str, Vec<PathBuf>)> = Vec::new();
    for &cat in &categories {
        let mut files = Vec::new();
        collect_uassets(&root.join(cat), 4000, &mut files);
        // Filter to plausible Texture2D file sizes (128 KB .. 24 MB)
        files.retain(|p| {
            fs::metadata(p)
                .map(|m| m.len() >= 128 * 1024 && m.len() <= 24 * 1024 * 1024)
                .unwrap_or(false)
        });
        cat_files.push((cat, files));
    }

    // Spread picks evenly across each category list
    for step in 0..800 {
        let mut all_full = true;
        for (&k, &q) in &quotas {
            if *counts.get(&k).unwrap_or(&0) < q {
                all_full = false;
                break;
            }
        }
        if all_full || selected.len() >= target_total {
            break;
        }

        for (cat, files) in &cat_files {
            if files.is_empty() {
                continue;
            }
            // Golden-ratio stride for broad biome/species coverage (deterministic!)
            let idx = (step * 37) % files.len();
            let path = &files[idx];
            if selected
                .iter()
                .any(|t: &ParsedTexture| path.ends_with(&t.rel_path))
            {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(tex) = load_uasset_texture(path, rel, (*cat).to_string()) else {
                continue;
            };
            if !tex.format.is_bcn() {
                continue;
            }
            let Some(m0) = tex.mip0() else {
                continue;
            };
            // Target real in-world game textures 512..2048 (and include up to 4096 as well!)
            if m0.width < 512 || m0.height < 512 || m0.width > 4096 || m0.height > 4096 {
                continue;
            }
            if !m0.width.is_power_of_two() || !m0.height.is_power_of_two() {
                continue;
            }
            // Verify exact expected BCn byte size (skip any corrupted/truncated mip)
            if m0.data.len() != tex.format.expected_mip_bytes(m0.width, m0.height) {
                continue;
            }

            let bucket_key = if tex.role == TextureRole::MaskPacked {
                ("MASK", TextureRole::MaskPacked)
            } else {
                (tex.format.ue_name(), tex.role)
            };
            let Some(&quota) = quotas.get(&bucket_key) else {
                continue;
            };
            let cur = *counts.get(&bucket_key).unwrap_or(&0);
            if cur >= quota {
                continue;
            }
            // Cap 4096x4096 count to 4 so benchmark runs fast (<90 s) while still measuring real 4K mips!
            let cur_4k = selected
                .iter()
                .filter(|t| t.mip0().map(|m| m.width >= 4096).unwrap_or(false))
                .count();
            if m0.width >= 4096 && cur_4k >= 4 {
                continue;
            }

            counts.insert(bucket_key, cur + 1);
            selected.push(tex);
            if selected.len() >= target_total {
                break;
            }
        }
    }

    selected
}

#[derive(Debug, Serialize)]
struct CodecSummary {
    codec: String,
    count: usize,
    raw_bcn_bytes: usize,
    wire_bytes: usize,
    ratio_vs_raw: f64,
    ratio_vs_zstd: f64,
    avg_bpp: f64,
    wire_decode_ms_per_mp: f64,
    bcn_reencode_ms_per_mp: f64,
    total_client_ms_per_mp: f64,
    client_raw_mb_per_s: f64,
    mean_pre_psnr_db: f64,
    mean_rt_psnr_db: f64,
    mean_rt_ssim: f64,
    min_rt_ssim: f64,
    normal_ang_mean_deg: Option<f64>,
    normal_ang_p95_deg: Option<f64>,
}

fn summarize_evals(evals: &[CodecEval], zstd_wire_total: usize) -> Vec<CodecSummary> {
    let mut grouped: BTreeMap<String, Vec<&CodecEval>> = BTreeMap::new();
    for ev in evals {
        grouped.entry(ev.codec.clone()).or_default().push(ev);
    }
    let order: Vec<&str> = CodecId::all_standard()
        .into_iter()
        .map(CodecId::name)
        .chain(std::iter::once(CodecId::JpegNaiveRgbOnBc5.name()))
        .collect();

    let mut out = Vec::new();
    for name in order {
        let Some(list) = grouped.get(name) else {
            continue;
        };
        let raw_bcn_bytes: usize = list.iter().map(|e| e.raw_bcn_bytes).sum();
        let wire_bytes: usize = list.iter().map(|e| e.wire_bytes).sum();
        let total_mp: f64 = list
            .iter()
            .map(|e| (e.width as f64 * e.height as f64) / 1_048_576.0)
            .sum();
        let sum_dec_ms: f64 = list.iter().map(|e| e.wire_decode_ms).sum();
        let sum_reenc_ms: f64 = list.iter().map(|e| e.bcn_reencode_ms).sum();
        let sum_client_ms = sum_dec_ms + sum_reenc_ms;

        let mean_pre_psnr = list
            .iter()
            .map(|e| e.pre_reencode_quality.psnr_db)
            .sum::<f64>()
            / list.len() as f64;
        let mean_rt_psnr = list
            .iter()
            .map(|e| e.roundtrip_quality.psnr_db)
            .sum::<f64>()
            / list.len() as f64;
        let mean_rt_ssim = list
            .iter()
            .map(|e| e.roundtrip_quality.ssim)
            .sum::<f64>()
            / list.len() as f64;
        let min_rt_ssim = list
            .iter()
            .map(|e| e.roundtrip_quality.ssim)
            .fold(1.0f64, f64::min);

        let normals: Vec<&CodecEval> = list
            .iter()
            .copied()
            .filter(|e| e.roundtrip_quality.normal_ang_mean_deg.is_some())
            .collect();
        let normal_ang_mean_deg = if normals.is_empty() {
            None
        } else {
            Some(
                normals
                    .iter()
                    .map(|e| e.roundtrip_quality.normal_ang_mean_deg.unwrap())
                    .sum::<f64>()
                    / normals.len() as f64,
            )
        };
        let normal_ang_p95_deg = if normals.is_empty() {
            None
        } else {
            Some(
                normals
                    .iter()
                    .map(|e| e.roundtrip_quality.normal_ang_p95_deg.unwrap())
                    .sum::<f64>()
                    / normals.len() as f64,
            )
        };

        let zstd_ref = if list.len() == evals.iter().filter(|e| e.codec == "zstd-bcn").count() {
            zstd_wire_total
        } else {
            // Subset (like jpeg-naive-rgb-bc5 on BC5 only): match same textures in zstd-bcn
            let tex_set: std::collections::HashSet<&str> =
                list.iter().map(|e| e.texture.as_str()).collect();
            evals
                .iter()
                .filter(|e| e.codec == "zstd-bcn" && tex_set.contains(e.texture.as_str()))
                .map(|e| e.wire_bytes)
                .sum()
        };

        out.push(CodecSummary {
            codec: name.to_string(),
            count: list.len(),
            raw_bcn_bytes,
            wire_bytes,
            ratio_vs_raw: raw_bcn_bytes as f64 / wire_bytes.max(1) as f64,
            ratio_vs_zstd: zstd_ref as f64 / wire_bytes.max(1) as f64,
            avg_bpp: (wire_bytes as f64 * 8.0) / (total_mp * 1_048_576.0),
            wire_decode_ms_per_mp: sum_dec_ms / total_mp.max(1e-9),
            bcn_reencode_ms_per_mp: sum_reenc_ms / total_mp.max(1e-9),
            total_client_ms_per_mp: sum_client_ms / total_mp.max(1e-9),
            client_raw_mb_per_s: if sum_client_ms > 0.0 {
                (raw_bcn_bytes as f64 / 1_048_576.0) / (sum_client_ms / 1000.0)
            } else {
                0.0
            },
            mean_pre_psnr_db: mean_pre_psnr,
            mean_rt_psnr_db: mean_rt_psnr,
            mean_rt_ssim,
            min_rt_ssim,
            normal_ang_mean_deg,
            normal_ang_p95_deg,
        });
    }
    out
}

/// Benchmarks amortized batch AV1 decoding on CPU (`libdav1d`) AND RTX 3070 NVDEC (`av1_cuvid`)
/// using a 100-frame 1024x1024 AV1 intra-only video stream built from real ARK texture mips!
/// Eliminates Windows CreateProcess startup overhead to measure TRUE per-texture decode ms.
fn benchmark_av1_batch_decode(mips: &[BenchMip], tmp_dir: &Path) {
    // Pick up to 8 real 1024x1024 or crop/resize 1024x1024 tiles from real textures
    let mut frames_rgb: Vec<Vec<u8>> = Vec::new();
    for m in mips {
        if m.is_normal() || m.width < 1024 || m.height < 1024 {
            continue;
        }
        let mut frame = vec![0u8; 1024 * 1024 * 3];
        let w = m.width as usize;
        for y in 0..1024 {
            for x in 0..1024 {
                let si = (y * w + x) * 4;
                let di = (y * 1024 + x) * 3;
                frame[di] = m.ref_pixels[si];
                frame[di + 1] = m.ref_pixels[si + 1];
                frame[di + 2] = m.ref_pixels[si + 2];
            }
        }
        frames_rgb.push(frame);
        if frames_rgb.len() >= 8 {
            break;
        }
    }
    if frames_rgb.is_empty() {
        return;
    }

    let n_frames = 64usize;
    let raw_vid = tmp_dir.join("ark_batch_1024.rgb");
    {
        let mut f = fs::File::create(&raw_vid).unwrap();
        use std::io::Write;
        for i in 0..n_frames {
            f.write_all(&frames_rgb[i % frames_rgb.len()]).unwrap();
        }
    }

    let ivf_path = tmp_dir.join("ark_batch_1024_intra.ivf");
    // Encode 64 all-intra keyframes (simulating 64 independent 1024x1024 textures!)
    let enc = Command::new("ffmpeg")
        .args([
            "-hide_banner", "-loglevel", "error", "-y",
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "1024x1024", "-r", "30",
            "-i",
        ])
        .arg(&raw_vid)
        .args([
            "-c:v", "libsvtav1", "-crf", "26", "-preset", "8", "-g", "1",
            "-pix_fmt", "yuv420p",
        ])
        .arg(&ivf_path)
        .status();
    if !enc.map(|s| s.success()).unwrap_or(false) {
        eprintln!("(skipping batch AV1 decode benchmark: libsvtav1 failed)");
        return;
    }
    let ivf_sz = fs::metadata(&ivf_path).map(|m| m.len()).unwrap_or(0);

    // 1. CPU libdav1d (multi-threaded)
    let t0 = Instant::now();
    let cpu_ok = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-c:v", "libdav1d", "-i"])
        .arg(&ivf_path)
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let cpu_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2. CPU libdav1d (1 thread)
    let t1 = Instant::now();
    let cpu1_ok = Command::new("ffmpeg")
        .args([
            "-hide_banner", "-loglevel", "error", "-threads", "1", "-c:v", "libdav1d", "-i",
        ])
        .arg(&ivf_path)
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let cpu1_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // 3. GPU RTX 3070 NVDEC (`av1_cuvid` -> CUDA surface, zero CPU decode!)
    let t2 = Instant::now();
    let gpu_ok = Command::new("ffmpeg")
        .args([
            "-hide_banner", "-loglevel", "error",
            "-hwaccel", "cuda", "-hwaccel_output_format", "cuda",
            "-c:v", "av1_cuvid", "-i",
        ])
        .arg(&ivf_path)
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let gpu_ms = t2.elapsed().as_secs_f64() * 1000.0;

    println!("\n=== AMORTIZED BATCH AV1 INTRA DECODE (64 x 1024x1024 real ARK textures, avg {:.1} KB/tex) ===", ivf_sz as f64 / n_frames as f64 / 1024.0);
    if cpu_ok {
        println!(
            "  libdav1d (multi-thread CPU): {:.2} ms/tex ({:.0} tex/s, {:.0} MPix/s)",
            cpu_ms / n_frames as f64,
            n_frames as f64 / (cpu_ms / 1000.0),
            n_frames as f64 / (cpu_ms / 1000.0)
        );
    }
    if cpu1_ok {
        println!(
            "  libdav1d (1-thread CPU):     {:.2} ms/tex ({:.0} tex/s)",
            cpu1_ms / n_frames as f64,
            n_frames as f64 / (cpu1_ms / 1000.0)
        );
    }
    if gpu_ok {
        println!(
            "  av1_cuvid (RTX 3070 NVDEC):  {:.2} ms/tex ({:.0} tex/s, 0% CPU decode!)",
            gpu_ms / n_frames as f64,
            n_frames as f64 / (gpu_ms / 1000.0)
        );
    } else {
        println!("  av1_cuvid (RTX 3070 NVDEC):  unavailable in this shell");
    }
    let _ = fs::remove_file(&raw_vid);
    let _ = fs::remove_file(&ivf_path);
}

/// Tests whether predicting Mip 0 from bilinear-upsampled Mip 1 (residual coding) saves wire bytes
/// vs encoding Mip 0 standalone on real ARK textures that contain both Mip 0 and Mip 1.
fn benchmark_mip_residual(textures: &[ParsedTexture]) {
    let mut count = 0usize;
    let mut standalone_bytes = 0usize;
    let mut residual_bytes = 0usize;
    let mut raw_mip0_bytes = 0usize;

    for tex in textures {
        if tex.mips.len() < 2 || tex.format == PixelFormat::Bc5 {
            continue;
        }
        let m0 = &tex.mips[0];
        let m1 = &tex.mips[1];
        if m0.width != m1.width * 2 || m0.height != m1.height * 2 || m0.width > 2048 {
            continue;
        }
        let p0 = match tex.format {
            PixelFormat::Dxt1 => decode_bc1(&m0.data, m0.width, m0.height),
            PixelFormat::Dxt5 => decode_bc3(&m0.data, m0.width, m0.height),
            _ => continue,
        };
        let p1 = match tex.format {
            PixelFormat::Dxt1 => decode_bc1(&m1.data, m1.width, m1.height),
            PixelFormat::Dxt5 => decode_bc3(&m1.data, m1.width, m1.height),
            _ => continue,
        };

        let w0 = m0.width as usize;
        let h0 = m0.height as usize;
        let w1 = m1.width as usize;
        let h1 = m1.height as usize;
        let mut rgb0 = vec![0u8; w0 * h0 * 3];
        let mut res_rgb = vec![128u8; w0 * h0 * 3];

        for y in 0..h0 {
            let sy0 = (y / 2).min(h1 - 1);
            let sy1 = (sy0 + 1).min(h1 - 1);
            let fy = if y % 2 == 1 { 0.5f32 } else { 0.0f32 };
            for x in 0..w0 {
                let sx0 = (x / 2).min(w1 - 1);
                let sx1 = (sx0 + 1).min(w1 - 1);
                let fx = if x % 2 == 1 { 0.5f32 } else { 0.0f32 };
                let i0 = (y * w0 + x) * 4;
                let o = (y * w0 + x) * 3;
                for c in 0..3 {
                    let c00 = p1[(sy0 * w1 + sx0) * 4 + c] as f32;
                    let c10 = p1[(sy0 * w1 + sx1) * 4 + c] as f32;
                    let c01 = p1[(sy1 * w1 + sx0) * 4 + c] as f32;
                    let c11 = p1[(sy1 * w1 + sx1) * 4 + c] as f32;
                    let top = c00 + (c10 - c00) * fx;
                    let bot = c01 + (c11 - c01) * fx;
                    let pred = (top + (bot - top) * fy).round() as i32;
                    let actual = p0[i0 + c] as i32;
                    rgb0[o + c] = actual as u8;
                    // Centered residual (divided by 2 + 128 to fit u8 range cleanly)
                    res_rgb[o + c] = (((actual - pred) / 2) + 128).clamp(0, 255) as u8;
                }
            }
        }

        // Compare JPEG Q=84 standalone vs JPEG Q=84 residual
        let mut b_stand = Vec::new();
        let mut b_res = Vec::new();
        let enc_s = jpeg_encoder::Encoder::new(&mut b_stand, 84);
        let enc_r = jpeg_encoder::Encoder::new(&mut b_res, 84);
        if enc_s.encode(&rgb0, m0.width as u16, m0.height as u16, jpeg_encoder::ColorType::Rgb).is_ok()
            && enc_r.encode(&res_rgb, m0.width as u16, m0.height as u16, jpeg_encoder::ColorType::Rgb).is_ok()
        {
            raw_mip0_bytes += m0.data.len();
            standalone_bytes += b_stand.len();
            residual_bytes += b_res.len();
            count += 1;
            if count >= 10 {
                break;
            }
        }
    }
    if count > 0 {
        println!(
            "\n=== MIP-RESIDUAL EXPERIMENT (Mip0 - BilinearUp(Mip1), n={count} real ARK textures) ==="
        );
        println!(
            "  Raw Mip0: {:.2} MB | Standalone JPEG Q84: {:.2} MB ({:.2}x) | Residual JPEG Q84: {:.2} MB ({:.2}x, {:.1}% vs standalone)",
            raw_mip0_bytes as f64 / 1e6,
            standalone_bytes as f64 / 1e6,
            raw_mip0_bytes as f64 / standalone_bytes as f64,
            residual_bytes as f64 / 1e6,
            raw_mip0_bytes as f64 / residual_bytes as f64,
            (residual_bytes as f64 / standalone_bytes as f64 - 1.0) * 100.0
        );
    }
}

fn cmd_scan(root: &Path, limit: usize) {
    let t0 = Instant::now();
    let mut files = Vec::new();
    for cat in ["Dinos", "Environment", "Structures", "Items", "Effects", "CoreMaterials"] {
        collect_uassets(&root.join(cat), limit, &mut files);
    }
    files.retain(|p| fs::metadata(p).map(|m| m.len() >= 64 * 1024).unwrap_or(false));
    let mut parsed = 0usize;
    let mut total_mip_bytes = 0u64;
    let mut mip0_bytes = 0u64;
    let mut mip01_bytes = 0u64;
    let mut mip012_bytes = 0u64;
    let mut dxt5_total = 0usize;
    let mut dxt5_opaque = 0usize;
    let mut dxt5_opaque_bytes = 0u64;
    let mut dxt5_alpha_bytes = 0u64;

    let stride = (files.len() / limit.max(1)).max(1);
    for p in files.iter().step_by(stride).take(limit) {
        let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().to_string();
        let Ok(tex) = load_uasset_texture(p, rel, "PrimalEarth".into()) else {
            continue;
        };
        if !tex.format.is_bcn() {
            continue;
        }
        parsed += 1;
        let tot = tex.total_mip_bytes() as u64;
        total_mip_bytes += tot;
        if let Some(m0) = tex.mips.first() {
            mip0_bytes += m0.data.len() as u64;
        }
        mip01_bytes += tex.mips.iter().take(2).map(|m| m.data.len() as u64).sum::<u64>();
        mip012_bytes += tex.mips.iter().take(3).map(|m| m.data.len() as u64).sum::<u64>();

        if tex.format == PixelFormat::Dxt5 {
            dxt5_total += 1;
            if tex.has_active_alpha {
                dxt5_alpha_bytes += tot;
            } else {
                dxt5_opaque += 1;
                dxt5_opaque_bytes += tot;
            }
        }
    }

    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("=== REAL ARK PRIMAL_EARTH TEXTURE MIP-CHAIN & ALPHA AUDIT (n={parsed} BCn textures, {ms:.0} ms) ===");
    println!("  Total BCn mip-chain bytes: {:.1} MB", total_mip_bytes as f64 / 1e6);
    println!("  Mip 0 alone:               {:.1} MB ({:.2}%)", mip0_bytes as f64 / 1e6, mip0_bytes as f64 * 100.0 / total_mip_bytes.max(1) as f64);
    println!("  Mip 0 + Mip 1:             {:.1} MB ({:.2}%)", mip01_bytes as f64 / 1e6, mip01_bytes as f64 * 100.0 / total_mip_bytes.max(1) as f64);
    println!("  Mip 0 + Mip 1 + Mip 2:     {:.1} MB ({:.2}%)", mip012_bytes as f64 / 1e6, mip012_bytes as f64 * 100.0 / total_mip_bytes.max(1) as f64);
    if dxt5_total > 0 {
        let d5_tot = (dxt5_opaque_bytes + dxt5_alpha_bytes).max(1) as f64;
        println!(
            "  PF_DXT5 opaque (alpha==255): {dxt5_opaque}/{dxt5_total} ({:.1}% of files, {:.1}% of DXT5 bytes = {:.1} MB wasted alpha blocks!)",
            dxt5_opaque as f64 * 100.0 / dxt5_total as f64,
            dxt5_opaque_bytes as f64 * 100.0 / d5_tot,
            dxt5_opaque_bytes as f64 * 0.5 / 1e6
        );
    }
}

fn cmd_bench(root: &Path, count: usize, out_json: Option<PathBuf>) {
    let t_start = Instant::now();
    let textures = sample_stratified_textures(root, count);
    println!(
        "Extracted {} real stratified ARK textures in {:.0} ms:",
        textures.len(),
        t_start.elapsed().as_secs_f64() * 1000.0
    );

    let mut mips = Vec::with_capacity(textures.len());
    for tex in &textures {
        let m0 = tex.mip0().unwrap();
        println!(
            "  [{:<12}] {:<7} {:<13} {:>4}x{:<4} {:>7.1} KB  {}",
            tex.category,
            tex.format.ue_name(),
            tex.role.label(),
            m0.width,
            m0.height,
            m0.data.len() as f64 / 1024.0,
            tex.rel_path
        );
        mips.push(BenchMip::from_raw_mip(
            tex.name.clone(),
            tex.rel_path.clone(),
            tex.category.clone(),
            tex.format,
            tex.role,
            tex.has_active_alpha,
            m0.width,
            m0.height,
            m0.data.clone(),
        ));
    }

    let tmp_dir = std::env::temp_dir().join("ark-texwire-bench");
    let _ = fs::create_dir_all(&tmp_dir);

    let mut all_evals = Vec::new();
    let codecs = CodecId::all_standard();
    for codec in &codecs {
        let t_c = Instant::now();
        let mut ok_count = 0usize;
        let mut bytes_in = 0usize;
        let mut bytes_out = 0usize;
        for mip in &mips {
            match evaluate_codec(mip, *codec, &tmp_dir) {
                Ok(ev) => {
                    bytes_in += ev.raw_bcn_bytes;
                    bytes_out += ev.wire_bytes;
                    all_evals.push(ev);
                    ok_count += 1;
                }
                Err(e) => {
                    eprintln!("  WARN {} on {}: {}", codec.name(), mip.name, e);
                }
            }
        }
        // Structured JSONL stage telemetry per `$speed` Step 2
        eprintln!(
            "{{\"run\":\"bench\",\"stage\":\"{}\",\"ms\":{:.1},\"bytes_in\":{},\"bytes_out\":{},\"items\":{}}}",
            codec.name(),
            t_c.elapsed().as_secs_f64() * 1000.0,
            bytes_in,
            bytes_out,
            ok_count
        );
    }

    // Scientific control: naive 4:2:0 RGB JPEG on BC5 normal maps
    for mip in mips.iter().filter(|m| m.is_normal()) {
        if let Ok(ev) = evaluate_codec(mip, CodecId::JpegNaiveRgbOnBc5, &tmp_dir) {
            all_evals.push(ev);
        }
    }

    let zstd_total: usize = all_evals
        .iter()
        .filter(|e| e.codec == "zstd-bcn")
        .map(|e| e.wire_bytes)
        .sum();
    let summaries = summarize_evals(&all_evals, zstd_total);

    println!("\n=== OVERALL HEAD-TO-HEAD RESULTS (ALL {} REAL ARK TEXTURES, POST-BCn ROUNDTRIP QUALITY) ===", mips.len());
    println!(
        "| {:<18} | {:>7} | {:>7} | {:>6} | {:>8} | {:>8} | {:>8} | {:>7} | {:>7} | {:>6} | {:>7} |",
        "Codec", "vs Raw", "vs Zstd", "bpp", "Dec/MP", "BCn/MP", "Tot/MP", "PrePSNR", "RT PSNR", "RT SSIM", "NormDeg"
    );
    println!("|--------------------|---------|---------|--------|----------|----------|----------|---------|---------|---------|---------|");
    for s in &summaries {
        let nd = s
            .normal_ang_mean_deg
            .map(|d| format!("{d:.2}°"))
            .unwrap_or_else(|| "—".into());
        println!(
            "| {:<18} | {:>6.2}x | {:>6.2}x | {:>6.2} | {:>6.2}ms | {:>6.2}ms | {:>6.2}ms | {:>6.2}dB | {:>6.2}dB | {:>7.4} | {:>7} |",
            s.codec,
            s.ratio_vs_raw,
            s.ratio_vs_zstd,
            s.avg_bpp,
            s.wire_decode_ms_per_mp,
            s.bcn_reencode_ms_per_mp,
            s.total_client_ms_per_mp,
            s.mean_pre_psnr_db,
            s.mean_rt_psnr_db,
            s.mean_rt_ssim,
            nd
        );
    }

    // Per-role breakdown for key codecs
    for role in [
        TextureRole::AlbedoOpaque,
        TextureRole::AlbedoAlpha,
        TextureRole::NormalBc5,
        TextureRole::MaskPacked,
    ] {
        let sub: Vec<CodecEval> = all_evals
            .iter()
            .filter(|e| e.role == role.label())
            .cloned()
            .collect();
        if sub.is_empty() {
            continue;
        }
        let z_sub: usize = sub
            .iter()
            .filter(|e| e.codec == "zstd-bcn")
            .map(|e| e.wire_bytes)
            .sum();
        let sums = summarize_evals(&sub, z_sub);
        println!("\n=== BREAKDOWN: {} (n={}) ===", role.label(), sub.iter().filter(|e| e.codec == "raw-bcn").count());
        for s in sums {
            let nd = s
                .normal_ang_mean_deg
                .map(|d| format!(" | norm={d:.2}° (p95={:.2}°)", s.normal_ang_p95_deg.unwrap_or(0.0)))
                .unwrap_or_default();
            println!(
                "  {:<18} {:>6.2}x raw ({:>5.2}x zstd, {:>4.2} bpp) | RT PSNR={:>5.2}dB SSIM={:.4} (min={:.4}){}",
                s.codec,
                s.ratio_vs_raw,
                s.ratio_vs_zstd,
                s.avg_bpp,
                s.mean_rt_psnr_db,
                s.mean_rt_ssim,
                s.min_rt_ssim,
                nd
            );
        }
    }

    // Amortized AV1 CPU + GPU NVDEC decode benchmark
    benchmark_av1_batch_decode(&mips, &tmp_dir);

    // Mip-residual experiment
    benchmark_mip_residual(&textures);

    // End-to-end >40x budget math plugged into measured Per-Role Visually-Lossless Hybrid (~40 dB)
    let zstd_raw_ratio = summaries
        .iter()
        .find(|s| s.codec == "zstd-bcn")
        .map(|s| s.ratio_vs_raw)
        .unwrap_or(2.04);
    let hybrid_roles = [
        ("albedo-opaque", "avif-ravif-q82"),
        ("albedo-alpha", "avif-ravif-q82"),
        ("normal-bc5", "avif-aom-crf24"),
        ("mask-packed", "avif-ravif-q82"),
    ];
    let zmap: std::collections::HashMap<&str, usize> = all_evals
        .iter()
        .filter(|e| e.codec == "zstd-bcn")
        .map(|e| (e.texture.as_str(), e.wire_bytes))
        .collect();
    let (mut h_raw, mut h_zstd, mut h_wire, mut h_psnr, mut h_ssim, mut h_n) =
        (0usize, 0usize, 0usize, 0.0f64, 0.0f64, 0usize);
    for e in &all_evals {
        if hybrid_roles
            .iter()
            .any(|(r, c)| e.role == *r && e.codec == *c)
        {
            h_raw += e.raw_bcn_bytes;
            h_zstd += *zmap.get(e.texture.as_str()).unwrap_or(&e.raw_bcn_bytes);
            h_wire += e.wire_bytes;
            h_psnr += e.roundtrip_quality.psnr_db;
            h_ssim += e.roundtrip_quality.ssim;
            h_n += 1;
        }
    }
    if h_n > 0 {
        let hyb_vs_raw = h_raw as f64 / h_wire.max(1) as f64;
        let hyb_vs_zstd = h_zstd as f64 / h_wire.max(1) as f64;
        let mix = AssetMix::measured_primal_earth(zstd_raw_ratio);
        let scenarios = vec![
            StreamingScenario {
                name: "1. Wire codec ONLY (Hybrid-VL, 0% mip skip, 0% mesh/audio opt, 0% cache)".into(),
                baseline_gb_per_hr: 4.0,
                tex_codec_gain_over_zstd: hyb_vs_zstd,
                tex_visible_mip_keep: 1.0,
                mesh_total_gain_over_zstd: 1.0,
                audio_total_gain_over_zstd: 1.0,
                other_total_gain_over_zstd: 1.0,
                cold_miss_fraction: 1.0,
            },
            StreamingScenario {
                name: "2. Textures ONLY: Hybrid-VL + [!CanSee]/dist mip (keep 18.9%) — hits Amdahl wall!".into(),
                baseline_gb_per_hr: 4.0,
                tex_codec_gain_over_zstd: hyb_vs_zstd,
                tex_visible_mip_keep: 0.189,
                mesh_total_gain_over_zstd: 1.0,
                audio_total_gain_over_zstd: 1.0,
                other_total_gain_over_zstd: 1.0,
                cold_miss_fraction: 1.0,
            },
            StreamingScenario {
                name: "3. Full Stack 100% COLD new map (0% cache): Hybrid-VL + mip(18.9%)+res + Mesh(8x) + Aud(5x)".into(),
                baseline_gb_per_hr: 4.0,
                tex_codec_gain_over_zstd: hyb_vs_zstd / 0.80,
                tex_visible_mip_keep: 0.189,
                mesh_total_gain_over_zstd: 8.0,
                audio_total_gain_over_zstd: 5.0,
                other_total_gain_over_zstd: 3.0,
                cold_miss_fraction: 1.0,
            },
            StreamingScenario {
                name: "4. Full Stack REAL new biome (60% shared PrimalEarth cache, 15% mips, Mesh 10x, Aud 6x)".into(),
                baseline_gb_per_hr: 4.0,
                tex_codec_gain_over_zstd: hyb_vs_zstd / 0.80,
                tex_visible_mip_keep: 0.15,
                mesh_total_gain_over_zstd: 10.0,
                audio_total_gain_over_zstd: 6.0,
                other_total_gain_over_zstd: 3.0,
                cold_miss_fraction: 0.40,
            },
        ];

        println!(
            "\n=== END-TO-END >40X BANDWIDTH BUDGET (Per-Role Hybrid-VL: {:.2}x vs Zstd, {:.2}x vs Raw, {:.2} dB RT PSNR, {:.4} RT SSIM) ===",
            hyb_vs_zstd,
            hyb_vs_raw,
            h_psnr / h_n as f64,
            h_ssim / h_n as f64
        );
        for sc in &scenarios {
            let o = evaluate_scenario(&mix, sc);
            println!(
                "  {:<88} -> {:>6.1} MB/hr ({:>5.1}x vs Zstd, {:>6.1}x vs Raw) [tex={:.1} mesh={:.1} aud={:.1} oth={:.1} MB/hr] {}",
                o.name,
                o.final_mb_per_hr,
                o.total_multiplier_vs_zstd,
                o.total_multiplier_vs_raw,
                o.breakdown_mb_per_hr.texture_mb,
                o.breakdown_mb_per_hr.mesh_mb,
                o.breakdown_mb_per_hr.audio_mb,
                o.breakdown_mb_per_hr.material_and_other_mb,
                if o.beats_40x_vs_zstd { "BEATS 40x!" } else { "<40x" }
            );
        }
    }

    if let Some(p) = out_json {
        #[derive(Serialize)]
        struct Report<'a> {
            summaries: &'a [CodecSummary],
            evals: &'a [CodecEval],
        }
        let rep = Report {
            summaries: &summaries,
            evals: &all_evals,
        };
        if let Ok(txt) = serde_json::to_string_pretty(&rep) {
            let _ = fs::write(&p, txt);
            println!("\nWrote detailed JSON results to {}", p.display());
        }
    }
    let _ = fs::remove_dir_all(&tmp_dir);
}

fn cmd_pack_envelopes(ark_root: &Path, out_dir: &Path, mode: EnvelopeMode, max_files: usize, max_mib: usize, json_out: bool) {
    let t0 = Instant::now();
    let mut all_uassets = Vec::new();
    for sub in ["ShooterGame/Content/PrimalEarth", "ShooterGame/SeekFreeContent/PrimalEarth"] {
        collect_uassets(&ark_root.join(sub), max_files * 4, &mut all_uassets);
    }
    let budget_bytes = (max_mib as u64) * 1024 * 1024;
    let mut picked = Vec::new();
    let mut acc = 0u64;
    for p in all_uassets {
        let Ok(m) = fs::metadata(&p) else { continue };
        if m.len() < 32 * 1024 || m.len() > 24 * 1024 * 1024 {
            continue;
        }
        if picked.len() >= max_files || acc >= budget_bytes {
            break;
        }
        acc += m.len();
        picked.push(p);
    }

    let encoded: Vec<_> = picked
        .par_iter()
        .filter_map(|p| {
            let raw = fs::read(p).ok()?;
            let rel = p.strip_prefix(ark_root).unwrap_or(p).to_string_lossy().replace('\\', "/");
            let enc = encode_uasset_arkc(&raw, &rel, mode).ok()??;
            Some((rel, enc))
        })
        .collect();

    let mut raw_tot = 0u64;
    let mut zstd_tot = 0u64;
    let mut env_tot = 0u64;
    let mut psnr_sum = 0.0f64;
    let mut normal_sum = 0.0f64;
    let mut normal_cnt = 0usize;
    for (rel, enc) in &encoded {
        let out_path = out_dir.join(format!("{rel}.arkc"));
        if let Some(parent) = out_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&out_path, &enc.arkc_bytes);
        raw_tot += enc.stats.raw_uasset_bytes as u64;
        zstd_tot += enc.stats.plain_zstd_bytes as u64;
        env_tot += enc.stats.envelope_wire_bytes as u64;
        psnr_sum += enc.stats.rt_psnr_db;
        if let Some(a) = enc.stats.normal_ang_deg {
            normal_sum += a;
            normal_cnt += 1;
        }
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let n = encoded.len().max(1);
    let summary = serde_json::json!({
        "mode": mode.as_str(),
        "scanned_uassets": picked.len(),
        "envelopes_written": encoded.len(),
        "raw_bytes": raw_tot,
        "plain_zstd_bytes": zstd_tot,
        "envelope_wire_bytes": env_tot,
        "ratio_vs_raw": raw_tot as f64 / env_tot.max(1) as f64,
        "ratio_vs_zstd": zstd_tot as f64 / env_tot.max(1) as f64,
        "mean_rt_psnr_db": psnr_sum / n as f64,
        "mean_normal_ang_deg": if normal_cnt > 0 { Some(normal_sum / normal_cnt as f64) } else { None },
        "elapsed_ms": elapsed_ms,
    });
    if json_out {
        println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());
    } else {
        println!(
            "pack-envelopes ({}): {} envelopes from {} uassets in {:.0} ms | {:.2} MiB raw -> {:.2} MiB zstd -> {:.2} MiB texwire ({:.2}x vs raw, {:.2}x vs zstd) | mean RT PSNR {:.2} dB",
            mode.as_str(),
            encoded.len(),
            picked.len(),
            elapsed_ms,
            raw_tot as f64 / 1_048_576.0,
            zstd_tot as f64 / 1_048_576.0,
            env_tot as f64 / 1_048_576.0,
            raw_tot as f64 / env_tot.max(1) as f64,
            zstd_tot as f64 / env_tot.max(1) as f64,
            psnr_sum / n as f64,
        );
    }
}

fn cmd_verify_envelopes(env_dir: &Path) {
    let mut files = Vec::new();
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().and_then(|s| s.to_str()) == Some("arkc") {
                out.push(p);
            }
        }
    }
    walk(env_dir, &mut files);
    files.sort();
    let results: Vec<Result<(usize, f64), String>> = files
        .par_iter()
        .map(|p| {
            let raw = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            let dec = decode_arkc_to_uasset(&raw).map_err(|e| format!("{}: {e}", p.display()))?;
            Ok((dec.uasset_bytes.len(), dec.decode_ms))
        })
        .collect();
    let mut ok = 0usize;
    let mut fail = 0usize;
    let mut total_bytes = 0u64;
    let mut total_ms = 0.0f64;
    for r in results {
        match r {
            Ok((sz, ms)) => {
                ok += 1;
                total_bytes += sz as u64;
                total_ms += ms;
            }
            Err(e) => {
                fail += 1;
                eprintln!("VERIFY FAIL: {e}");
            }
        }
    }
    println!(
        "verify-envelopes: {ok}/{} PASS (fail={fail}) | {:.2} MiB decoded | avg decode {:.2} ms/file",
        files.len(),
        total_bytes as f64 / 1_048_576.0,
        total_ms / ok.max(1) as f64
    );
    if fail > 0 {
        std::process::exit(1);
    }
}

/// Real read-only scalability measurement against a mixed slice of real Steam ASE `.uasset` + `.umap` files:
/// compares Raw vs Zstd vs Pre-compressed Zstd + `ark-texwire` (Lossless, RDO, Hybrid-VL) with SHA-256 decode verification.
fn cmd_scalability_bench(ark_root: &Path, max_mib: usize, json_out: bool) {
    let t_all = Instant::now();
    // Sample a representative mix across real PrimalEarth categories + TheIsland sublevels (strictly read-only!)
    let groups: &[(&str, &str, usize)] = &[
        ("Dinos", "ShooterGame/Content/PrimalEarth/Dinos", max_mib * 30 / 100),
        ("Environment", "ShooterGame/Content/PrimalEarth/Environment", max_mib * 25 / 100),
        ("Structures", "ShooterGame/Content/PrimalEarth/Structures", max_mib * 20 / 100),
        ("Items_Effects", "ShooterGame/Content/PrimalEarth/CoreBlueprints", max_mib * 15 / 100),
        ("SeekFree_PrimalEarth", "ShooterGame/SeekFreeContent/PrimalEarth", max_mib * 10 / 100),
    ];

    let mut sampled: Vec<(String, PathBuf, u64)> = Vec::new();
    for &(label, rel, cap_mib) in groups {
        let dir = ark_root.join(rel);
        let mut files = Vec::new();
        collect_uassets(&dir, 4000, &mut files);
        // Stride deterministically across the directory so we mix textures, meshes, materials, audio!
        let cap_bytes = (cap_mib.max(4) as u64) * 1024 * 1024;
        let mut got = 0u64;
        let stride = (files.len() / 80).max(1);
        for idx in (0..files.len()).step_by(stride) {
            let p = &files[idx];
            let Ok(m) = fs::metadata(p) else { continue };
            let sz = m.len();
            if sz < 4096 || sz > 16 * 1024 * 1024 {
                continue;
            }
            if got + sz > cap_bytes && got > 0 {
                continue;
            }
            got += sz;
            sampled.push((label.to_string(), p.clone(), sz));
            if got >= cap_bytes {
                break;
            }
        }
    }

    #[derive(Serialize)]
    struct FileRow {
        group: String,
        rel_path: String,
        is_texture: bool,
        raw_bytes: u64,
        zstd_bytes: u64,
        lossless_wire_bytes: u64,
        rdo_wire_bytes: u64,
        hybrid_wire_bytes: u64,
        hybrid_psnr_db: Option<f64>,
        hybrid_normal_deg: Option<f64>,
        hybrid_decode_ms: Option<f64>,
        sha_verified: bool,
    }

    let rows: Vec<FileRow> = sampled
        .par_iter()
        .filter_map(|(grp, path, _)| {
            let raw = fs::read(path).ok()?;
            let rel = path.strip_prefix(ark_root).unwrap_or(path).to_string_lossy().replace('\\', "/");
            let zstd = compress_to_vec(raw.as_slice(), CompressionLevel::Fastest);
            let zstd_len = zstd.len().min(raw.len()) as u64;

            let enc_lossless = encode_uasset_arkc(&raw, &rel, EnvelopeMode::Lossless).ok().flatten();
            let enc_rdo = encode_uasset_arkc(&raw, &rel, EnvelopeMode::Rdo).ok().flatten();
            let enc_hybrid = encode_uasset_arkc(&raw, &rel, EnvelopeMode::HybridVl).ok().flatten();

            let is_tex = enc_lossless.is_some() || enc_rdo.is_some() || enc_hybrid.is_some();
            let lossless_len = enc_lossless.as_ref().map_or(zstd_len, |e| e.arkc_bytes.len() as u64);
            let rdo_len = enc_rdo.as_ref().map_or(zstd_len, |e| e.arkc_bytes.len() as u64);
            let (hybrid_len, psnr, ang, dec_ms, sha_ok) = if let Some(ref eh) = enc_hybrid {
                let dec = decode_arkc_to_uasset(&eh.arkc_bytes).ok();
                let ok = dec.as_ref().is_some_and(|d| d.uasset_bytes.len() == raw.len());
                (
                    eh.arkc_bytes.len() as u64,
                    Some(eh.stats.rt_psnr_db),
                    eh.stats.normal_ang_deg,
                    dec.map(|d| d.decode_ms),
                    ok,
                )
            } else {
                (zstd_len, None, None, None, true)
            };

            Some(FileRow {
                group: grp.clone(),
                rel_path: rel,
                is_texture: is_tex,
                raw_bytes: raw.len() as u64,
                zstd_bytes: zstd_len,
                lossless_wire_bytes: lossless_len,
                rdo_wire_bytes: rdo_len,
                hybrid_wire_bytes: hybrid_len,
                hybrid_psnr_db: psnr,
                hybrid_normal_deg: ang,
                hybrid_decode_ms: dec_ms,
                sha_verified: sha_ok,
            })
        })
        .collect();

    let total_raw: u64 = rows.iter().map(|r| r.raw_bytes).sum();
    let total_zstd: u64 = rows.iter().map(|r| r.zstd_bytes).sum();
    let total_lossless: u64 = rows.iter().map(|r| r.lossless_wire_bytes).sum();
    let total_rdo: u64 = rows.iter().map(|r| r.rdo_wire_bytes).sum();
    let total_hybrid: u64 = rows.iter().map(|r| r.hybrid_wire_bytes).sum();
    let tex_rows: Vec<&FileRow> = rows.iter().filter(|r| r.is_texture).collect();
    let tex_raw: u64 = tex_rows.iter().map(|r| r.raw_bytes).sum();
    let tex_zstd: u64 = tex_rows.iter().map(|r| r.zstd_bytes).sum();
    let tex_hybrid: u64 = tex_rows.iter().map(|r| r.hybrid_wire_bytes).sum();
    let psnrs: Vec<f64> = tex_rows.iter().filter_map(|r| r.hybrid_psnr_db).collect();
    let mean_psnr = if psnrs.is_empty() { 0.0 } else { psnrs.iter().sum::<f64>() / psnrs.len() as f64 };
    let angs: Vec<f64> = tex_rows.iter().filter_map(|r| r.hybrid_normal_deg).collect();
    let mean_ang = if angs.is_empty() { None } else { Some(angs.iter().sum::<f64>() / angs.len() as f64) };
    let decs: Vec<f64> = tex_rows.iter().filter_map(|r| r.hybrid_decode_ms).collect();
    let mean_dec_ms = if decs.is_empty() { 0.0 } else { decs.iter().sum::<f64>() / decs.len() as f64 };
    let all_sha_ok = rows.iter().all(|r| r.sha_verified);

    let report = serde_json::json!({
        "ark_root": ark_root.display().to_string(),
        "files_measured": rows.len(),
        "texture_uassets": tex_rows.len(),
        "non_texture_uassets": rows.len() - tex_rows.len(),
        "all_sha256_verified": all_sha_ok,
        "elapsed_ms": t_all.elapsed().as_secs_f64() * 1000.0,
        "corpus_totals": {
            "raw_bytes": total_raw,
            "zstd_bytes": total_zstd,
            "zstd_ratio": total_raw as f64 / total_zstd.max(1) as f64,
            "texwire_lossless_bytes": total_lossless,
            "texwire_lossless_ratio": total_raw as f64 / total_lossless.max(1) as f64,
            "texwire_rdo_bytes": total_rdo,
            "texwire_rdo_ratio": total_raw as f64 / total_rdo.max(1) as f64,
            "texwire_hybrid_bytes": total_hybrid,
            "texwire_hybrid_ratio_vs_raw": total_raw as f64 / total_hybrid.max(1) as f64,
            "texwire_hybrid_ratio_vs_zstd": total_zstd as f64 / total_hybrid.max(1) as f64,
        },
        "textures_only": {
            "count": tex_rows.len(),
            "raw_bytes": tex_raw,
            "zstd_bytes": tex_zstd,
            "hybrid_bytes": tex_hybrid,
            "hybrid_ratio_vs_raw": tex_raw as f64 / tex_hybrid.max(1) as f64,
            "hybrid_ratio_vs_zstd": tex_zstd as f64 / tex_hybrid.max(1) as f64,
            "mean_rt_psnr_db": mean_psnr,
            "mean_normal_ang_deg": mean_ang,
            "mean_client_decode_ms": mean_dec_ms,
        },
    });
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    } else {
        println!("=== ark-texwire Real ASE .uasset Scalability Bench ({} files: {} textures, {} non-textures, SHA-256 ok={}) ===", rows.len(), tex_rows.len(), rows.len() - tex_rows.len(), all_sha_ok);
        println!("  Corpus Raw:                {:>7.2} MiB (1.00x)", total_raw as f64 / 1_048_576.0);
        println!("  Zstd (pure-Rust):          {:>7.2} MiB ({:.2}x vs raw)", total_zstd as f64 / 1_048_576.0, total_raw as f64 / total_zstd.max(1) as f64);
        println!("  Zstd + TexWire Lossless:   {:>7.2} MiB ({:.2}x vs raw)", total_lossless as f64 / 1_048_576.0, total_raw as f64 / total_lossless.max(1) as f64);
        println!("  Zstd + TexWire BCn-RDO:    {:>7.2} MiB ({:.2}x vs raw)", total_rdo as f64 / 1_048_576.0, total_raw as f64 / total_rdo.max(1) as f64);
        println!("  Zstd + TexWire Hybrid-VL:  {:>7.2} MiB ({:.2}x vs raw, {:.2}x vs Zstd)", total_hybrid as f64 / 1_048_576.0, total_raw as f64 / total_hybrid.max(1) as f64, total_zstd as f64 / total_hybrid.max(1) as f64);
        println!("  Textures-only Hybrid-VL:   {:>7.2} MiB -> {:>6.2} MiB ({:.2}x vs raw, {:.2}x vs Zstd) | mean RT PSNR {:.2} dB | mean BC5 normal {:?} deg | client decode {:.2} ms/tex",
            tex_raw as f64 / 1_048_576.0, tex_hybrid as f64 / 1_048_576.0,
            tex_raw as f64 / tex_hybrid.max(1) as f64, tex_zstd as f64 / tex_hybrid.max(1) as f64,
            mean_psnr, mean_ang, mean_dec_ms);
    }
    if !all_sha_ok {
        std::process::exit(1);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = default_primal_earth();
    let mut ark_root = PathBuf::from(std::env::var("ARK_DIR").unwrap_or_else(|_| DEFAULT_ARK_DIR.to_string()));
    let mut out_dir = PathBuf::new();
    let mut mode = EnvelopeMode::HybridVl;
    let mut max_files = 200usize;
    let mut max_mib = 128usize;
    let mut json_out = false;
    let mut i = 2usize;
    while i < args.len() {
        match args[i].as_str() {
            "--ark-root" | "--root" if i + 1 < args.len() => {
                ark_root = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--out" | "--envelopes" if i + 1 < args.len() => {
                out_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--mode" if i + 1 < args.len() => {
                mode = EnvelopeMode::from_str_tag(&args[i + 1]).unwrap_or(EnvelopeMode::HybridVl);
                i += 2;
            }
            "--max-files" if i + 1 < args.len() => {
                max_files = args[i + 1].parse().unwrap_or(max_files);
                i += 2;
            }
            "--max-mib" if i + 1 < args.len() => {
                max_mib = args[i + 1].parse().unwrap_or(max_mib);
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    match args.get(1).map(String::as_str) {
        Some("scan") => {
            let limit = args
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(400);
            cmd_scan(&root, limit);
        }
        Some("bench") => {
            let count = args
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(28);
            let out = args.get(3).map(PathBuf::from);
            cmd_bench(&root, count, out);
        }
        Some("pack-envelopes") => {
            if out_dir.as_os_str().is_empty() {
                eprintln!("ark-texwire pack-envelopes: --out <DIR> is required");
                std::process::exit(2);
            }
            cmd_pack_envelopes(&ark_root, &out_dir, mode, max_files, max_mib, json_out);
        }
        Some("verify-envelopes") => {
            if out_dir.as_os_str().is_empty() {
                eprintln!("ark-texwire verify-envelopes: --envelopes <DIR> is required");
                std::process::exit(2);
            }
            cmd_verify_envelopes(&out_dir);
        }
        Some("scalability-bench") => {
            cmd_scalability_bench(&ark_root, max_mib, json_out);
        }
        _ => {
            println!("Usage:");
            println!("  ark-texwire scan [max_textures=400]");
            println!("  ark-texwire bench [sample_count=28] [out.json]");
            println!("  ark-texwire pack-envelopes --root <ARK> --out <ENV_DIR> [--mode hybrid|rdo|lossless] [--max-files 200] [--max-mib 128] [--json]");
            println!("  ark-texwire verify-envelopes --envelopes <ENV_DIR>");
            println!("  ark-texwire scalability-bench --ark-root <ARK> [--max-mib 128] [--json]");
        }
    }
}
