//! Pure view projection from [`ark_contracts::join::JoinSnapshot`] to the single in-game
//! overlay (top 5-step join strip or slim top mini-strip).
//!
//! Zero private state machine, zero duplicate progress math: reads exclusively from
//! `JoinSnapshot` computed by `crate::join::coordinator` and `ark_contracts::join`.

use ark_contracts::join::{
    InstallMode, JoinSnapshot, JoinStage, MIN_ETA_ITEMS_PER_SEC, MIN_ETA_READ_BPS, StageSubstate,
    display_title, fmt_bytes, fmt_duration, stepper_index,
};

use crate::join::coordinator::OverlayState;

/// Visual accent tone of the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Stuck,
    Failed,
    Done,
}

/// Complete, pure frame ready for painting in the single layered overlay window.
#[derive(Clone, Debug, PartialEq)]
pub struct StripFrame {
    pub compact: bool,
    pub tone: Tone,
    pub finished: bool,
    pub alpha: f32,
    pub title: String,
    /// `(active_step_index, step_labels)` from `ark_contracts::join::stepper_index`.
    pub stepper: Option<(usize, &'static [&'static str])>,
    /// Right of stepper: server label and/or map name.
    pub context: String,
    pub elapsed_s: u64,
    pub fraction: Option<f32>,
    pub left_caption: String,
    pub right_caption: String,
    pub mini_caption: String,
}

impl StripFrame {
    pub fn from_overlay_state(state: &OverlayState) -> Self {
        if state.boot_just_finished {
            return Self {
                compact: true,
                tone: Tone::Done,
                finished: true,
                alpha: state.alpha,
                title: "Main menu ready".to_string(),
                stepper: None,
                context: String::new(),
                elapsed_s: state.boot_elapsed_s,
                fraction: Some(1.0),
                left_caption: format!("{} loaded", fmt_bytes(state.boot_bytes)),
                right_caption: "Done".to_string(),
                mini_caption: "Done".to_string(),
            };
        }
        Self::from_snapshot(&state.snap, state.alpha, state.compact)
    }

    pub fn from_snapshot(snap: &JoinSnapshot, alpha: f32, compact: bool) -> Self {
        let elapsed_s = snap.elapsed_ms / 1000;
        let stage_elapsed_s = snap.stage_elapsed_ms / 1000;

        if snap.stage == JoinStage::InWorld {
            let map = snap
                .map
                .as_deref()
                .map(super::map_key_of_name)
                .map(|k| super::map_display_name(&k))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "the world".to_string());
            let title = format!("Welcome to {map} · joined in {}", fmt_duration(elapsed_s));
            return Self {
                compact: true,
                tone: Tone::Done,
                finished: true,
                alpha,
                title,
                stepper: stepper_index(snap.stage, false),
                context: build_context(snap),
                elapsed_s,
                fraction: Some(1.0),
                left_caption: format!("{} read", fmt_bytes(snap.totals.served_bytes)),
                right_caption: format!("joined in {}", fmt_duration(elapsed_s)),
                mini_caption: "Done".to_string(),
            };
        }

        if snap.stage == JoinStage::Failed {
            let title = display_title(snap);
            let next = snap
                .failure
                .as_ref()
                .map(|f| f.next_step.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Back to the menu".to_string());
            let stage_note = snap
                .failure
                .as_ref()
                .filter(|f| f.stage != JoinStage::Idle)
                .map(|f| f.stage.as_str().replace('_', " "))
                .unwrap_or_default();
            return Self {
                compact: false,
                tone: Tone::Failed,
                finished: false,
                alpha,
                title,
                stepper: None,
                context: build_context(snap),
                elapsed_s,
                fraction: Some(1.0),
                left_caption: next,
                right_caption: stage_note,
                mini_caption: "Failed".to_string(),
            };
        }

        let title = if snap.stage == JoinStage::SyncMods
            && snap.progress.current_item.as_deref() == Some("Unpacking mods")
        {
            match &snap.mods {
                Some(m) if m.total > 0 => format!("Unpacking mods ({}/{})", m.ready, m.total),
                _ => "Unpacking mods".to_string(),
            }
        } else {
            display_title(snap)
        };

        let stepper = if snap.stage == JoinStage::BootGame {
            None
        } else {
            stepper_index(snap.stage, false)
        };
        let context = build_context(snap);

        if let Some(stuck) = &snap.stuck {
            return Self {
                compact,
                tone: Tone::Stuck,
                finished: false,
                alpha,
                title,
                stepper,
                context,
                elapsed_s,
                fraction: snap.progress.fraction,
                left_caption: stuck.summary.clone(),
                right_caption: stuck.next_step.clone(),
                mini_caption: format!("Stalled {}s", stuck.quiet_secs),
            };
        }

        let (left_caption, right_caption, mini_caption) = build_captions(snap, stage_elapsed_s);
        Self {
            compact,
            tone: Tone::Normal,
            finished: false,
            alpha,
            title,
            stepper,
            context,
            elapsed_s,
            fraction: snap.progress.fraction,
            left_caption,
            right_caption,
            mini_caption,
        }
    }
}

fn build_context(snap: &JoinSnapshot) -> String {
    let map_disp = snap
        .map
        .as_deref()
        .filter(|m| !m.is_empty())
        .map(super::map_key_of_name)
        .map(|k| super::map_display_name(&k))
        .filter(|m| !m.is_empty());
    let server = (!snap.target_label.is_empty()).then(|| snap.target_label.clone());
    [server, map_disp]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ")
}

fn fmt_rate(bps: u64) -> String {
    format!("{:.1} MB/s", bps as f64 / 1_048_576.0)
}

fn build_captions(snap: &JoinSnapshot, stage_elapsed_s: u64) -> (String, String, String) {
    let p = &snap.progress;
    let est = if p.expected_is_estimate { "~" } else { "" };

    match snap.stage {
        JoinStage::SyncMods => {
            let source_name = snap
                .mods
                .as_ref()
                .map(|m| m.source.display_name())
                .unwrap_or("SteamCMD");
            let unpacking = p.current_item.as_deref() == Some("Unpacking mods");
            if unpacking {
                let left = match &snap.mods {
                    Some(m) if m.total > 0 => format!("{} of {} mods unpacked", m.ready, m.total),
                    _ => "Unpacking mods…".to_string(),
                };
                let right = if p.bytes_done > 0 {
                    format!("{} from {source_name}  ·  unpacking", fmt_bytes(p.bytes_done))
                } else {
                    "Unpacking mods…".to_string()
                };
                let mini = p.fraction.map_or_else(|| "Unpacking".into(), |f| format!("{:.0}%", f * 100.0));
                return (left, right, mini);
            }
            let left = match (p.bytes_expected, p.fraction) {
                (Some(e), Some(f)) if p.bytes_done < e && p.bytes_done > 0 => {
                    format!("{} / {est}{}  ·  {:.0}%", fmt_bytes(p.bytes_done), fmt_bytes(e), f * 100.0)
                }
                _ if p.bytes_done > 0 => format!("{} downloaded", fmt_bytes(p.bytes_done)),
                _ => p
                    .current_item
                    .clone()
                    .unwrap_or_else(|| format!("Starting {source_name}…")),
            };
            let mut right_parts = Vec::new();
            right_parts.push(source_name.to_string());
            if p.read_bps >= MIN_ETA_READ_BPS {
                right_parts.push(format!("↓ {}", fmt_rate(p.read_bps)));
            }
            if let Some(eta) = p.eta_secs {
                right_parts.push(format!("{est}{} left", fmt_duration(eta)));
            } else if p.bytes_expected.is_some_and(|e| p.bytes_done >= e) {
                right_parts.push("almost done".to_string());
            } else if p.bytes_done == 0 {
                right_parts.push(fmt_duration(stage_elapsed_s));
            }
            let mini = if let Some(f) = p.fraction {
                format!("{:.0}%", f * 100.0)
            } else if p.bytes_done > 0 {
                fmt_bytes(p.bytes_done)
            } else {
                fmt_duration(stage_elapsed_s)
            };
            (left, right_parts.join("  ·  "), mini)
        }
        JoinStage::BootGame | JoinStage::LoadGameData | JoinStage::LoadMap => {
            let bytes_exp = p.bytes_expected.filter(|&e| e > 0);
            let items_exp = p.items_expected.filter(|&e| e > 0);
            let use_items = match (bytes_exp, items_exp) {
                (Some(_), Some(_)) => {
                    p.read_bps < MIN_ETA_READ_BPS
                        && ((p.items_per_sec.is_finite() && p.items_per_sec >= MIN_ETA_ITEMS_PER_SEC)
                            || (p.bytes_done == 0 && p.items_done > 0))
                }
                (None, Some(_)) => true,
                (None, None) => p.bytes_done == 0 && p.items_done > 0,
                (Some(_), None) => false,
            };

            if use_items {
                let left = match (items_exp, p.fraction) {
                    (Some(e), Some(f)) if p.items_done < e => {
                        format!("{} / {est}{} assets  ·  {:.0}%", p.items_done, e, f * 100.0)
                    }
                    _ => format!("{} assets", p.items_done),
                };
                let mut parts = Vec::new();
                if p.items_per_sec.is_finite() && p.items_per_sec >= MIN_ETA_ITEMS_PER_SEC {
                    parts.push(format!("{:.0} assets/s", p.items_per_sec));
                } else {
                    parts.push("from local disk".to_string());
                }
                if let Some(eta) = p.eta_secs {
                    parts.push(format!("{est}{} left", fmt_duration(eta)));
                } else if items_exp.is_some_and(|e| p.items_done >= e) {
                    parts.push("almost done".to_string());
                }
                let mini = match (items_exp, p.fraction) {
                    (Some(e), Some(f)) if p.items_done < e => format!("{:.0}%", f * 100.0),
                    (Some(_), Some(_)) => "almost done".to_string(),
                    _ => format!("{} assets", p.items_done),
                };
                return (left, parts.join("  ·  "), mini);
            }

            let left = match (bytes_exp, p.fraction) {
                (Some(e), Some(f)) if p.bytes_done < e => {
                    format!("{} / {est}{}  ·  {:.0}%", fmt_bytes(p.bytes_done), fmt_bytes(e), f * 100.0)
                }
                _ if p.bytes_done > 0 => format!("{} read", fmt_bytes(p.bytes_done)),
                _ => p
                    .current_item
                    .clone()
                    .unwrap_or_else(|| "Loading assets…".to_string()),
            };
            let mut parts = Vec::new();
            if snap.install_mode == InstallMode::Tiny && p.bytes_done > 0 {
                let disk_pct = ((p.bytes_from_disk as f64 * 100.0) / p.bytes_done as f64).round() as u32;
                parts.push(format!("disk {} ({disk_pct}%)", fmt_bytes(p.bytes_from_disk)));
                if p.bytes_from_network > 0 {
                    parts.push(format!("Steam {}", fmt_bytes(p.bytes_from_network)));
                }
            }
            if p.net_bps >= MIN_ETA_READ_BPS {
                parts.push(format!("↓ {}", fmt_rate(p.net_bps)));
            } else if p.read_bps >= MIN_ETA_READ_BPS {
                parts.push(fmt_rate(p.read_bps));
            }
            if let Some(eta) = p.eta_secs {
                parts.push(format!("{est}{} left", fmt_duration(eta)));
            } else if bytes_exp.is_some_and(|e| p.bytes_done >= e) {
                parts.push("almost done".to_string());
            } else if parts.is_empty() {
                parts.push(fmt_duration(stage_elapsed_s));
            }
            let mini = match (bytes_exp, p.fraction) {
                (Some(e), Some(f)) if p.bytes_done < e => format!("{:.0}%", f * 100.0),
                (Some(_), Some(_)) => "almost done".to_string(),
                _ if p.bytes_done > 0 => fmt_bytes(p.bytes_done),
                _ => fmt_duration(stage_elapsed_s),
            };
            (left, parts.join("  ·  "), mini)
        }
        _ => {
            let note = match snap.substate {
                _ if ark_contracts::join::game_is_loading(snap) => "Loading ARK's game files",
                StageSubstate::ConnectOpenSent => "Opening connection",
                StageSubstate::ConnectBrowseEntered => "Starting network travel",
                StageSubstate::ConnectChallenge => "Server challenge",
                StageSubstate::ConnectTicketSigned => "Signing Steam auth ticket",
                StageSubstate::ConnectWelcome => "Server accepted connection",
                StageSubstate::ConnectModList => "Verifying server mod list",
                StageSubstate::HandoverWaitingNewOwner => "Waiting for handover server",
                StageSubstate::SpawnWaitingPawn => "Waiting for survivor pawn",
                StageSubstate::SpawnCharacterCreation => "Select a spawn point in ARK",
                _ => match snap.stage {
                    JoinStage::QueryServer => "Reading server info and mod list",
                    JoinStage::UpdatePayload => "Verifying signed OpenARK update",
                    JoinStage::ConnectServer => "Network handshake",
                    _ => "",
                },
            };
            let right = if snap.substate == StageSubstate::SpawnCharacterCreation {
                String::new()
            } else {
                fmt_duration(stage_elapsed_s)
            };
            (note.to_string(), right.clone(), right)
        }
    }
}
