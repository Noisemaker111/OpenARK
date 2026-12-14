//! Offscreen frames of the real painters: `TINY_OVERLAY_RENDER_DIR=<dir> cargo test --lib -p ark-render
//! --profile fast render_panel_pngs -- --ignored`. Composited over a dark scene like a black load screen.

use super::strip::{JoinSnapshot, JoinTracker, StripView};
use super::window::{BASE_H, BASE_W, Painter};
use super::{Counters, StageSizes, View, progress};
use crate::join_overlay::JoinPhase;

const MB: u64 = 1 << 20;

/// Painter surface over a near-black vertical gradient, as PNG bytes.
fn composite_png(p: &mut Painter) -> Vec<u8> {
    let (w, h) = (p.surface.w as u32, p.surface.h as u32);
    let (pad, ow, oh) = (32u32, w + 64, h + 64);
    let px = p.surface.px().to_vec();
    let mut rgb = Vec::with_capacity((ow * oh * 3) as usize);
    for y in 0..oh {
        for x in 0..ow {
            let bg = [6 + y * 10 / oh, 8 + y * 12 / oh, 12 + y * 16 / oh];
            let s = if (pad..pad + w).contains(&x) && (pad..pad + h).contains(&y) { px[((y - pad) * w + x - pad) as usize] } else { 0 };
            let a = s >> 24;
            let ch = [(s >> 16) & 0xff, (s >> 8) & 0xff, s & 0xff];
            for i in 0..3 {
                rgb.push((ch[i] + bg[i] * (255 - a) / 255).min(255) as u8);
            }
        }
    }
    png_rgb(ow, oh, &rgb)
}

fn snap(phase: JoinPhase, map: &str, hide_at_ms: Option<u64>) -> JoinSnapshot {
    JoinSnapshot { phase, target: "147.135.6.166:7777".into(), map: map.into(), started_ms: 0, hide_at_ms }
}

/// Strip frames driven through the real tracker: `(name, view)`.
pub(super) fn strip_frames() -> Vec<(&'static str, StripView)> {
    let mut sizes = StageSizes::default();
    sizes.record("mods:147.135.6.166:7777", 2_050 * MB, 70_000);
    sizes.record("map:theisland", 870 * MB, 25_000);
    let mut out = Vec::new();
    let c = |served: u64, origin: u64, net: u64| Counters { served: served * MB, from_origin: origin * MB, network: net * MB };

    let mut t = JoinTracker::default();
    let connect = snap(JoinPhase::Connecting, "", None);
    t.update(3_000, Some(&connect), c(300, 40, 30), &mut sizes);
    out.push(("strip-1-connecting", t.view(4_000, Some(&connect)).unwrap()));

    // The before.png moment: 6 mods, 1:12 in, mostly from the local cache.
    let mods = snap(JoinPhase::LoadingMods { mod_count: 6 }, "", None);
    t.update(10_000, Some(&mods), c(300, 40, 30), &mut sizes);
    for i in 0..=62u64 {
        t.update(10_000 + i * 1_000, Some(&mods), c(300 + 1_412 * i / 62, 40 + 232 * i / 62, 30 + 170 * i / 62), &mut sizes);
    }
    out.push(("strip-2-loading-mods", t.view(72_000, Some(&mods)).unwrap()));

    let map = snap(JoinPhase::LoadingMap, "TheIsland", None);
    t.update(80_000, Some(&map), c(1_712, 272, 210), &mut sizes);
    for i in 0..=20u64 {
        t.update(80_000 + i * 1_000, Some(&map), c(1_712 + 412 * i / 20, 272 + 120 * i / 20, 210 + 90 * i / 20), &mut sizes);
    }
    out.push(("strip-3-loading-map", t.view(100_000, Some(&map)).unwrap()));

    let spawning = snap(JoinPhase::Spawning, "TheIsland", None);
    t.update(104_000, Some(&spawning), c(2_124, 392, 300), &mut sizes);
    t.update(110_000, Some(&spawning), c(2_200, 400, 310), &mut sizes);
    let done = snap(JoinPhase::Spawning, "TheIsland", Some(112_000));
    t.update(110_000, Some(&done), c(2_200, 400, 310), &mut sizes);
    out.push(("strip-4-in-the-world", t.view(110_500, Some(&done)).unwrap()));

    let failed = snap(JoinPhase::Failed { reason: "Server unreachable via A2S".into() }, "", Some(9_000));
    let mut t2 = JoinTracker::default();
    t2.update(4_000, Some(&failed), c(0, 0, 0), &mut sizes);
    out.push(("strip-5-failed", t2.view(4_000, Some(&failed)).unwrap()));
    out
}

#[test]
#[ignore]
fn render_panel_pngs() {
    let dir = std::path::PathBuf::from(std::env::var("TINY_OVERLAY_RENDER_DIR").expect("set TINY_OVERLAY_RENDER_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let island = Some("The Island".to_string());
    let path = Some("Maps/TheIslandSubMaps/…/AB_A1_Near.umap".to_string());
    let frames = [
        ("1-boot-first-run", View { stage_index: 0, map_name: None, title: "Starting ARK".into(),
            progress: progress(96 * MB, 70 * MB, None, 31.0 * MB as f64, false), elapsed_s: 3,
            now_path: Some("PrimalEarth/CoreBlueprints/…/PrimalItem_Base.uasset".into()), finished: false, alpha: 1.0, compact: false }, 900),
        ("2-menu-ready", View { stage_index: 1, map_name: None, title: "Main menu ready".into(),
            progress: progress(223 * MB, 0, Some(223 * MB), 0.0, true), elapsed_s: 4, now_path: None, finished: true, alpha: 1.0, compact: true }, 0),
        ("3-loading-island-known-size", View { stage_index: 2, map_name: island.clone(), title: "Loading The Island".into(),
            progress: progress(412 * MB, 260 * MB, Some(870 * MB), 18.4 * MB as f64, false), elapsed_s: 23,
            now_path: path.clone(), finished: false, alpha: 1.0, compact: false }, 700),
        ("4-loading-island-first-run", View { stage_index: 2, map_name: island.clone(), title: "Loading The Island".into(),
            progress: progress(412 * MB, 412 * MB, None, 18.4 * MB as f64, false), elapsed_s: 23,
            now_path: path, finished: false, alpha: 1.0, compact: false }, 1500),
        ("6-loading-island-world-on-screen", View { stage_index: 2, map_name: island.clone(), title: "Loading The Island".into(),
            progress: progress(612 * MB, 300 * MB, Some(870 * MB), 18.4 * MB as f64, false), elapsed_s: 30,
            now_path: None, finished: false, alpha: 1.0, compact: true }, 700),
        ("5-in-the-world", View { stage_index: 3, map_name: island, title: "Welcome to The Island".into(),
            progress: progress(870 * MB, 300 * MB, Some(870 * MB), 0.0, true), elapsed_s: 48, now_path: None, finished: true, alpha: 1.0, compact: true }, 0),
    ];
    let strips = strip_frames();
    for scale in [1.0f32, 1.3] {
        let mut p = Painter::new(scale, BASE_W as f32, BASE_H as f32).expect("GDI surfaces");
        let mut mini = Painter::new(scale, super::ministrip::MINI_W, super::ministrip::MINI_H).expect("GDI surfaces");
        for (name, v, anim) in &frames {
            // Compact views are what the window draws as the top strip.
            let (kind, painter) = if v.compact { ("mini", &mut mini) } else { ("panel", &mut p) };
            if v.compact {
                super::ministrip::paint_mini(painter, v, *anim);
            } else {
                painter.paint(v, *anim);
            }
            std::fs::write(dir.join(format!("{kind}-{name}@{scale}x.png")), composite_png(painter)).unwrap();
        }
        let mut sp = Painter::new(scale, super::strippaint::STRIP_W, super::strippaint::STRIP_H).expect("GDI surfaces");
        for (name, v) in &strips {
            super::strippaint::paint_strip(&mut sp, v, 700);
            std::fs::write(dir.join(format!("{name}@{scale}x.png")), composite_png(&mut sp)).unwrap();
        }
        // Mod download panel with fake mods (Stage 23.8 proof frame).
        let mv = fake_mod_view();
        let mut mp = Painter::new(scale, BASE_W as f32, super::modpaint::height_units(&mv)).expect("GDI surfaces");
        super::modpaint::paint_mods(&mut mp, &mv, 700);
        std::fs::write(dir.join(format!("panel-mods-fake@{scale}x.png")), composite_png(&mut mp)).unwrap();
    }
}

fn fake_mod_view() -> crate::mod_panel::ModView {
    use crate::mod_panel::model::ModRow;
    let row = |id: u64, title: &str, status: u32, got: u64, total: u64, stalled: bool| ModRow {
        id,
        title: title.to_string(),
        status,
        got,
        total,
        frac: (total > 0).then(|| (got as f32 / total as f32).min(0.99)),
        stalled,
    };
    crate::mod_panel::ModView {
        rows: vec![
            row(731604991, "Boat Mods", 5, 412_000_000, 870_000_000, false),
            row(1404697612, "Some Big Dinos", 5, 96_000_000, 300_000_000, false),
            row(885273935, "Plochemicals", 6, 0, 0, false),
            row(889745138, "Awesome SpyGlass", 4, 0, 0, false),
            row(761959008, "Peekaboo", 1, 54_000_000, 54_000_000, false),
            row(924578205, "Structures Plus", 1, 900_000_000, 900_000_000, false),
            row(555000111, "Slow Workshop Pack", 5, 12_000_000, 240_000_000, true),
        ],
        ready: 2,
        total_mods: 7,
        done_bytes: 1_474_000_000,
        total_bytes: Some(2_364_000_000),
        frac: Some(0.62),
        bytes_per_sec: 18_400_000.0,
        eta_s: Some(49),
        stalled: false,
        finished: false,
        alpha: 1.0,
        elapsed_s: 38,
        title: "Installing mods".to_string(),
    }
}

fn png_rgb(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    use std::io::Write;
    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    let mut raw = Vec::with_capacity(rgb.len() + h as usize);
    for row in rgb.chunks((w * 3) as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&raw).unwrap();
    let idat = z.finish().unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    out
}
