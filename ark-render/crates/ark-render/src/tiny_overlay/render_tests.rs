//! Offscreen frames of the unified join overlay painters:
//! `TINY_OVERLAY_RENDER_DIR=<dir> cargo test --lib -p ark-render --profile fast render_panel_pngs -- --ignored`.

use ark_contracts::join::{
    FailureKind, InstallMode, JoinFailure, JoinSnapshot, JoinStage, ModSyncSummary, ModTransferSource,
    ProgressMetric, StageSubstate, StuckInfo, StuckReason, compute_progress,
};

use super::strip::StripFrame;
use super::window::Painter;

const MB: u64 = 1 << 20;

fn composite_png(p: &mut Painter) -> Vec<u8> {
    let (w, h) = (p.surface.w as u32, p.surface.h as u32);
    let (pad, ow, oh) = (32u32, w + 64, h + 64);
    let px = p.surface.px().to_vec();
    let mut rgb = Vec::with_capacity((ow * oh * 3) as usize);
    for y in 0..oh {
        for x in 0..ow {
            let bg = [6 + y * 10 / oh, 8 + y * 12 / oh, 12 + y * 16 / oh];
            let s = if (pad..pad + w).contains(&x) && (pad..pad + h).contains(&y) {
                px[((y - pad) * w + x - pad) as usize]
            } else {
                0
            };
            let a = s >> 24;
            let ch = [(s >> 16) & 0xff, (s >> 8) & 0xff, s & 0xff];
            for i in 0..3 {
                rgb.push((ch[i] + bg[i] * (255 - a) / 255).min(255) as u8);
            }
        }
    }
    png_rgb(ow, oh, &rgb)
}

fn demo_frames() -> Vec<(&'static str, StripFrame)> {
    let mut gd_cold = ProgressMetric {
        bytes_done: 1_500 * MB,
        bytes_expected: Some(4_608 * MB),
        bytes_from_disk: 420 * MB,
        bytes_from_network: 1_080 * MB,
        read_bps: 23 * MB,
        net_bps: 21 * MB,
        expected_is_estimate: true,
        ..Default::default()
    };
    compute_progress(&mut gd_cold, false);

    let mut gd_warm = ProgressMetric {
        items_done: 18_400,
        items_expected: Some(30_800),
        items_per_sec: 1_450.0,
        ..Default::default()
    };
    compute_progress(&mut gd_warm, false);

    let mut map_p = ProgressMetric {
        bytes_done: 412 * MB,
        bytes_expected: Some(870 * MB),
        bytes_from_disk: 292 * MB,
        bytes_from_network: 120 * MB,
        read_bps: 19 * MB,
        net_bps: 14 * MB,
        ..Default::default()
    };
    compute_progress(&mut map_p, false);

    let mut mod_p = ProgressMetric {
        bytes_done: 240 * MB,
        bytes_expected: Some(600 * MB),
        bytes_from_network: 240 * MB,
        read_bps: 18 * MB,
        net_bps: 18 * MB,
        items_done: 3,
        items_expected: Some(8),
        ..Default::default()
    };
    compute_progress(&mut mod_p, false);

    let cases = vec![
        (
            "1-sync-mods",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                stage: JoinStage::SyncMods,
                elapsed_ms: 28_000,
                stage_elapsed_ms: 25_000,
                progress: mod_p,
                mods: Some(ModSyncSummary {
                    ready: 3,
                    total: 8,
                    source: ModTransferSource::SteamCmd,
                    items: Vec::new(),
                }),
                ..Default::default()
            },
            false,
        ),
        (
            "2-load-game-data-cold",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                stage: JoinStage::LoadGameData,
                elapsed_ms: 95_000,
                stage_elapsed_ms: 65_000,
                progress: gd_cold,
                mods: Some(ModSyncSummary {
                    ready: 8,
                    total: 8,
                    source: ModTransferSource::SteamCmd,
                    items: Vec::new(),
                }),
                ..Default::default()
            },
            false,
        ),
        (
            "3-load-game-data-warm",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                stage: JoinStage::LoadGameData,
                elapsed_ms: 15_000,
                stage_elapsed_ms: 12_000,
                progress: gd_warm,
                mods: Some(ModSyncSummary {
                    ready: 8,
                    total: 8,
                    source: ModTransferSource::AlreadyReady,
                    items: Vec::new(),
                }),
                ..Default::default()
            },
            false,
        ),
        (
            "4-load-map",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                map: Some("TheIsland".into()),
                stage: JoinStage::LoadMap,
                elapsed_ms: 140_000,
                stage_elapsed_ms: 22_000,
                progress: map_p,
                ..Default::default()
            },
            false,
        ),
        (
            "5-in-world-mini",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                map: Some("TheIsland".into()),
                stage: JoinStage::InWorld,
                elapsed_ms: 162_000,
                ..Default::default()
            },
            true,
        ),
        (
            "6-stuck",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                stage: JoinStage::ConnectServer,
                substate: StageSubstate::ConnectTicketSigned,
                elapsed_ms: 25_000,
                stage_elapsed_ms: 22_000,
                stuck: Some(StuckInfo {
                    reason: StuckReason::HandshakeTimeout,
                    quiet_secs: 22,
                    summary: "Waiting on server after Steam auth ticket (22s)".into(),
                    next_step: "Check server availability and password".into(),
                    top_frames: Vec::new(),
                }),
                ..Default::default()
            },
            false,
        ),
        (
            "7-failed-wrong-password",
            JoinSnapshot {
                install_mode: InstallMode::Tiny,
                target_label: "147.135.6.166:7777".into(),
                stage: JoinStage::Failed,
                elapsed_ms: 4_000,
                failure: Some(JoinFailure {
                    kind: FailureKind::InvalidPassword,
                    stage: JoinStage::ConnectServer,
                    summary: "Invalid server password".into(),
                    next_step: "Check the server password and try joining again".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            false,
        ),
    ];

    cases
        .into_iter()
        .map(|(name, snap, compact)| (name, StripFrame::from_snapshot(&snap, 1.0, compact)))
        .collect()
}

#[test]
#[ignore]
fn render_panel_pngs() {
    let dir = std::path::PathBuf::from(std::env::var("TINY_OVERLAY_RENDER_DIR").expect("set TINY_OVERLAY_RENDER_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let frames = demo_frames();
    for scale in [1.0f32, 1.3] {
        let mut sp = Painter::new(scale, super::strippaint::STRIP_W, super::strippaint::STRIP_H).expect("strip surface");
        let mut mp = Painter::new(scale, super::ministrip::MINI_W, super::ministrip::MINI_H).expect("mini surface");
        for (name, frame) in &frames {
            if frame.compact {
                super::ministrip::paint_mini(&mut mp, frame, 700);
                std::fs::write(dir.join(format!("overlay-{name}@{scale}x.png")), composite_png(&mut mp)).unwrap();
            } else {
                super::strippaint::paint_strip(&mut sp, frame, 700);
                std::fs::write(dir.join(format!("overlay-{name}@{scale}x.png")), composite_png(&mut sp)).unwrap();
            }
        }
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
