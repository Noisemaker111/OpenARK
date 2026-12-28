//! The command rows. Order = `ark help` order.
mod cluster;
mod dinos;
mod friends;
pub(crate) mod settings;
mod shell;

use super::{ApiError, Arg, Entry, entry, shell as sh, terminal};
use crate::config::{Config, MapInfo};
use axum::http::StatusCode;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

/// The cluster map a loose name means (island, gen2, "The Island", TheIsland).
pub fn map_of(c: &Config, name: &str) -> Result<MapInfo, ApiError> {
    c.resolve_map(name).map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e))
}

const REST: Arg = Arg::rest("args", "more words and flags, as `ark <command> --help` shows them");

pub static COMMANDS: &[Entry] = &[
    entry::<cluster::Status>(),
    entry::<cluster::Players>(),
    entry::<cluster::ClientFeed>(),
    entry::<cluster::Start>(),
    entry::<cluster::Stop>(),
    entry::<cluster::Restart>(),
    entry::<cluster::Save>(),
    entry::<cluster::Say>(),
    entry::<cluster::Run>(),
    entry::<cluster::Kick>(),
    entry::<cluster::Ban>(),
    entry::<cluster::Unban>(),
    entry::<dinos::Dinos>(),
    entry::<cluster::Logs>(),
    terminal("logs follow", "follow a map's or testmap's server log (terminal only)", &[Arg::positional("map", "map or testmap name")], shell::logs_follow),
    entry::<cluster::JobWait>(),
    entry::<settings::SettingsGet>(),
    entry::<settings::SettingsSet>(),
    entry::<settings::SettingsPut>(),
    entry::<settings::SettingsHistory>(),
    entry::<settings::SettingsUndo>(),
    entry::<settings::SettingsPropose>(),
    entry::<settings::ModsStatus>(),
    entry::<settings::ModsAdd>(),
    entry::<settings::ModsRemove>(),
    entry::<settings::WorkshopSearch>(),
    entry::<settings::WorkshopInfo>(),
    entry::<settings::TemplateSave>(),
    entry::<settings::TemplateDelete>(),
    entry::<cluster::Backup>(),
    entry::<cluster::Backups>(),
    entry::<cluster::BackupRestore>(),
    entry::<cluster::BackupDelete>(),
    sh("restore-map", "fast one-map save restore (~15 s, other maps untouched)", &[Arg::positional("map", "map name"), Arg::optional("backup", "latest (default) or a backup file name")], shell::restore_map),
    entry::<cluster::Update>(),
    terminal(
        "boot-mods",
        "each supervised map's boot mods against the mods it runs live; --watch hands over the ones a live add left behind, as the website does (terminal only)",
        &[Arg::flag("watch", "hand over maps that are due"), Arg::flag("until-handover", "with --watch: stop after the first handover"), REST],
        shell::boot_mods,
    ),
    sh("env", "sub-second local snapshot (live maps, hashes, testmaps, Wine maps, payload)", &[Arg::flag("json", "raw JSON")], shell::env),
    sh(
        "wait",
        "wait on a map's log/journal events (no sleeps; fails on a crash)",
        &[
            Arg::positional("map", "map or testmap name"),
            Arg::positional("until", "ready, stopped or players"),
            Arg::number("count", "players: at least this many"),
            Arg::flag("empty", "players: until nobody is on"),
        ],
        shell::wait,
    ),
    sh("diag-reports", "opt-in client diagnostics + this server's crash/restart reports (--since 24h|7d, --crash, --limit N, --json)", &[REST], shell::diag_reports),
    sh("testmap up", "start an isolated test server (own unit, ports, save, log, owner lock)", &[Arg::positional("name", "testmap name"), REST], shell::testmap_up),
    sh("testmap down", "stop a testmap (--purge deletes its files)", &[Arg::positional("name", "testmap name"), REST], shell::testmap_down),
    sh("testmap list", "every testmap and who holds it", &[REST], shell::testmap_list),
    sh("testmap status", "one testmap's state (--json)", &[Arg::positional("name", "testmap name"), REST], shell::testmap_status),
    terminal("testmap hold", "a testmap that stays up while this command's input stays open (terminal only)", &[Arg::positional("name", "testmap name"), REST], shell::testmap_hold),
    sh("staging", "the resident staging map: up, status or refresh", &[Arg::positional("action", "up, status or refresh"), REST], shell::staging),
    sh("stage", "verify a change on a staging copy of a map's save with a client connected", &[Arg::positional("kind", "livemods, arkfix, mod, spawns or all"), REST], shell::stage),
    sh("promote", "roll a staging-passed change out (empty-map canary first, then every other map)", &[Arg::positional("kind", "livemods, arkfix, mod, spawns or all"), REST], shell::promote),
    sh(
        "reload-check",
        "reload both server libraries on a prod-gate testmap with arkswarm bots on; fails on a disconnect or a server-packet gap past the budget",
        &[Arg::positional("testmap", "a --prod-gate --supervised testmap"), REST],
        shell::reload_check,
    ),
    sh("release", "atomic release of panel + every map + client payload (prepare, start, execute, status, watch, rollback)", &[Arg::positional("action", "prepare, start, execute, status, watch or rollback"), REST], shell::release),
    sh("rollback", "roll the website back, or a map to its last known-good state", &[Arg::positional("target", "web or a map name"), REST], shell::rollback),
    entry::<settings::GateState>(),
    sh("gate", "staging passes, blocked hashes and the live-change log (status, log [N], unblock <sha256>, reset-breaker <map>)", &[REST], shell::gate),
    sh("vigil", "Vigil read-only anti-cheat CLI (status, players, inspect, label, watch...)", &[REST], shell::vigil),
    sh("restore creature", "a lost creature back beside its owner exactly as a save holds it, the map not rolled back (a name or id; [map]; --from <save>; --list only looks)", &[Arg::positional("name", "the creature's name, or its id from --list"), REST], shell::restore_creature),
    sh("save-census", "what a world save holds; with two saves, every class whose count differs", &[REST], shell::save_census),
    entry::<settings::AccessSet>(),
    entry::<settings::Password>(),
    entry::<friends::FriendsList>(),
    entry::<friends::FriendsAdd>(),
    entry::<friends::FriendsRemove>(),
    entry::<friends::FriendsAllow>(),
    entry::<settings::People>(),
    entry::<settings::PeopleAdd>(),
    entry::<settings::PeopleSet>(),
    entry::<settings::PeopleRemove>(),
    entry::<settings::PeopleLink>(),
];
