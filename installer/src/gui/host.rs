//! The window: a Rune host over `AppState` and the server `Directory`. It turns
//! what this PC, the servers and the game report into `openark_ui`'s model and
//! runs what the screens ask for. `CpuFirst::Only`: no GPU while ARK runs.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ark_contracts::client_options;
use ark_contracts::join::{FailureKind, JoinStage};
use openark_ui::content::FEATURES;
use openark_ui::maps;
use openark_ui::model::{
    Action, Directory as ListState, Fix, ModList, Page, PlayState, Progress, Removal, Server as Row, Toggle, UiModel,
    Update, format_bytes,
};
use rune::{App as RuneApp, AppSpec, CpuFirst, NetworkStatus, TextEdit, Tx, Waker, WindowOptions};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;

use super::directory::{self, Directory};
use super::library::{Event, JobKind};
use super::tiny_walkthrough::{self, Step};
use super::{AppState, ConfirmAction, SyncState, disk, wide};
use crate::cli::GuiLaunchArgs;
use crate::game::PatchModule;
use crate::launcher::Server;

const SINGLE_INSTANCE_ID: &str = "com.noisemakerjon.openark";
const STORE_URL: &str = "https://store.steampowered.com/app/346110/";
const STEAM_URL: &str = "https://store.steampowered.com/about/";
const NOTICE_SECS: f64 = 5.0;
/// Wait this long after the last keystroke before asking Steam about a mod search.
const SEARCH_PAUSE_SECS: f64 = 0.4;

struct Host {
    app: AppState,
    dir: Directory,
    offline: bool,
    focused: bool,
    screenshot: bool,
    /// The notice on screen and when it goes away.
    notice: Option<(String, f64)>,
    mod_query: (String, f64),
    scanned: bool,
    prompt_open: bool,
    pad: pad::Reader,
    logged_error: Option<String>,
    logged_busy: Option<String>,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

impl Host {
    fn new(args: GuiLaunchArgs, live: bool) -> Self {
        let screenshot = args.screenshot_path.is_some();
        let app = AppState::new(args);
        let mut dir = Directory::new(live, None);
        dir.set_history(&app.recent, crate::launcher::steam_favorites(app.status.steam_root.as_deref()));
        Self {
            app,
            dir,
            offline: false,
            focused: true,
            screenshot,
            notice: None,
            mod_query: (String::new(), 0.0),
            scanned: false,
            prompt_open: false,
            pad: pad::Reader::default(),
            logged_error: None,
            logged_busy: None,
        }
    }

    fn note_problems(&mut self) {
        if self.logged_error != self.app.error_message {
            if let Some(err) = self.app.error_message.as_deref() {
                crate::app_crash::note_error("ui", err);
            }
            self.logged_error.clone_from(&self.app.error_message);
        }
        if self.logged_busy != self.app.busy_message {
            if let Some(busy) = self.app.busy_message.as_deref() {
                crate::app_crash::note(format!("busy {busy}"));
            }
            self.logged_busy.clone_from(&self.app.busy_message);
        }
    }

    fn server(&self, key: &str) -> Option<Server> {
        let mut server = self.dir.servers.iter().find(|s| s.key() == key)?.clone();
        if let Some(info) = self.dir.info.get(key) {
            if !info.map.is_empty() {
                server.map.clone_from(&info.map);
            }
        }
        Some(server)
    }

    fn rescan_mods(&mut self) {
        self.dir.scan_installed(self.app.status.game_dir.clone(), self.app.status.steam_root.clone());
    }
}

fn open_external(target: &str) {
    if cfg!(test) {
        return;
    }
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide("open").as_ptr(),
            wide(target).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOW,
        );
    }
}

fn pick_folder(title: &str) -> Option<PathBuf> {
    crate::app_crash::pause_ui_watchdog(true);
    let picked = unsafe {
        let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let title = wide(title);
        let mut info: BROWSEINFOW = std::mem::zeroed();
        info.lpszTitle = title.as_ptr();
        info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let list = SHBrowseForFolderW(&info);
        let mut picked = None;
        if !list.is_null() {
            let mut buffer = [0u16; 1024];
            if SHGetPathFromIDListW(list, buffer.as_mut_ptr()) != 0 {
                let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
                picked = Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])));
            }
            CoTaskMemFree(list as *const c_void);
        }
        CoUninitialize();
        picked
    };
    crate::app_crash::pause_ui_watchdog(false);
    picked
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------- What the screens show

fn problem(title: &str, body: impl Into<String>, fix: Fix, label: &str) -> PlayState {
    PlayState::Problem { title: title.into(), body: body.into(), fix, fix_label: label.into() }
}

/// An error from a button or a job, said plainly with the one next step.
fn error_state(raw: &str) -> PlayState {
    let low = raw.to_ascii_lowercase();
    if raw == super::play::REMOVED_FROM_FRIENDS {
        problem("You're not on the friends list", raw, Fix::Retry, "Check again")
    } else if low.contains("battleye") {
        problem("This server uses BattlEye", raw, Fix::OpenSteam, "Open Steam")
    } else if low.contains("steam") && (low.contains("sign in") || low.contains("open steam") || low.contains("not installed")) {
        problem("Open Steam first", raw, Fix::OpenSteam, "Open Steam")
    } else if low.contains("doesn't own ark") || low.contains("does not own ark") {
        problem("This Steam account doesn't own ARK", raw, Fix::OpenSteamStore, "See ARK on Steam")
    } else if low.contains("folder") || low.contains("space") || low.contains("disk") {
        problem("Choose a different folder", raw, Fix::PickFolder, "Choose a folder")
    } else if low.contains("repair") || low.contains("checksum") || low.contains("corrupt") || low.contains("preflight") {
        problem("Game files need a quick fix", raw, Fix::RepairFiles, "Fix the files")
    } else if low.contains("password") {
        problem("Wrong server password", raw, Fix::Password, "Type it again")
    } else if low.contains("unreachable") || low.contains("offline") || low.contains("network") || low.contains("timed out") {
        problem("No connection", raw, Fix::CheckAgain, "Try again")
    } else {
        problem("ARK didn't start", raw, Fix::Retry, "Try again")
    }
}

/// Why a join failed, in words a player can act on.
fn join_failure(kind: Option<FailureKind>, crashed: bool) -> PlayState {
    let retry = |title, body: &str| problem(title, body, Fix::Retry, "Try again");
    match kind {
        Some(FailureKind::InvalidPassword) => problem(
            "Wrong password",
            "The server turned it down. Check it with whoever invited you; you only need to type it once.",
            Fix::Password,
            "Type it again",
        ),
        Some(FailureKind::RemovedFromFriends) => {
            problem("You're not on the friends list", super::play::REMOVED_FROM_FRIENDS, Fix::Retry, "Check again")
        }
        Some(FailureKind::ServerFull) => retry("The server is full", "Try again in a few minutes, or pick another server."),
        Some(FailureKind::ModMismatch) => retry("Your mods don't match the server", "The server changed a mod. Joining again downloads the new one."),
        Some(FailureKind::ModSyncFailed) => retry("A mod didn't download", "Check your connection and free space, then join again."),
        Some(FailureKind::ServerUnreachable) => retry("The server didn't answer", "It may be restarting. Try again in a minute, or pick another server."),
        Some(FailureKind::ConnectionTimeout) => retry("The server took too long", "Try again, or pick a server with a lower ping."),
        Some(FailureKind::ConnectionLost) => retry("The connection dropped", "Check your internet, then join again."),
        Some(FailureKind::OutdatedClient) => problem("ARK needs an update", "Let Steam finish updating ARK, then join again.", Fix::OpenSteam, "Open Steam"),
        Some(FailureKind::LoadFailed | FailureKind::PayloadError) => {
            problem("ARK couldn't load", "Some game files are out of step. Fixing them takes a moment.", Fix::RepairFiles, "Fix the files")
        }
        Some(FailureKind::TinySetupFailed) => retry("The small install didn't finish", "Check your connection and free space, then try again."),
        _ if crashed => retry("ARK closed unexpectedly", "Join again to carry on where you were."),
        _ => retry("Couldn't join", "ARK stopped before you got in. Join again."),
    }
}

fn walk_state(walk: &tiny_walkthrough::Walkthrough) -> PlayState {
    let numbered = |title: &str| match walk.step.number(walk.from_full) {
        Some((n, of)) => format!("Step {n} of {of}: {title}"),
        None => title.into(),
    };
    let step = |title: &str, body: String, button: Option<&str>, waiting: bool, dismiss: &str| PlayState::Step {
        title: numbered(title),
        body,
        button: button.map(Into::into),
        waiting,
        dismiss: dismiss.into(),
    };
    match &walk.step {
        Step::Unlock => {
            let waited_long = walk.waited().is_some_and(|w| w >= tiny_walkthrough::OWNERSHIP_HINT_AFTER);
            let mut body = "Steam shows an Install window for ARK: click the blue Install button. This lets Steam hand OpenARK the game files.".to_string();
            if waited_long {
                body.push_str(" Still waiting: if Steam asks you to buy ARK, this account doesn't own it.");
            }
            let button = if walk.steam_opened() { "Open Steam again" } else { "Open Steam" };
            step("Say yes to ARK in Steam", body, Some(button), walk.steam_opened(), "Cancel")
        }
        Step::StopDownload => step(
            "Now stop Steam's big download",
            "Steam asks \"Would you like to uninstall ARK?\" — click Uninstall. It only stops the full download. Don't use Pause: a paused download keeps the space.".into(),
            Some("Show Uninstall again"),
            true,
            "Cancel",
        ),
        Step::Install { from_local, .. } => {
            let done = walk.progress.done.load(Ordering::Relaxed);
            let total = walk.progress.total.load(Ordering::Relaxed);
            let setting_up = walk.progress.setting_up.load(Ordering::Relaxed);
            let bytes_per_sec = walk.read_bps();
            PlayState::Working(Progress {
                title: numbered(if setting_up { "Finishing setup" } else { "Setting up the small install" }),
                detail: if *from_local {
                    "Using the ARK already on this PC. Your full game isn't changed.".into()
                } else {
                    "Downloading the starter files from Steam. Maps arrive as you play.".into()
                },
                done,
                total,
                bytes_per_sec,
                eta_secs: (bytes_per_sec > 0 && total > done).then(|| (total - done) / bytes_per_sec),
                cancellable: !setting_up,
            })
        }
        Step::FreeSpace { bytes } => step(
            "The small install is ready",
            format!(
                "You can delete the full ARK now to free about {}. The small install keeps working, and your settings are already copied. This is up to you.",
                format_bytes(*bytes)
            ),
            Some("Uninstall full ARK"),
            walk.steam_opened(),
            "Keep both",
        ),
        Step::Ready { note } => {
            let join = walk.join.as_ref().map(|s| maps::display(&s.map)).filter(|m| !m.is_empty());
            let body = match (&join, note) {
                (Some(map), _) => format!("Next stop: {map}."),
                (None, Some(note)) => (*note).to_string(),
                (None, None) => "ARK is set up.".into(),
            };
            step("ARK is ready", body, Some(if join.is_some() { "Join" } else { "Launch ARK" }), false, "Close")
        }
        Step::Failed(message) => match disk::classify_download_error(message) {
            disk::DownloadFailureKind::NotOwned => problem("This Steam account doesn't own ARK", message.as_str(), Fix::OpenSteamStore, "See ARK on Steam"),
            disk::DownloadFailureKind::NetworkLost => problem("The download stopped", "It carries on from where it was.", Fix::Retry, "Carry on"),
            disk::DownloadFailureKind::DiskFull => problem(
                "That drive is full",
                format!(
                    "{} has {} free; the small install needs {}.",
                    disk::drive_label(&walk.tiny),
                    format_bytes(disk::free_bytes_at(&walk.tiny).unwrap_or(0)),
                    format_bytes(disk::SMALL_ARK_REQUIRED_BYTES)
                ),
                Fix::PickDrive,
                "Pick another drive",
            ),
            disk::DownloadFailureKind::Other => problem("Setup stopped", message.as_str(), Fix::Retry, "Try again"),
        },
    }
}

fn play_state(app: &AppState) -> PlayState {
    if let Some(walk) = app.tiny_walk.as_ref() {
        return walk_state(walk);
    }
    if let Some(low) = app.low_disk_space.as_ref() {
        return problem(
            "Not enough space",
            format!("{} has {} free; this needs {}.", low.drive, format_bytes(low.free_bytes), format_bytes(low.needed_bytes)),
            Fix::PickDrive,
            "Pick another drive",
        );
    }
    if let Some(err) = app.error_message.as_deref() {
        return error_state(err);
    }
    let working = |title: String, detail: String| Progress { title, detail, ..Progress::default() };
    if let Some(busy) = app.busy_message.as_deref() {
        return PlayState::Working(working(busy.to_string(), "Getting ARK ready.".into()));
    }
    if let Some(status) = app.game_status.as_ref() {
        match status.snapshot.stage {
            JoinStage::Idle | JoinStage::InWorld | JoinStage::Closed => {}
            stage @ (JoinStage::Failed | JoinStage::Crashed) => {
                return join_failure(status.snapshot.failure.as_ref().map(|f| f.kind), stage == JoinStage::Crashed);
            }
            _ => {
                let p = &status.snapshot.progress;
                return PlayState::Working(Progress {
                    done: p.bytes_done,
                    total: p.bytes_expected.unwrap_or(0),
                    bytes_per_sec: p.net_bps.max(p.read_bps),
                    eta_secs: p.eta_secs,
                    ..working(status.line.clone(), "ARK switches straight into the game.".into())
                });
            }
        }
    }
    if !app.status.game_dir_valid && !app.tiny_ready() {
        return PlayState::NoArk { owns_hint: app.status.steam_root.is_some() };
    }
    if app.sync_state() == SyncState::NeedsRepair {
        let reason = app.sync_repair_reason().unwrap_or_else(|| "Some OpenARK game files are missing.".into());
        return problem("Game files need a quick fix", reason, Fix::RepairFiles, "Fix the files");
    }
    PlayState::Ready
}

/// The update to offer: not one that was put aside or that failed to install.
pub(super) fn update_offer(app: &AppState) -> Option<Update> {
    let candidate = app.available_update.as_ref()?;
    let dismissed = app.dismissed_update_tag.as_deref() == Some(candidate.tag.as_str());
    if app.update_blocked(&candidate.tag) || (dismissed && !app.lib.updating) {
        return None;
    }
    Some(Update {
        version: candidate.tag.clone(),
        size: if candidate.payload.is_none() && candidate.size > 0 { format_bytes(candidate.size) } else { String::new() },
        installing: app.lib.updating,
    })
}

fn server_rows(host: &Host) -> Vec<Row> {
    let dir = &host.dir;
    dir.servers
        .iter()
        .map(|s| {
            let key = s.key();
            let info = dir.info.get(&key);
            let facts = dir.facts.get(&key);
            let pick = |live: Option<&String>, known: &String| live.filter(|v| !v.is_empty()).unwrap_or(known).clone();
            Row {
                name: pick(info.map(|i| &i.name), &s.name),
                map: pick(info.map(|i| &i.map), &s.map),
                players: info.map(|i| (i.players.into(), i.max.into())),
                ping_ms: info.map(|i| u32::try_from(i.ping).unwrap_or(u32::MAX)),
                online: if info.is_some() { Some(true) } else { dir.silent.contains(&key).then_some(false) },
                pve: facts.and_then(|f| f.pve),
                day: facts.and_then(|f| f.day),
                password: info.map(|i| i.locked),
                battleye: facts.and_then(|f| f.battleye),
                openark: s.is_cluster() || facts.is_some_and(|f| f.openark),
                official: facts.is_some_and(|f| f.official),
                mods: info.map(|i| i.mods.iter().map(|m| m.id).collect()).unwrap_or_default(),
                featured: s.is_cluster(),
                favorite: dir.is_favorite(&key),
                last_played: dir.last_played(s),
                key,
            }
        })
        .collect()
}

/// Ask for the pictures the screens can show now.
fn want_art(host: &mut Host, ui: &UiModel) {
    let current = ui.current().map(|c| c.map.clone()).unwrap_or_default();
    let thumbs: BTreeSet<&str> = ui.servers.iter().map(|s| s.map.as_str()).chain(["Ragnarok", "TheIsland"]).collect();
    for map in thumbs {
        if let Some((key, url)) = maps::art(map, false) {
            host.dir.want_picture(key, url);
        }
    }
    for map in [current.as_str(), "TheIsland", "Ragnarok"] {
        if let Some((key, url)) = maps::art(map, true) {
            host.dir.want_picture(key, url);
        }
    }
}

/// Look up and list the mods the screens can show now.
fn want_mods(host: &mut Host, ui: &mut UiModel) {
    let mut ids: BTreeSet<u64> = ui.servers.iter().filter(|s| s.featured).flat_map(|s| s.mods.iter().copied()).collect();
    ids.extend(ui.current().into_iter().flat_map(|s| s.mods.iter().copied()));
    ids.extend(host.dir.popular.iter().copied());
    ids.extend(host.dir.installed.keys().copied());
    ids.extend(ui.selected_mod);
    let ids: Vec<u64> = ids.into_iter().collect();
    host.dir.want_mods(&ids);
    ui.mods = ids.iter().filter_map(|&id| host.dir.item(id).map(|m| (id, m))).collect();
    ui.popular_mods.clone_from(&host.dir.popular);
}

fn settings_rows(app: &AppState) -> Vec<Toggle> {
    let mut rows: Vec<Toggle> = client_options::OPTIONS
        .iter()
        .enumerate()
        .map(|(i, (label, _))| Toggle { label: (*label).into(), hint: String::new(), on: app.lib.options.0[i] })
        .collect();
    rows.push(Toggle {
        label: "Send crash and join reports".into(),
        hint: "Crashes, freezes and join steps. No names, IPs or passwords.".into(),
        on: app.lib.diagnostics,
    });
    rows.push(Toggle { label: "Play with the small install".into(), hint: "Uses the small copy of ARK even if the full game is here.".into(), on: app.prefs.tiny_install });
    rows
}

fn sync(ui: &mut UiModel, host: &mut Host) {
    host.app.aliases.clone_from(&host.dir.aliases);
    host.app.lib.info.clone_from(&host.dir.info);
    ui.version = crate::releases::display_version(crate::releases::VERSION);
    ui.now = now_unix();
    ui.offline = host.offline;
    ui.directory = if host.offline {
        ListState::Unavailable
    } else if host.dir.refreshing {
        ListState::Loading
    } else if directory::full_list() {
        ListState::Ready
    } else {
        ListState::Partial
    };
    ui.servers = server_rows(host);
    want_art(host, ui);
    want_mods(host, ui);

    let app = &host.app;
    ui.play = play_state(app);
    ui.password.open = app.prompt.is_some();
    ui.password.server = app.prompt.as_ref().map_or_else(String::new, |s| {
        ui.servers.iter().find(|r| r.key == s.key()).map_or_else(|| s.name.clone(), Row::title)
    });
    ui.password.visible = app.password_visible;
    ui.password.remember = app.password_remember;
    ui.password.saved = app.password_saved;
    if ui.password.open != host.prompt_open {
        host.prompt_open = ui.password.open;
        ui.password.edit = TextEdit::default();
        ui.password.edit.text = app.password.clone();
    }
    ui.update = update_offer(app);
    ui.settings = settings_rows(app);
    ui.small_install = app.prefs.tiny_install;
    let folder = if app.prefs.tiny_install { &app.status.stream_dir } else { &app.status.game_dir };
    ui.game_folder = folder.as_ref().map_or_else(|| "No ARK folder found".into(), |p| p.display().to_string());
    ui.removable = [(app.status.perf_installed, Removal::Patch), (app.status.stream_installed, Removal::Small)]
        .into_iter()
        .filter_map(|(there, what)| there.then_some(what))
        .collect();
    ui.confirm_remove = app.pending_confirm.map(|c| match c {
        ConfirmAction::UninstallPerf => Removal::Patch,
        ConfirmAction::UninstallTiny => Removal::Small,
    });
}

/// Show the app's notice for a few seconds.
fn show_notice(ui: &mut UiModel, host: &mut Host, t: f64, tx: &mut Tx) -> bool {
    let before = ui.notice.clone();
    if let Some(text) = host.app.notice.take() {
        host.notice = Some((text, t + NOTICE_SECS));
        tx.wake_at(t + NOTICE_SECS);
    }
    if host.notice.as_ref().is_some_and(|n| t >= n.1) {
        host.notice = None;
    }
    ui.notice = host.notice.as_ref().map(|n| n.0.clone());
    ui.notice != before
}

// ---------------------------------------------------------------- What the screens ask for

fn join(host: &mut Host, key: &str) {
    let Some(server) = host.server(key) else {
        host.app.notice = Some("That server is no longer listed.".into());
        return;
    };
    let battleye = host.dir.facts.get(key).and_then(|f| f.battleye) == Some(true);
    if !battleye {
        host.app.join_server(server);
        return;
    }
    // BattlEye only starts from Steam's own launcher, on the full game.
    if host.app.status.game_dir_valid {
        let name = server.address.rsplit_once(':').map_or(server.address.as_str(), |x| x.0);
        open_external(&format!("steam://connect/{name}:{}", server.query));
        host.dir.mark_played(key, now_unix());
        host.app.notice = Some("Asked Steam to join. ARK starts from there.".into());
    } else {
        host.app.error_message = Some("BattlEye servers only work with the full game from Steam.".into());
    }
}

fn clear_failure(app: &mut AppState) {
    app.error_message = None;
    app.low_disk_space = None;
    if app.game_status.as_ref().is_some_and(|g| matches!(g.snapshot.stage, JoinStage::Failed | JoinStage::Crashed)) {
        app.game_status = None;
    }
}

fn open_steam(host: &mut Host) {
    let exe = host.app.status.steam_root.as_ref().map(|r| r.join("steam.exe")).filter(|p| p.is_file());
    match exe {
        Some(exe) if !cfg!(test) && std::process::Command::new(&exe).spawn().is_ok() => {
            host.app.notice = Some("Opening Steam…".into());
        }
        _ => open_external(STEAM_URL),
    }
    host.app.refresh_status_job();
}

fn pick_small_drive(app: &mut AppState) {
    let Some(dir) = pick_folder("Pick a drive or folder for the small install (needs 1.5 GB free)") else { return };
    let target = if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("OpenARK")) { dir } else { dir.join("OpenARK") };
    app.stream_dir_override = Some(target.clone());
    app.status.stream_dir = Some(target);
    app.status.stream_dir_valid = true;
    app.remember_tiny_folder();
    app.low_disk_space = None;
    app.error_message = None;
    let join = app.tiny_walk.take().and_then(|w| w.join);
    app.begin_tiny_walkthrough(join);
}

fn fix(ui: &mut UiModel, host: &mut Host, fix: Fix, t: f64, tx: &mut Tx) {
    // A stopped walkthrough restarts itself.
    if fix == Fix::Retry && host.app.tiny_walk.is_some() {
        host.app.tiny_walk_action();
        return;
    }
    clear_failure(&mut host.app);
    let current = ui.current().map(|c| c.key.clone());
    match fix {
        Fix::Retry => match current {
            Some(key) => join(host, &key),
            None => host.app.start(None),
        },
        Fix::OpenSteam => open_steam(host),
        Fix::OpenSteamStore => open_external(STORE_URL),
        Fix::PickFolder => dispatch(ui, host, Action::ChooseFolder, t, tx),
        Fix::PickDrive => pick_small_drive(&mut host.app),
        Fix::RepairFiles => host.app.start_sync_job(),
        Fix::Password => {
            if let Some(server) = current.as_deref().and_then(|k| host.server(k)) {
                host.app.open_prompt(server);
            }
        }
        Fix::CheckAgain => dispatch(ui, host, Action::Refresh, t, tx),
    }
}

/// Download one Workshop mod into the game that would be joined.
fn get_mod(host: &mut Host, id: u64) {
    if host.app.has_pending_kind(JobKind::ModInstall) {
        host.app.notice = Some("A mod is already downloading.".into());
        return;
    }
    let status = &host.app.status;
    let small = host.app.prefs.tiny_install && host.app.tiny_ready() || !status.game_dir_valid;
    let (target, other) = if small { (&status.stream_dir, &status.game_dir) } else { (&status.game_dir, &status.stream_dir) };
    let (Some(steam), Some(target)) = (status.steam_root.clone(), target.clone()) else {
        host.app.notice = Some("Set up ARK first; mods download into it.".into());
        return;
    };
    let mods = |root: &std::path::Path| root.join("ShooterGame/Content/Mods");
    let copies: Vec<PathBuf> = other.as_deref().map(mods).filter(|d| d.is_dir()).into_iter().collect();
    let target = mods(&target);
    let name = host.dir.item(id).map_or_else(|| format!("mod {id}"), |m| m.name);
    host.app.notice = Some(format!("Downloading {name}…"));
    host.app.push_job(JobKind::ModInstall, move || {
        let result = std::fs::create_dir_all(&target).map_err(|e| format!("Could not create the mods folder: {e}")).and_then(|()| {
            let out = crate::workshop_install::install_missing(
                &steam_content::SteamRoot::at(steam),
                &target,
                &copies,
                &Default::default(),
                &[steam_content::modcache::AdvertisedMod::bare(id)],
                false,
                &|_| {},
            );
            match out.errors.first().map(|e| &e.1).or_else(|| out.pending.first().map(|p| &p.1)) {
                Some(why) => Err(format!("{name} didn't download: {why}")),
                None => Ok(()),
            }
        });
        Event::ModInstalled(result)
    });
}

fn toggle_setting(host: &mut Host, index: usize) {
    let options = client_options::OPTIONS.len();
    if index < options {
        let on = !host.app.lib.options.0[index];
        if host.app.lib.options.set(index, on).is_err() {
            host.app.notice = Some("Could not save that setting.".into());
        } else if index == client_options::SPLASH {
            host.app.prefs.skip_intro = on;
            host.app.save_preferences();
        }
    } else if index == options {
        let (cfg, game) = (host.app.current_config(), host.app.game);
        host.app.push_job(JobKind::DiagnosticsToggle, move || Event::DiagnosticsToggled(crate::diagnostics::toggle(&cfg, game)));
    } else if !host.app.prefs.tiny_install && !host.app.tiny_ready() {
        host.app.begin_tiny_walkthrough(None);
    } else {
        host.app.prefs.tiny_install = !host.app.prefs.tiny_install;
        host.app.save_preferences();
    }
}

fn dispatch(ui: &mut UiModel, host: &mut Host, action: Action, t: f64, tx: &mut Tx) {
    match action {
        Action::Open(Page::Settings) => host.app.lib.options = client_options::Options::load(),
        Action::Open(Page::Mods) => host.rescan_mods(),
        Action::Select(key) => host.app.lib.selected_server = Some(key),
        Action::Join(key) => {
            if let Some(key) = key.or_else(|| ui.current().map(|c| c.key.clone())) {
                ui.page = Page::Play;
                ui.selected = Some(key.clone());
                clear_failure(&mut host.app);
                join(host, &key);
            }
        }
        Action::PlaySolo => {
            host.app.close_prompt();
            clear_failure(&mut host.app);
            host.app.start(None);
        }
        Action::Invite(key) => {
            if let Some(row) = ui.server(&key) {
                let host_port = key.split_once('|').map(|(address, query)| {
                    format!("{}:{query}", address.rsplit_once(':').map_or(address, |x| x.0))
                });
                let locked = if row.password == Some(true) { " It has a password: ask me, you only type it once." } else { "" };
                tx.copy(format!(
                    "Join me in ARK on {} ({}): steam://connect/{}{locked}",
                    row.title(),
                    row.map_name(),
                    host_port.unwrap_or_default()
                ));
                host.app.notice = Some("Invite copied. Paste it to your friend.".into());
            }
        }
        Action::Favorite(key) => {
            if !host.dir.toggle_favorite(&key) {
                host.app.notice = Some("Could not save that favorite.".into());
            }
        }
        Action::AddServer => match &ui.adding {
            None => ui.adding = Some(TextEdit::default()),
            Some(edit) => match host.dir.add_typed(&edit.text) {
                Ok(key) => {
                    ui.adding = None;
                    ui.selected = Some(key);
                }
                Err(why) => host.app.notice = Some(why),
            },
        },
        Action::Refresh => {
            host.app.refresh_status_job();
            host.app.check_updates(false);
            host.dir.refresh();
            host.dir.want_popular(ui.mod_search.text.trim());
        }
        Action::SubmitPassword => {
            host.app.password.clone_from(&ui.password.edit.text);
            host.app.join_prompt();
        }
        Action::CancelPassword => host.app.close_prompt(),
        Action::TogglePasswordVisible => host.app.password_visible = !host.app.password_visible,
        Action::ToggleRemember => host.app.password_remember = !host.app.password_remember,
        Action::ForgetPassword => {
            host.app.forget_password();
            ui.password.edit = TextEdit::default();
        }
        Action::InstallSmall => {
            host.app.low_disk_space = None;
            host.app.tiny_home_action();
        }
        Action::InstallFullInSteam => open_external("steam://install/346110"),
        Action::Fix(what) => fix(ui, host, what, t, tx),
        Action::StepButton => host.app.tiny_walk_action(),
        Action::Cancel => {
            if host.app.tiny_walk.as_ref().is_some_and(|w| matches!(w.step, Step::FreeSpace { .. })) {
                host.app.tiny_walk_keep_both();
            } else {
                host.app.cancel_tiny_walkthrough();
            }
        }
        Action::InstallUpdate => host.app.install_available_update(),
        Action::DismissUpdate => {
            host.app.dismissed_update_tag = host.app.available_update.as_ref().map(|c| c.tag.clone());
        }
        Action::GetMod(id) => get_mod(host, id),
        Action::OpenWorkshop(id) => open_external(&format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}")),
        Action::ToggleSetting(i) => toggle_setting(host, i),
        Action::CheckUpdates => host.app.check_updates(true),
        Action::ChooseFolder => {
            if let Some(dir) = pick_folder("Select your ARK: Survival Evolved folder") {
                host.app.game_dir_override = Some(dir);
                clear_failure(&mut host.app);
                host.app.refresh_status_job();
            }
        }
        Action::Remove(what) => {
            host.app.pending_confirm = Some(match what {
                Removal::Patch => ConfirmAction::UninstallPerf,
                Removal::Small => ConfirmAction::UninstallTiny,
            });
        }
        Action::ConfirmRemove => {
            if let Some(what) = host.app.pending_confirm.take() {
                host.app.toggle_module(match what {
                    ConfirmAction::UninstallPerf => PatchModule::Perf,
                    ConfirmAction::UninstallTiny => PatchModule::Stream,
                });
            }
        }
        Action::CancelRemove => host.app.pending_confirm = None,
        Action::OpenHosting => {
            if !ui.hosting.url.is_empty() {
                open_external(&ui.hosting.url);
            }
        }
        Action::Link(url) => open_external(url),
        // Applied by the model itself; nothing for this PC to do.
        _ => {}
    }
}

// ---------------------------------------------------------------- The window

fn with_host(ui: &mut UiModel, f: impl FnOnce(&mut UiModel, &mut Host)) {
    let Some(boxed) = ui.host.take() else { return };
    match boxed.downcast::<Host>() {
        Ok(mut host) => {
            f(ui, &mut host);
            ui.host = Some(host);
        }
        Err(other) => ui.host = Some(other),
    }
}

fn setup(ui: &mut UiModel, waker: Waker) {
    with_host(ui, |ui, host| {
        host.app.lib.waker = Some(waker.clone());
        host.dir.set_waker(waker);
        if !host.screenshot && !rune::tooling::is_headless() {
            crate::app_crash::start_ui_watchdog();
            crate::diagnostics::spawn_background(host.app.current_config(), host.app.game);
            host.app.start_startup_sync_job();
            host.app.check_updates(false);
            host.dir.refresh();
            host.dir.want_popular("");
        }
        sync(ui, host);
    });
}

/// Restart into the freshly installed exe.
fn relaunch(host: &mut Host, tag: String, tx: &mut Tx) {
    let Some(exe) = host.app.relaunch_exe.clone().or_else(|| std::env::current_exe().ok()) else { return };
    let mut args = Vec::new();
    let mut given = std::env::args_os().skip(1);
    while let Some(arg) = given.next() {
        if arg == "--screenshot" || arg == "--screenshot-tab" {
            let _ = given.next();
        } else {
            args.push(arg);
        }
    }
    match std::process::Command::new(exe).args(args).env("OPENARK_UPDATED_TO", &tag).spawn() {
        Ok(_) => {
            host.app.shutdown();
            tx.quit();
        }
        Err(e) => host.app.error_message = Some(format!("Update installed, but OpenARK could not restart ({e}). Please open it again.")),
    }
}

fn poll(ui: &mut UiModel, t: f64, tx: &mut Tx) -> bool {
    crate::app_crash::ui_heartbeat();
    let mut changed = false;
    with_host(ui, |ui, host| {
        // The controller, before the actions so its press lands this frame.
        if host.focused && !host.screenshot {
            let presses = host.pad.presses(t);
            for press in presses {
                ui.push(Action::Pad(press));
                if let Some(f) = FEATURES.get(ui.feature_focus) {
                    tx.scroll_into_view(format!("feature-{}", f.id));
                }
                changed = true;
            }
            tx.wake_after(host.pad.next_look());
        }
        for action in ui.take_actions() {
            dispatch(ui, host, action, t, tx);
            changed = true;
        }
        if ui.password.open && host.app.prompt.is_some() && host.app.password != ui.password.edit.text {
            host.app.password.clone_from(&ui.password.edit.text);
        }

        // Ask Steam about a mod search once the typing pauses.
        if ui.page == Page::Mods && ui.mod_list == ModList::Popular {
            let typed = ui.mod_search.text.trim();
            if typed != host.mod_query.0 {
                host.mod_query = (typed.to_string(), t);
                tx.wake_at(t + SEARCH_PAUSE_SECS);
            } else if t - host.mod_query.1 >= SEARCH_PAUSE_SECS {
                host.dir.want_popular(typed);
            }
        }

        let jobs = host.app.poll();
        let mut dirty = jobs.changed
            | host.app.tick_game_watch()
            | host.app.tick_tiny_walkthrough()
            | host.app.maybe_periodic_update_check();
        if let Some(key) = jobs.joined {
            host.dir.mark_played(&key, now_unix());
        }
        if jobs.status {
            host.dir.set_history(&host.app.recent, crate::launcher::steam_favorites(host.app.status.steam_root.as_deref()));
        }
        if jobs.mods || (jobs.status && !host.scanned) {
            host.scanned = true;
            host.rescan_mods();
        }

        let arrived = host.dir.poll();
        dirty |= arrived.changed;
        for (key, image) in arrived.pictures {
            ui.art.0.insert(key, image);
        }

        if let Some(tag) = host.app.pending_relaunch.take() {
            relaunch(host, tag, tx);
            dirty = true;
        }
        if changed || dirty {
            sync(ui, host);
        }
        changed |= dirty | show_notice(ui, host, t, tx);

        // Wake on a timer only while something is being watched.
        if host.app.tiny_walk.is_some() || host.app.join_observer.is_some() || host.app.busy_message.is_some() {
            tx.wake_after(Duration::from_millis(250));
        }
        host.note_problems();
    });
    changed
}

fn on_focus(ui: &mut UiModel, focused: bool, _tx: &mut Tx) {
    with_host(ui, |_, host| {
        host.focused = focused;
        if focused {
            host.app.recheck_updates_on_focus();
        }
    });
}

fn on_network_change(ui: &mut UiModel, status: NetworkStatus, _tx: &mut Tx) {
    with_host(ui, |ui, host| {
        if host.offline == status.online {
            host.offline = !status.online;
            if status.online {
                host.app.check_updates(false);
                host.dir.refresh();
                host.dir.want_popular("");
            }
            sync(ui, host);
        }
    });
}

fn on_close(ui: &mut UiModel, _tx: &mut Tx) {
    with_host(ui, |_, host| host.app.shutdown());
    crate::app_crash::stop_ui_watchdog();
}

/// The model the window opens with: what is known without asking anyone.
fn first_model(args: GuiLaunchArgs) -> UiModel {
    let tab = args.screenshot_tab;
    let live = args.screenshot_path.is_none() && !rune::tooling::is_headless();
    let mut host = Host::new(args, live);
    // Pictures of one state for `--screenshot`.
    if host.screenshot {
        if let Ok(step) = std::env::var("OPENARK_GUI_TINY_STEP") {
            host.app.screenshot_tiny_step(&step);
        }
        if let Ok(state) = std::env::var("OPENARK_GUI_GAME_STATUS") {
            host.app.screenshot_game_status(&state);
        }
    }
    let mut ui = openark_ui::new_model();
    ui.page = match tab {
        1 => Page::Servers,
        2 | 3 => Page::Mods,
        _ => Page::Play,
    };
    sync(&mut ui, &mut host);
    if tab == 4 {
        if let Some(server) = ui.current().map(|c| c.key.clone()).and_then(|k| host.server(&k)) {
            host.app.open_prompt(server);
            sync(&mut ui, &mut host);
        }
    }
    if tab == 3 {
        ui.selected_mod = ui.mod_rows().first().map(|m| m.id);
    }
    ui.host = Some(Box::new(host));
    ui
}

pub fn run_gui(args: GuiLaunchArgs) -> Result<(), String> {
    let headless = rune::tooling::is_headless();
    let screenshot = args.screenshot_path.clone();
    if !headless && screenshot.is_none() && !rune::single_instance(SINGLE_INSTANCE_ID) {
        return Ok(());
    }
    let size = std::env::var("OPENARK_GUI_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
        })
        .filter(|&(w, h)| w >= 320.0 && h >= 320.0)
        .unwrap_or(openark_ui::view::DEFAULT_SIZE);

    let spec = AppSpec { setup: Some(setup), poll: Some(poll), ..openark_ui::spec() };
    let spec = AppSpec { size, ..spec };
    let mut window = WindowOptions::default();
    window.resizable = true;
    window.min_size = Some(openark_ui::view::MIN_SIZE);

    let app = RuneApp::new_with(spec, move || first_model(args))
        .window_options(window)
        .cpu_first(CpuFirst::Only)
        .recover_panics(true)
        .on_focus(on_focus)
        .on_network_change(on_network_change)
        .on_close(on_close);

    if let Some(png) = screenshot {
        let tool = rune::tooling::Args::parse_from(vec![
            "OpenARK.exe".into(),
            "--snap".into(),
            png.to_string_lossy().into_owned(),
            "--size".into(),
            format!("{}x{}", size.0 as u32, size.1 as u32),
            "--scale".into(),
            "2".into(),
        ]);
        rune::tooling::headless(app, tool);
        return Ok(());
    }
    app.run();
    Ok(())
}

/// The controller: left and right on the cross or stick, A and B. XInput only.
mod pad {
    use std::time::Duration;

    use openark_ui::model::Pad;
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_STATE,
        XInputGetState,
    };

    const BUTTONS: [(u16, Pad); 4] = [
        (XINPUT_GAMEPAD_DPAD_LEFT, Pad::Left),
        (XINPUT_GAMEPAD_DPAD_RIGHT, Pad::Right),
        (XINPUT_GAMEPAD_A, Pad::Open),
        (XINPUT_GAMEPAD_B, Pad::Back),
    ];
    /// Stick travel that counts as a press.
    const STICK: i16 = 16_000;
    /// Looking for a pad that isn't there is slow, so look seldom.
    const SEARCH_EVERY: f64 = 3.0;

    #[derive(Default)]
    pub struct Reader {
        index: Option<u32>,
        next_search: f64,
        held: u16,
    }

    fn read(index: u32) -> Option<u16> {
        let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetState(index, &mut state) } != 0 {
            return None;
        }
        let mut buttons = state.Gamepad.wButtons;
        if state.Gamepad.sThumbLX < -STICK {
            buttons |= XINPUT_GAMEPAD_DPAD_LEFT;
        }
        if state.Gamepad.sThumbLX > STICK {
            buttons |= XINPUT_GAMEPAD_DPAD_RIGHT;
        }
        Some(buttons)
    }

    impl Reader {
        /// Buttons pressed since the last look.
        pub fn presses(&mut self, t: f64) -> Vec<Pad> {
            let now = match self.index.and_then(read) {
                Some(buttons) => buttons,
                None => {
                    self.index = None;
                    if t < self.next_search {
                        return Vec::new();
                    }
                    self.next_search = t + SEARCH_EVERY;
                    let Some((index, buttons)) = (0..4).find_map(|i| Some((i, read(i)?))) else { return Vec::new() };
                    self.index = Some(index);
                    // What is held as it connects is not a press.
                    self.held = buttons;
                    buttons
                }
            };
            let new = now & !self.held;
            self.held = now;
            BUTTONS.iter().filter(|(bit, _)| new & bit != 0).map(|(_, pad)| *pad).collect()
        }

        pub fn next_look(&self) -> Duration {
            if self.index.is_some() { Duration::from_millis(80) } else { Duration::from_secs_f64(SEARCH_EVERY) }
        }
    }
}
