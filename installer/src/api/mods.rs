//! `mods status` and `mods install`: subscribed Workshop mods, sized, for Tiny.
//!
//! Tiny players often have ARK uninstalled in Steam, and Steam then never
//! downloads their mods: its workshop load reports "(0 installed, 0 needed)"
//! while the app is absent (subscription refreshes only, no download ever).
//! So this command does not wait for Steam's client. It reads the
//! subscriptions Steam already recorded (`appworkshop_346110.acf`, manifest
//! gids included), sizes each item from Steam's public published-file API,
//! and installs the bytes from whichever source already has them:
//! the full install (Path A copy), a Steam-downloaded tree, anonymous
//! SteamCMD in one batch (Path B, no login), or Steam's CDN via the cached
//! item manifest + depot key. Progress goes to stderr.

use super::{Arg, Command, Ctx};
use crate::patcher::inspect_status;
use crate::workshop_install::{self, ModStatus, PlanSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use steam_content::{SteamRoot, ASE_APP_ID};

pub const PUBLISHED_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ModsArgs {
    /// Install into / report on the full Steam install instead of Tiny.
    pub full: bool,
    /// Skip the Steam web API size lookup (local data only).
    pub offline: bool,
    /// Also install the mods this server requires (map/server name or host:query_port).
    pub server: Option<String>,
    /// Also install these Workshop ids (comma-separated), e.g. a mod a server added live.
    pub id: Option<String>,
}

#[derive(Serialize)]
pub struct ModRow {
    pub id: u64,
    pub title: String,
    pub manifest_gid: u64,
    pub download_bytes: u64,
    pub outdated: bool,
    pub downloaded_in_steam: bool,
    pub installed_locally: bool,
    pub local_bytes: u64,
    pub steam_bytes: u64,
    pub state: String,
    pub pending_reason: Option<String>,
}

#[derive(Serialize)]
pub struct ModsStatusOut {
    pub steam_root: Option<PathBuf>,
    pub tiny_dir: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub target_dir: Option<PathBuf>,
    pub target_kind: String,
    pub total_download_bytes: u64,
    pub total_local_bytes: u64,
    pub pending_count: usize,
    pub mods: Vec<ModRow>,
}

#[derive(Serialize)]
pub struct InstalledRow {
    pub id: u64,
    pub title: String,
    pub bytes: u64,
    pub source: String,
}

#[derive(Serialize)]
pub struct PendingRow {
    pub id: u64,
    pub title: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct ErrorRow {
    pub id: u64,
    pub title: String,
    pub error: String,
}

#[derive(Serialize)]
pub struct ModsInstallOut {
    pub target_dir: PathBuf,
    pub target_kind: String,
    pub installed: Vec<InstalledRow>,
    pub already_installed: Vec<u64>,
    pub downloaded_bytes: u64,
    pub pending: Vec<PendingRow>,
    pub errors: Vec<ErrorRow>,
}

struct Resolved {
    steam: SteamRoot,
    steam_root: PathBuf,
    tiny_dir: Option<PathBuf>,
    game_dir: Option<PathBuf>,
    target_dir: PathBuf,
    target_kind: String,
    copies: Vec<PathBuf>,
}

fn resolve(ctx: &Ctx, full: bool) -> Result<Resolved, String> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let steam_root = st
        .steam_root
        .clone()
        .or_else(|| ctx.cfg.steam_root_override.clone())
        .or_else(|| SteamRoot::discover().ok().map(|s| s.path().to_path_buf()))
        .ok_or("Steam isn't installed. Install Steam and sign in to the account that owns ARK first.")?;
    let steam = SteamRoot::at(steam_root.clone());
    // Copy sources only need a Mods folder with complete mods; a leftover
    // Content/Mods from an uninstalled ARK still counts (the exe may be gone).
    let full_mods = st.game_dir.as_ref().map(|d| mods_dir_of(d)).filter(|d| d.is_dir());
    let tiny_mods = st.stream_dir.as_ref().map(|d| mods_dir_of(d));
    if full {
        let dir = st
            .game_dir
            .clone()
            .filter(|_| st.game_dir_valid)
            .ok_or_else(|| st.game_dir_error.clone().unwrap_or_else(|| "No full ARK install found.".into()))?;
        let copies = tiny_mods.into_iter().filter(|m| m != &mods_dir_of(&dir)).collect();
        Ok(Resolved { steam, steam_root, tiny_dir: st.stream_dir.clone(), game_dir: st.game_dir.clone(), target_dir: dir, target_kind: "full".into(), copies })
    } else {
        let dir = st
            .stream_dir
            .clone()
            .filter(|_| st.stream_dir_valid)
            .ok_or_else(|| st.stream_dir_error.clone().unwrap_or_else(|| "No Tiny folder available. Run `OpenARK.exe tiny install` first.".into()))?;
        let copies = full_mods.into_iter().filter(|m| m != &mods_dir_of(&dir)).collect();
        Ok(Resolved { steam, steam_root, tiny_dir: st.stream_dir.clone(), game_dir: st.game_dir.clone(), target_dir: dir, target_kind: "tiny".into(), copies })
    }
}

fn mods_dir_of(root: &Path) -> PathBuf {
    root.join("ShooterGame/Content/Mods")
}

fn state_of(m: &ModStatus) -> String {
    if m.installed_locally && m.outdated {
        "update available".into()
    } else if m.installed_locally {
        "installed".into()
    } else if m.pending_reason.is_some() {
        "pending".into()
    } else if m.downloaded {
        "downloaded in Steam, not installed here".into()
    } else {
        "not installed here — downloads anonymously on install".into()
    }
}

fn rows(statuses_in: Vec<ModStatus>) -> (Vec<ModRow>, u64, u64, usize) {
    let mut total_download = 0u64;
    let mut total_local = 0u64;
    let mut pending = 0usize;
    let out = statuses_in
        .iter()
        .map(|m| {
            if !m.installed_locally {
                total_download = total_download.saturating_add(m.download_bytes);
            }
            total_local = total_local.saturating_add(m.local_bytes);
            if m.pending_reason.is_some() && !m.installed_locally {
                pending += 1;
            }
            ModRow {
                id: m.id,
                title: m.title.clone(),
                manifest_gid: m.gid,
                download_bytes: m.download_bytes,
                outdated: m.outdated,
                downloaded_in_steam: m.downloaded,
                installed_locally: m.installed_locally,
                local_bytes: m.local_bytes,
                steam_bytes: m.remote_bytes,
                state: state_of(m),
                pending_reason: m.pending_reason.clone(),
            }
        })
        .collect();
    (out, total_download, total_local, pending)
}

/// Parse `GetPublishedFileDetails` JSON: id -> (title, file_size).
pub fn parse_published_details(json: &str) -> BTreeMap<u64, (String, u64)> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return BTreeMap::new() };
    let Some(items) = v["response"]["publishedfiledetails"].as_array() else { return BTreeMap::new() };
    items
        .iter()
        .filter_map(|item| {
            let id = item["publishedfileid"].as_u64().or_else(|| item["publishedfileid"].as_str().and_then(|s| s.parse().ok()))?;
            let size = item["file_size"].as_u64().or_else(|| item["file_size"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
            let title = item["title"].as_str().unwrap_or("").to_string();
            Some((id, (title, size)))
        })
        .collect()
}

/// Steam-published sizes/titles for `ids` (empty on any failure or offline).
#[cfg(windows)]
pub fn fetch_sizes(ids: &[u64]) -> BTreeMap<u64, (String, u64)> {
    if ids.is_empty() {
        return BTreeMap::new();
    }
    let mut body = format!("itemcount={}", ids.len());
    for (i, id) in ids.iter().enumerate() {
        body.push_str(&format!("&publishedfileids[{i}]={id}"));
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .build()
        .into();
    let Ok(mut resp) = agent
        .post(PUBLISHED_DETAILS_URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(body.as_bytes())
    else {
        return BTreeMap::new();
    };
    let Ok(text) = resp.body_mut().with_config().limit(1 << 20).read_to_string() else {
        return BTreeMap::new();
    };
    parse_published_details(&text)
}

#[cfg(not(windows))]
pub fn fetch_sizes(_ids: &[u64]) -> BTreeMap<u64, (String, u64)> {
    BTreeMap::new()
}

fn sizes_for(steam: &SteamRoot, offline: bool) -> BTreeMap<u64, (String, u64)> {
    if offline {
        return BTreeMap::new();
    }
    let ids: Vec<u64> = steam
        .workshop_items(ASE_APP_ID)
        .map(|items| items.iter().map(|i| i.id).collect())
        .unwrap_or_default();
    fetch_sizes(&ids)
}

fn fmt_mb(bytes: u64) -> String {
    format!("{} MB", bytes as f64 / 1_000_000.0)
}

pub struct ModsStatus;
impl Command for ModsStatus {
    type Args = ModsArgs;
    type Output = ModsStatusOut;
    const NAME: &'static str = "mods status";
    const SUMMARY: &'static str = "Subscribed Workshop mods with Steam download sizes and Tiny install state";
    const ARGS: &'static [Arg] = &[
        Arg::flag("full", "Report on the full Steam install instead of Tiny"),
        Arg::flag("offline", "Skip the Steam web API size lookup"),
    ];
    fn run(ctx: &Ctx, args: ModsArgs) -> Result<ModsStatusOut, String> {
        let r = resolve(ctx, args.full)?;
        let target_mods = mods_dir_of(&r.target_dir);
        let sizes = sizes_for(&r.steam, args.offline);
        let statuses = workshop_install::statuses(&r.steam, &target_mods, r.tiny_dir.as_deref(), &sizes);
        let (mods, total_download, total_local, pending) = rows(statuses);
        Ok(ModsStatusOut {
            steam_root: Some(r.steam_root),
            tiny_dir: r.tiny_dir,
            game_dir: r.game_dir,
            target_dir: Some(r.target_dir),
            target_kind: r.target_kind,
            total_download_bytes: total_download,
            total_local_bytes: total_local,
            pending_count: pending,
            mods,
        })
    }
    fn text(v: &Value) -> String {
        let mut out = vec![format!(
            "Mods in {} ({})",
            v["target_dir"].as_str().unwrap_or("-"),
            v["target_kind"].as_str().unwrap_or("tiny")
        )];
        for m in v["mods"].as_array().into_iter().flatten() {
            let size = if m["installed_locally"].as_bool() == Some(true) {
                format!("{} on disk", fmt_mb(m["local_bytes"].as_u64().unwrap_or(0)))
            } else if m["download_bytes"].as_u64().unwrap_or(0) > 0 {
                format!("{} to download", fmt_mb(m["download_bytes"].as_u64().unwrap_or(0)))
            } else {
                "size unknown".into()
            };
            out.push(format!(
                "  {:<14} {:<32} {} [{}]",
                m["id"].as_u64().unwrap_or(0),
                m["title"].as_str().unwrap_or(""),
                size,
                m["state"].as_str().unwrap_or("")
            ));
            if let Some(reason) = m["pending_reason"].as_str() {
                if m["installed_locally"].as_bool() != Some(true) {
                    out.push(format!("    {reason}"));
                }
            }
        }
        out.push(format!(
            "Total: {} to download, {} on disk ({} pending)",
            fmt_mb(v["total_download_bytes"].as_u64().unwrap_or(0)),
            fmt_mb(v["total_local_bytes"].as_u64().unwrap_or(0)),
            v["pending_count"].as_u64().unwrap_or(0)
        ));
        out.join("\n")
    }
}

fn source_label(source: &PlanSource) -> String {
    workshop_install::source_label(source)
}

pub struct ModsInstall;
impl Command for ModsInstall {
    type Args = ModsArgs;
    type Output = ModsInstallOut;
    const NAME: &'static str = "mods install";
    const SUMMARY: &'static str = "Install subscribed Workshop mods into Tiny (copy, unpack, or download from Steam) with sizes and progress";
    const ARGS: &'static [Arg] = &[
        Arg::flag("full", "Install into the full Steam install instead of Tiny"),
        Arg::flag("offline", "Skip the Steam web API size lookup (downloads still use Steam's CDN)"),
        Arg::text("server", "Also install the mods this server requires (name from `servers` or host:query_port)"),
        Arg::text("id", "Also install these Workshop ids (comma-separated)"),
    ];
    fn run(ctx: &Ctx, args: ModsArgs) -> Result<ModsInstallOut, String> {
        // Runs while ARK is open (Jon, 2026-12-13): new mods land in their own folders and
        // installed ones are skipped; a locked file fails that one mod, not the command.
        let r = resolve(ctx, args.full)?;
        let target_mods = mods_dir_of(&r.target_dir);
        std::fs::create_dir_all(&target_mods).map_err(|e| format!("Could not create {}: {e}", target_mods.display()))?;
        let sizes = sizes_for(&r.steam, args.offline);
        let mut server_mods = match &args.server {
            Some(raw) => crate::server_info::query_server_advertised(&super::servers::resolve(ctx, raw)?),
            None => Vec::new(),
        };
        for raw in args.id.as_deref().unwrap_or("").split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let id: u64 = raw.parse().map_err(|_| format!("Bad Workshop id '{raw}'."))?;
            if !server_mods.iter().any(|m| m.id == id) {
                server_mods.push(steam_content::modcache::AdvertisedMod::bare(id));
            }
        }
        let outcome = workshop_install::install_missing(&r.steam, &target_mods, &r.copies, &sizes, &server_mods, true, &|msg| {
            eprintln!("mods install: {msg}");
        });
        let mut downloaded_bytes = outcome.downloaded_bytes;
        // SteamCMD rows report the published size downloaded, not unpacked bytes.
        for (id, _, _) in &outcome.installed {
            if let Some((_, size)) = sizes.get(id) {
                if outcome.installed.iter().any(|(i, _, s)| i == id && s.contains("anonymously")) {
                    downloaded_bytes = downloaded_bytes.saturating_add(*size);
                }
            }
        }
        let title_of = |id: u64| sizes.get(&id).map(|(t, _)| t.clone()).unwrap_or_default();
        let installed: Vec<InstalledRow> = outcome
            .installed
            .iter()
            .map(|(id, bytes, source)| InstalledRow { id: *id, title: title_of(*id), bytes: *bytes, source: source.clone() })
            .collect();
        let _ = source_label;
        let already = outcome.already_installed;
        let pending: Vec<PendingRow> = outcome
            .pending
            .iter()
            .map(|(id, reason)| PendingRow { id: *id, title: title_of(*id), reason: reason.clone() })
            .collect();
        let errors: Vec<ErrorRow> = outcome
            .errors
            .iter()
            .map(|(id, error)| ErrorRow { id: *id, title: title_of(*id), error: error.clone() })
            .collect();
        Ok(ModsInstallOut {
            target_dir: r.target_dir,
            target_kind: r.target_kind,
            downloaded_bytes,
            installed,
            already_installed: already,
            pending,
            errors,
        })
    }
    fn text(v: &Value) -> String {
        let mut out = vec![format!(
            "Mods in {} ({})",
            v["target_dir"].as_str().unwrap_or("-"),
            v["target_kind"].as_str().unwrap_or("tiny")
        )];
        for m in v["installed"].as_array().into_iter().flatten() {
            out.push(format!(
                "  installed {} {} ({} {})",
                m["id"].as_u64().unwrap_or(0),
                m["title"].as_str().unwrap_or(""),
                fmt_mb(m["bytes"].as_u64().unwrap_or(0)),
                m["source"].as_str().unwrap_or("")
            ));
        }
        for id in v["already_installed"].as_array().into_iter().flatten() {
            out.push(format!("  already installed {}", id.as_u64().unwrap_or(0)));
        }
        for m in v["pending"].as_array().into_iter().flatten() {
            out.push(format!("  pending {} {}: {}", m["id"].as_u64().unwrap_or(0), m["title"].as_str().unwrap_or(""), m["reason"].as_str().unwrap_or("")));
        }
        for m in v["errors"].as_array().into_iter().flatten() {
            out.push(format!("  failed {} {}: {}", m["id"].as_u64().unwrap_or(0), m["title"].as_str().unwrap_or(""), m["error"].as_str().unwrap_or("")));
        }
        out.push(format!(
            "Done: {} installed, {} downloaded from Steam.",
            v["installed"].as_array().map(|a| a.len()).unwrap_or(0),
            fmt_mb(v["downloaded_bytes"].as_u64().unwrap_or(0))
        ));
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Game;
    use crate::patcher::PatcherConfig;

    const ACF: &str = r#""AppWorkshop"
{
	"appid"		"346110"
	"WorkshopItemsInstalled" { }
	"WorkshopItemDetails"
	{
		"562231559"
		{
			"manifest"		"2695186346546327458"
			"timeupdated"		"1449190404"
			"subscribedby"		"130483399"
			"latest_timeupdated"		"1449190404"
			"latest_manifest"		"2695186346546327458"
		}
	}
}
"#;

    fn fixture() -> (PathBuf, Ctx, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("openark-mods-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&root);
        let steam_root = root.join("Steam");
        std::fs::create_dir_all(steam_root.join("steamapps/workshop")).unwrap();
        std::fs::create_dir_all(steam_root.join("depotcache")).unwrap();
        std::fs::write(steam_root.join("steamapps/workshop/appworkshop_346110.acf"), ACF).unwrap();
        // Full install with the mod already unpacked (Path A source).
        let game_dir = root.join("ARK");
        let mods = mods_dir_of(&game_dir);
        std::fs::create_dir_all(mods.join("562231559")).unwrap();
        std::fs::create_dir_all(game_dir.join("ShooterGame/Binaries/Win64")).unwrap();
        std::fs::write(game_dir.join("ShooterGame/Binaries/Win64/ShooterGame.exe"), b"exe").unwrap();
        std::fs::write(mods.join("562231559/mod.info"), b"info").unwrap();
        std::fs::write(mods.join("562231559/data.bin"), b"payload").unwrap();
        std::fs::write(mods.join("562231559.mod"), b"descriptor").unwrap();
        let tiny = root.join("ARK (Stream)");
        let cfg = PatcherConfig {
            steam_root_override: Some(steam_root.clone()),
            game_dir_override: Some(game_dir.clone()),
            stream_dir_override: Some(tiny.clone()),
            payload_dir_override: Some(root.join("payloads")),
            stream_origin_url: None,
            ram_mb: None,
            steam_running_override: Some(false),
        };
        let ctx = Ctx::new(cfg, Game::Ase, false);
        (root, ctx, game_dir, tiny)
    }

    #[test]
    fn status_lists_subscribed_mods_anonymously_downloadable_offline() {
        let (root, ctx, _game, tiny) = fixture();
        let out = ModsStatus::run(&ctx, ModsArgs { full: false, offline: true, server: None, id: None }).unwrap();
        assert_eq!(out.target_kind, "tiny");
        assert_eq!(out.target_dir.as_deref(), Some(tiny.as_path()));
        assert_eq!(out.mods.len(), 1);
        assert_eq!(out.mods[0].id, 562_231_559);
        assert_eq!(out.mods[0].manifest_gid, 2_695_186_346_546_327_458);
        assert!(!out.mods[0].installed_locally);
        // Not pending: Path B (anonymous SteamCMD) can fetch it with no login.
        assert!(out.mods[0].pending_reason.is_none());
        assert!(out.mods[0].state.contains("anonymously"), "{}", out.mods[0].state);
        assert_eq!(out.pending_count, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn install_copies_from_full_install_into_scratch_tiny() {
        let (root, ctx, _game, tiny) = fixture();
        let out = ModsInstall::run(&ctx, ModsArgs { full: false, offline: true, server: None, id: None }).unwrap();
        assert_eq!(out.errors.len(), 0, "{:?}", out.errors.iter().map(|e| &e.error).collect::<Vec<_>>());
        assert_eq!(out.installed.len(), 1, "pending: {:?}", out.pending.iter().map(|p| &p.reason).collect::<Vec<_>>());
        assert_eq!(out.installed[0].id, 562_231_559);
        assert!(out.installed[0].bytes > 0);
        let target_mods = mods_dir_of(&tiny);
        assert_eq!(std::fs::read(target_mods.join("562231559/data.bin")).unwrap(), b"payload");
        assert!(workshop_install::local_mod_installed(&target_mods, 562_231_559));
        // Second run reports it already installed.
        let out2 = ModsInstall::run(&ctx, ModsArgs { full: false, offline: true, server: None, id: None }).unwrap();
        assert_eq!(out2.already_installed, vec![562_231_559]);
        assert!(out2.installed.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn published_details_parse_sizes_and_titles() {
        let json = r#"{"response":{"publishedfiledetails":[
            {"publishedfileid":"562231559","result":1,"file_size":"394474","title":"Bright Torches","hcontent_file":"2695186346546327458"},
            {"publishedfileid":2863707757,"file_size":3478569,"title":"Better Map"}
        ]}}"#;
        let sizes = parse_published_details(json);
        assert_eq!(sizes[&562_231_559], ("Bright Torches".into(), 394_474));
        assert_eq!(sizes[&2_863_707_757], ("Better Map".into(), 3_478_569));
        assert!(parse_published_details("not json").is_empty());
    }
}
