use super::*;

const MB: u64 = 1 << 20;

fn c(served: u64, from_origin: u64) -> Counters {
    Counters { served, from_origin, network: from_origin }
}

#[test]
fn progress_is_indeterminate_without_a_record_and_never_invents_a_percent() {
    let p = progress(40 * MB, 30 * MB, None, 10.0 * MB as f64, false);
    assert_eq!(p.frac, None);
    assert_eq!(p.eta_s, None);
    let (left, right) = bar_captions(&p, false);
    assert_eq!(left, "40.0 MB loaded");
    assert_eq!(right, "10.0 MB/s");
    assert!(!left.contains('%'));
}

#[test]
fn progress_fraction_eta_and_caps() {
    let p = progress(200 * MB, 50 * MB, Some(800 * MB), 20.0 * MB as f64, false);
    assert_eq!(p.frac, Some(0.25));
    assert_eq!(p.eta_s, Some(30), "600 MB left at 20 MB/s");
    assert_eq!(p.steam_share, Some(0.25));
    assert_eq!(bar_captions(&p, false), ("200 MB / 800 MB  ·  25%".to_string(), "20.0 MB/s  ·  0:30 left".to_string()));

    // Past the recorded size: held below 100% with no ETA until the stage really ends.
    let over = progress(900 * MB, 0, Some(800 * MB), 20.0 * MB as f64, false);
    assert_eq!(over.frac, Some(0.99));
    assert_eq!(over.eta_s, None);
    assert_eq!(bar_captions(&over, false).1, "20.0 MB/s  ·  almost done");

    // Too slow to trust an ETA.
    assert_eq!(progress(1, 0, Some(800 * MB), 1000.0, false).eta_s, None);
    // Finished stages read 100%.
    assert_eq!(progress(10, 0, None, 0.0, true).frac, Some(1.0));
    // Prefetch can fetch more than the game read: share stays <= 1.
    assert_eq!(progress(10 * MB, 20 * MB, None, 0.0, false).steam_share, Some(1.0));
    assert_eq!(progress(0, 0, None, 0.0, false).steam_share, None);
}

#[test]
fn speed_meter_uses_a_trailing_window() {
    let mut s = SpeedMeter::default();
    assert_eq!(s.bytes_per_sec(), 0.0);
    s.push(0, 0);
    s.push(1_000, 10 * MB);
    assert_eq!(s.bytes_per_sec(), 10.0 * MB as f64);
    // A burst long ago falls out of the window; only the recent rate counts.
    for t in 2..=10u64 {
        s.push(t * 1_000, 10 * MB + (t - 1) * MB);
    }
    let bps = s.bytes_per_sec();
    assert!((bps - MB as f64).abs() < 1.0, "{bps}");
    s.reset();
    assert_eq!(s.bytes_per_sec(), 0.0);
}

#[test]
fn boot_to_menu_records_size_and_fades_out() {
    let mut m = TinyModel::new(0, StageSizes::default());
    m.on_counters(500, c(5 * MB, 5 * MB), None);
    let v = m.view(500).unwrap();
    assert_eq!((v.stage_index, v.title.as_str(), v.progress.frac), (0, "Starting ARK", None));

    m.on_game_context(5_000, "", false, false); // world not up yet
    assert_eq!(m.stage, Stage::Boot);
    m.on_counters(5_000, c(12 * MB, 9 * MB), None);
    m.on_game_context(5_000, "MainMenu", false, false);
    assert_eq!(m.stage, Stage::Menu);
    assert_eq!(m.sizes.get("boot"), Some(StageSize { bytes: 12 * MB, ms: 5_000 }));
    assert!(m.take_dirty_sizes().is_some());
    assert!(m.take_dirty_sizes().is_none(), "saved once");

    let v = m.view(5_500).unwrap();
    assert!(v.finished && v.alpha == 1.0);
    assert_eq!((v.stage_index, v.progress.frac, v.elapsed_s), (1, Some(1.0), 5));
    let fading = m.view(5_000 + HOLD_MS + FADE_MS / 2).unwrap();
    assert!((fading.alpha - 0.5).abs() < 0.01);
    assert!(m.view(5_000 + HOLD_MS + FADE_MS).is_none());

    // Next boot knows the size.
    let mut next = TinyModel::new(0, m.sizes.clone());
    next.on_counters(1_000, c(3 * MB, 0), None);
    let v = next.view(1_000).unwrap();
    assert_eq!(v.progress.expected, Some(12 * MB));
    assert_eq!(v.progress.frac, Some(0.25));
    assert_eq!(v.progress.steam_share, Some(0.0), "warm run: all from cache");
}

#[test]
fn map_load_starts_on_the_maps_umap_and_ends_in_the_world() {
    let mut m = TinyModel::new(0, StageSizes::default());
    m.on_counters(1_000, c(10 * MB, 10 * MB), Some((1, "shootergame/content/maps/mainmenu/mainmenu.umap")));
    m.on_game_context(2_000, "MainMenu", false, false);
    assert_eq!(m.stage, Stage::Menu);
    assert!(m.view(2_000 + HOLD_MS + FADE_MS).is_none(), "hidden in the menu");

    let island = "shootergame/content/maps/theislandsubmaps/theisland.umap";
    m.on_counters(10_000, c(10 * MB, 10 * MB), Some((2, island)));
    assert_eq!(m.stage, Stage::LoadingMap { key: "theisland".into(), name: "The Island".into() });
    let v = m.view(10_000).unwrap();
    assert_eq!((v.stage_index, v.title.as_str(), v.map_name.as_deref()), (2, "Loading The Island", Some("The Island")));

    // Sublevels of the same map don't restart the stage; bytes count from the stage start.
    let sub = "shootergame/content/maps/theislandsubmaps/terrain/ab_a1_near.umap";
    m.on_counters(11_000, c(30 * MB, 25 * MB), Some((3, sub)));
    m.on_counters(12_000, c(50 * MB, 40 * MB), Some((4, sub)));
    let v = m.view(12_000).unwrap();
    assert_eq!(v.progress.done, 40 * MB);
    assert_eq!(v.progress.bytes_per_sec, 20.0 * MB as f64);
    assert_eq!(v.elapsed_s, 2);

    // The old menu world ticking right after the click is not a failed load.
    m.on_game_context(12_500, "MainMenu", false, false);
    assert!(matches!(m.stage, Stage::LoadingMap { .. }));

    m.on_game_context(20_000, "TheIsland", true, false);
    assert!(matches!(m.stage, Stage::LoadingMap { .. }), "still async loading");
    m.on_game_context(21_000, "TheIsland", false, true);
    assert_eq!(m.stage, Stage::World { key: "theisland".into(), name: "The Island".into() });
    assert_eq!(m.sizes.get("map:theisland").map(|s| s.bytes), Some(40 * MB));
    let v = m.view(21_200).unwrap();
    assert_eq!((v.stage_index, v.title.as_str(), v.finished), (3, "Welcome to The Island", true));

    // In-world sublevel streaming stays hidden.
    m.on_counters(30_000, c(90 * MB, 80 * MB), Some((5, sub)));
    assert!(m.view(30_000).is_none());

    // Back to the menu, then the same map again: the repeat open is a new load.
    m.on_game_context(40_000, "MainMenu", false, false);
    assert_eq!(m.stage, Stage::Menu);
    m.on_counters(40_500, c(90 * MB, 80 * MB), Some((5, sub)));
    assert_eq!(m.stage, Stage::Menu, "no new open, no new stage");
    m.on_counters(41_000, c(90 * MB, 80 * MB), Some((6, island)));
    let v = m.view(41_000).unwrap();
    assert_eq!(v.progress.expected, Some(40 * MB));
    assert_eq!(v.progress.done, 0);
}

#[test]
fn direct_map_launch_and_failed_load() {
    // `TheIsland?listen` on the command line: no menu, boot bytes are not recorded as boot.
    let mut m = TinyModel::new(0, StageSizes::default());
    m.on_counters(3_000, c(50 * MB, 50 * MB), None);
    m.on_game_context(30_000, "TheIsland", false, true);
    assert!(matches!(m.stage, Stage::World { .. }));
    assert_eq!(m.sizes.get("boot"), None);
    assert!(m.sizes.get("map:theisland").is_some());

    // A load that returns to the menu after the grace period hides the panel.
    let mut f = TinyModel::new(0, StageSizes::default());
    f.on_game_context(1_000, "MainMenu", false, false);
    f.on_counters(2_000, c(0, 0), Some((1, "shootergame/content/maps/scorchedearth/scorchedearth_p.umap")));
    assert!(matches!(f.stage, Stage::LoadingMap { .. }));
    f.on_game_context(2_000 + MENU_GRACE_MS, "MainMenu", false, false);
    assert_eq!(f.stage, Stage::Menu);
    assert!(f.view(2_000 + MENU_GRACE_MS).is_none());
    assert_eq!(f.sizes.get("map:scorchedearth"), None);
}

const ISLAND_UMAP: &str = "shootergame/content/maps/theislandsubmaps/theisland.umap";

/// Menu, then The Island's `.umap` opens at 10 s with a recorded size of 2489 MB.
fn island_load(record_mb: u64) -> TinyModel {
    let mut sizes = StageSizes::default();
    sizes.record("map:theisland", record_mb * MB, 30_000);
    let mut m = TinyModel::new(0, sizes);
    m.on_game_context(1_000, "MainMenu", false, false);
    m.on_counters(10_000, c(100 * MB, 0), Some((1, ISLAND_UMAP)));
    m
}

#[test]
fn loading_screen_is_the_big_panel_and_the_world_is_the_top_strip() {
    let mut m = island_load(2_489);
    // The game thread is blocked in LoadMap: no world poll, so the centred panel.
    m.on_counters(12_000, c(600 * MB, 200 * MB), None);
    let v = m.view(12_000).unwrap();
    assert_eq!((v.title.as_str(), v.compact), ("Loading The Island", false));

    // Jon's screenshot moment: the world is on screen with the player in it. The game's own
    // state ends the step even when the change edge was missed, and the view is the strip.
    m.on_game_poll(30_000, "TheIsland", true, true);
    assert_eq!(m.stage, Stage::World { key: "theisland".into(), name: "The Island".into() });
    let v = m.view(30_100).unwrap();
    assert!(v.compact && v.finished, "in the world the finish shows as the top strip");
    assert_eq!(ministrip::mini_caption(&v), "Done");
    assert!(m.view(30_000 + HOLD_MS + FADE_MS).is_none(), "then nothing in the world");

    // Later reads in the world (sublevels, background unpack) never bring a panel back.
    for t in (32_000..600_000u64).step_by(500) {
        m.on_game_poll(t, "TheIsland", t % 2_000 == 0, true);
        m.on_counters(t, c(600 * MB + t * 1_000, 200 * MB), Some((2 + t / 7_000, "shootergame/content/maps/theislandsubmaps/terrain/ab_a1_near.umap")));
        assert!(m.view(t).is_none(), "nothing in front of the game at {t} ms");
    }
}

#[test]
fn a_step_shows_the_games_true_state() {
    // After LoadMap: still async loading with no pawn is a loading screen.
    let mut m = island_load(870);
    m.on_game_context(20_000, "TheIsland", true, false);
    m.on_game_poll(20_000, "TheIsland", true, false);
    assert!(matches!(m.stage, Stage::LoadingMap { .. }));
    assert!(!m.view(20_000).unwrap().compact);
    // Nothing loading and no body yet is the spawn screen: the world, not "Loading".
    m.on_game_context(21_000, "TheIsland", false, false);
    assert!(matches!(m.stage, Stage::World { .. }));
    assert_eq!(m.view(21_000).unwrap().stage_index, 3);

    // A map's .umap opened while the player stays in another map (not a travel): a top strip
    // while the world is on screen, then the step ends unrecorded and nothing shows.
    let mut w = TinyModel::new(0, StageSizes::default());
    w.on_game_context(30_000, "Ragnarok", false, true);
    assert!(matches!(w.stage, Stage::World { .. }));
    w.on_counters(40_000, c(10 * MB, 0), Some((1, ISLAND_UMAP)));
    w.on_game_poll(40_000, "Ragnarok", false, true);
    assert!(matches!(w.stage, Stage::LoadingMap { .. }));
    assert!(w.view(40_500).unwrap().compact, "world on screen: top strip, never the big panel");
    w.on_game_poll(40_000 + MENU_GRACE_MS, "Ragnarok", false, true);
    assert_eq!(w.stage, Stage::World { key: "ragnarok".into(), name: "Ragnarok".into() });
    assert!(w.view(40_000 + MENU_GRACE_MS).is_none());
    assert_eq!(w.sizes.get("map:theisland"), None, "not a real step, no record");

    // The world going stale (game thread blocked in a real travel) brings the panel back.
    let mut t = island_load(870);
    t.on_game_poll(11_000, "MainMenu", false, false);
    t.world_tick_ms = Some(11_000);
    assert!(t.view(11_000 + WORLD_FRESH_MS).unwrap().compact);
    assert!(!t.view(11_001 + WORLD_FRESH_MS).unwrap().compact);
}

#[test]
fn the_total_never_grows_once_shown() {
    let mut m = island_load(2_489);
    let totals = |s: &str| s.split(" / ").nth(1).map(|t| t.split("  ·").next().unwrap_or("").to_string());
    let mut seen = std::collections::BTreeSet::new();
    // Reads run past the recorded size (Jon's 2409 -> 2600 MB), then the step ends and
    // records the new size: no frame may show any total but the first.
    for (i, mb) in (100..=2_700u64).step_by(50).enumerate() {
        let t = 10_000 + i as u64 * 250;
        m.on_counters(t, c(mb * MB, mb * MB / 4), None);
        let (left, right) = bar_captions(&m.view(t).unwrap().progress, false);
        seen.extend(totals(&left));
        if mb - 100 >= 2_489 {
            assert_eq!(left, format!("{} loaded", fmt_mb((mb - 100) * MB)), "past the record: no total");
            assert!(right.ends_with("almost done"), "{right}");
        }
    }
    m.on_game_context(30_000, "TheIsland", false, true);
    assert_eq!(m.sizes.get("map:theisland").map(|s| s.bytes), Some(2_600 * MB), "next run expects 2600");
    let done = m.view(30_100).unwrap();
    assert_eq!(done.progress.expected, Some(2_489 * MB), "this run keeps the total it showed");
    assert_eq!(bar_captions(&done.progress, true).0, "2600 MB loaded");
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), vec!["2489 MB".to_string()]);

    // The next run's total is fixed from its start, too.
    let mut next = TinyModel::new(0, m.sizes.clone());
    next.on_game_context(1_000, "MainMenu", false, false);
    next.on_counters(5_000, c(0, 0), Some((1, ISLAND_UMAP)));
    next.on_counters(6_000, c(1_300 * MB, 0), None);
    assert_eq!(bar_captions(&next.view(6_000).unwrap().progress, false).0, "1300 MB / 2600 MB  ·  50%");
}

#[test]
fn the_engines_load_map_starts_the_map_step_even_with_the_map_unpacked_on_disk() {
    // Rig, Dec 14 2026: every file local, the stream never saw the .umap, and the panel went
    // from "Starting ARK" straight to the world. LoadMap itself is the start.
    let mut sizes = StageSizes::default();
    sizes.record("map:theisland", 870 * MB, 30_000);
    let mut m = TinyModel::new(0, sizes);
    m.on_counters(60_000, c(5 * MB, 0), None);
    m.on_load_map(60_000, "/Game/Maps/TheIslandSubMaps/TheIsland");
    let v = m.view(60_500).unwrap();
    assert_eq!((v.title.as_str(), v.progress.expected, v.compact), ("Loading The Island", Some(870 * MB), false));
    assert_eq!(m.sizes.get("boot"), None, "a direct map launch records no boot size");
    m.on_counters(61_000, c(5 * MB, 0), Some((1, ISLAND_UMAP)));
    assert_eq!(m.view(61_000).unwrap().elapsed_s, 1, "the umap open of the same map does not restart it");
    m.on_game_poll(108_000, "TheIsland", false, true);
    assert!(matches!(m.stage, Stage::World { .. }));
    // A reconnect (server handover) reloads the same map behind a loading screen: a new step.
    m.on_load_map(200_000, "TheIsland");
    assert_eq!(m.view(200_000).unwrap().title, "Loading The Island");
}

#[test]
fn the_join_strip_is_slim_once_the_map_is_up() {
    // Rig, Dec 14 2026: the 4-step join strip stayed over the spawn screen saying
    // "Spawning into The Island  0.0 MB / 4002 MB  0%".
    let mut m = TinyModel::new(0, StageSizes::default());
    m.on_game_context(1_000, "MainMenu", false, false);
    let snap = |phase, hide: Option<u64>| JoinSnapshot { phase, target: "1.2.3.4:7777".into(), map: "TheIsland".into(), started_ms: 2_000, hide_at_ms: hide };
    m.on_load_map(5_000, "TheIsland");
    let f = m.frames(6_000, Some(&snap(JoinPhase::LoadingMap, None)));
    assert!(f.strip.is_some() && f.panel.is_none(), "loading screen: the full join strip");

    // LoadMap returned: the spawn screen is the map, not a loading screen.
    m.on_game_context(60_000, "TheIsland", false, false);
    let f = m.frames(60_500, Some(&snap(JoinPhase::Spawning, None)));
    let v = f.panel.expect("slim strip");
    assert!(f.strip.is_none() && v.compact);
    assert_eq!((v.title.as_str(), ministrip::mini_caption(&v).as_str()), ("Spawning into The Island", "0.0 MB"));

    // In body: join_overlay fades its snapshot out, then nothing is drawn.
    m.on_game_poll(70_000, "TheIsland", false, true);
    let f = m.frames(70_500, Some(&snap(JoinPhase::Spawning, Some(71_000))));
    assert!(f.panel.is_some_and(|v| v.compact) && f.strip.is_none());
    let f = m.frames(72_000, None);
    assert!(f.panel.is_none() && f.strip.is_none());
}

#[test]
fn a_run_that_read_little_replaces_a_big_old_total() {
    // Files unpacked on disk: the stream reads ~0 for the map, so the old 10528 MB total goes.
    let mut m = island_load(10_528);
    m.on_counters(20_000, c(100 * MB + 200 * 1024, 0), None);
    assert_eq!(bar_captions(&m.view(20_000).unwrap().progress, false).0, "0.2 MB / 10528 MB  ·  0%", "this run keeps the total it showed");
    m.on_game_poll(30_000, "TheIsland", false, true);
    assert_eq!(m.sizes.get("map:theisland").map(|s| s.bytes), Some(200 * 1024));
    let mut next = TinyModel::new(0, m.sizes.clone());
    next.on_load_map(1_000, "TheIsland");
    let v = next.view(1_000).unwrap();
    assert_eq!((v.progress.expected, v.progress.frac), (None, None), "under 1 MB is no total: indeterminate");
}

#[test]
fn background_steam_bytes_are_not_the_games() {
    let live = ark_stream::origin::LiveStreamCounters {
        raw_bytes_served: 50 * MB,
        raw_bytes_from_origin: Some(900 * MB),
        network_bytes: None,
        files_opened: 3,
        umap_opens: 1,
        background_from_origin: 880 * MB,
    };
    let got = Counters::from_live(&live, c(0, 7 * MB));
    assert_eq!((got.served, got.from_origin, got.network), (50 * MB, 20 * MB, 7 * MB));
    let busy = ark_stream::origin::LiveStreamCounters { raw_bytes_from_origin: None, ..live };
    assert_eq!(Counters::from_live(&busy, c(0, 7 * MB)).from_origin, 7 * MB, "cache busy: keep the last value");
}

#[test]
fn compact_strip_caption_is_one_short_number() {
    let view = |done: u64, expected: Option<u64>, finished: bool| View {
        stage_index: 2,
        map_name: None,
        title: String::new(),
        progress: progress(done, 0, expected, 0.0, finished),
        elapsed_s: 0,
        now_path: None,
        finished,
        alpha: 1.0,
        compact: true,
    };
    assert_eq!(ministrip::mini_caption(&view(400 * MB, Some(800 * MB), false)), "50%");
    assert_eq!(ministrip::mini_caption(&view(900 * MB, Some(800 * MB), false)), "almost done");
    assert_eq!(ministrip::mini_caption(&view(412 * MB, None, false)), "412 MB");
    assert_eq!(ministrip::mini_caption(&view(412 * MB, None, true)), "Done");
}

#[test]
fn stage_sizes_round_trip_and_bad_files() {
    let dir = std::env::temp_dir().join(format!("tiny-overlay-sizes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("cache").join(sizes::FILE_NAME);
    assert_eq!(StageSizes::load(&path).stages.len(), 0, "missing file starts empty");

    let mut s = StageSizes::default();
    s.record("boot", 12 * MB, 5_000);
    s.record("map:theisland", 870 * MB, 120_000);
    s.save(&path).unwrap();
    let back = StageSizes::load(&path);
    assert_eq!(back.get("boot"), Some(StageSize { bytes: 12 * MB, ms: 5_000 }));
    assert_eq!(back.get("map:theisland").map(|x| x.bytes), Some(870 * MB));
    assert!(!path.with_extension("json.tmp").exists());

    // Latest run wins.
    let mut again = back.clone();
    again.record("boot", 13 * MB, 4_000);
    again.save(&path).unwrap();
    assert_eq!(StageSizes::load(&path).get("boot").map(|x| x.bytes), Some(13 * MB));

    std::fs::write(&path, b"{not json").unwrap();
    assert!(StageSizes::load(&path).stages.is_empty());
    std::fs::write(&path, br#"{"version":99,"stages":{"boot":{"bytes":1,"ms":1}}}"#).unwrap();
    assert!(StageSizes::load(&path).stages.is_empty(), "other versions are ignored");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn asset_paths_and_numbers_read_well() {
    assert_eq!(
        short_asset_path("ShooterGame/Content/Maps/TheIslandSubMaps/Terrain/AB_A1_Near.umap"),
        "Maps/TheIslandSubMaps/…/AB_A1_Near.umap"
    );
    assert_eq!(short_asset_path("ShooterGame/Content/PrimalEarth/Rex.uasset"), "PrimalEarth/Rex.uasset");
    assert_eq!(short_asset_path("Engine\\Content\\EngineFonts\\Roboto.ufont"), "EngineFonts/Roboto.ufont");
    assert_eq!(map_key_of_umap("shootergame/content/maps/theislandsubmaps/theisland.umap").as_deref(), Some("theisland"));
    assert_eq!(map_key_of_umap("shootergame/content/maps/theislandsubmaps/theisland.uasset"), None);
    assert_eq!(map_display_name("scorchedearth"), "Scorched Earth");
    assert_eq!(fmt_mb(870 * MB), "870 MB");
    assert_eq!(fmt_mb(MB * 3 / 2), "1.5 MB");
    assert_eq!(fmt_duration(65), "1:05");
    assert_eq!(fmt_duration(3_725), "1:02:05");
}

// ---------------------------------------------------------------------------
// Join strip (`strip.rs`)
// ---------------------------------------------------------------------------

use crate::join_overlay::{JoinPhase, JoinPhaseMachine};
use strip::{JoinTracker, strip_captions, strip_frac};

fn jc(served_mb: u64, steam_mb: u64, wire_mb: u64) -> Counters {
    Counters { served: served_mb * MB, from_origin: steam_mb * MB, network: wire_mb * MB }
}

fn js(phase: JoinPhase, target: &str, map: &str, hide_at_ms: Option<u64>) -> JoinSnapshot {
    JoinSnapshot { phase, target: target.into(), map: map.into(), started_ms: 0, hide_at_ms }
}

#[test]
fn join_steps_group_the_eight_join_phases() {
    use strip::step_of;
    assert_eq!(step_of(&JoinPhase::QueryingServer), Some(0));
    assert_eq!(step_of(&JoinPhase::SigningSteamTicket), Some(0));
    assert_eq!(step_of(&JoinPhase::DownloadingMods { ready: 1, total: 6, mb: 9 }), Some(1));
    assert_eq!(step_of(&JoinPhase::LoadingMods { mod_count: 6 }), Some(1));
    assert_eq!(step_of(&JoinPhase::LoadingMap), Some(2));
    assert_eq!(step_of(&JoinPhase::Spawning), Some(3));
    assert_eq!(step_of(&JoinPhase::Failed { reason: "x".into() }), None);
}

#[test]
fn join_strip_tracks_step_bytes_disk_vs_steam_speed_eta_and_records_sizes() {
    let mut sizes = StageSizes::default();
    sizes.record("mods:1.2.3.4:7777", 1_000 * MB, 60_000);
    let mut t = JoinTracker::default();
    let connect = js(JoinPhase::Connecting, "1.2.3.4:7777", "", None);
    assert!(!t.update(0, Some(&connect), jc(100, 10, 5), &mut sizes));
    let v = t.view(500, Some(&connect)).unwrap();
    assert_eq!((v.step, v.bytes.is_none(), strip_frac(&v)), (0, true, None), "connecting: nothing streams, bar indeterminate");
    assert_eq!(strip_captions(&v), ("Network handshake".to_string(), "0:00".to_string()));

    // The handshake note replaces the address in `target`; the server key must survive it.
    let mods = js(JoinPhase::LoadingMods { mod_count: 6 }, "Server accepted connection", "", None);
    for (i, now) in [1_000u64, 2_000, 3_000, 4_000].into_iter().enumerate() {
        let k = i as u64;
        t.update(now, Some(&mods), jc(100 + 100 * k, 10 + 20 * k, 5 + 10 * k), &mut sizes);
    }
    let v = t.view(4_000, Some(&mods)).unwrap();
    assert_eq!((v.step, v.title.as_str(), v.context.as_str()), (1, "Loading 6 mods", "1.2.3.4:7777"));
    let b = v.bytes.as_ref().unwrap();
    assert_eq!((b.progress.done, b.from_disk, b.from_steam), (300 * MB, 240 * MB, 60 * MB));
    assert_eq!((b.progress.frac, b.progress.eta_s), (Some(0.3), Some(7)), "bar tracks bytes against last run; 700 MB left at 100 MB/s");
    assert_eq!(
        strip_captions(&v),
        ("300 MB / 1000 MB  ·  30%".to_string(), "disk 240 MB (80%)  ·  Steam 60.0 MB  ·  ↓ 10.0 MB/s  ·  0:07 left".to_string())
    );

    // Map step: the mods step records its size under the server; no map record yet -> indeterminate.
    let map = js(JoinPhase::LoadingMap, "Server accepted connection", "TheIsland", None);
    assert!(t.update(5_000, Some(&map), jc(400, 70, 35), &mut sizes), "mods size recorded");
    assert_eq!(sizes.get("mods:1.2.3.4:7777").map(|s| s.bytes), Some(300 * MB));
    t.update(5_500, Some(&map), jc(450, 80, 40), &mut sizes);
    let v = t.view(5_500, Some(&map)).unwrap();
    assert_eq!((v.title.as_str(), v.context.as_str()), ("Loading The Island", "1.2.3.4:7777  ·  The Island"));
    assert_eq!((v.bytes.as_ref().unwrap().progress.done, strip_frac(&v)), (50 * MB, None));
    assert!(strip_captions(&v).0.starts_with("50.0 MB read"));

    // World step finishes: its bytes are recorded, the strip summarises the whole join.
    let spawning = js(JoinPhase::Spawning, "Server accepted connection", "TheIsland", None);
    t.update(6_000, Some(&spawning), jc(450, 80, 40), &mut sizes);
    let done = js(JoinPhase::Spawning, "Server accepted connection", "TheIsland", Some(9_000));
    assert!(t.update(7_000, Some(&done), jc(500, 90, 45), &mut sizes), "world size recorded");
    assert_eq!(sizes.get("world:theisland").map(|s| s.bytes), Some(50 * MB));
    let v = t.view(8_800, Some(&done)).unwrap();
    assert!(v.finished && v.title == "Welcome to The Island" && strip_frac(&v) == Some(1.0));
    assert_eq!(v.total, (400 * MB, 80 * MB));
    assert_eq!(strip_captions(&v), ("400 MB read  ·  80% from disk".to_string(), "Steam 80.0 MB  ·  joined in 0:07".to_string()));
    assert!((v.alpha - 0.5).abs() < 0.01, "fades over the last {FADE_MS} ms");
    assert!(!t.update(9_100, None, jc(500, 90, 45), &mut sizes));
    assert!(t.view(9_100, None).is_none());
}

#[test]
fn failed_join_freezes_without_recording_and_mod_sync_counts_mods() {
    let mut sizes = StageSizes::default();
    let mut t = JoinTracker::default();
    let sync = js(JoinPhase::DownloadingMods { ready: 2, total: 6, mb: 120 }, "1.2.3.4:7777", "", None);
    t.update(0, Some(&sync), jc(0, 0, 0), &mut sizes);
    let v = t.view(0, Some(&sync)).unwrap();
    assert_eq!((v.title.as_str(), strip_frac(&v)), ("Downloading mods  2/6", Some(2.0 / 6.0)));
    assert_eq!(strip_captions(&v), ("120 MB downloaded".to_string(), "2/6 mods  ·  Steam Workshop".to_string()));

    let mods = js(JoinPhase::LoadingMods { mod_count: 6 }, "1.2.3.4:7777", "", None);
    t.update(1_000, Some(&mods), jc(0, 0, 0), &mut sizes);
    assert_eq!(sizes.get("moddl:1.2.3.4:7777").map(|s| s.bytes), Some(120 * MB), "mod download size recorded on transition");
    t.update(2_000, Some(&mods), jc(50, 5, 5), &mut sizes);
    let failed = js(JoinPhase::Failed { reason: "Server unreachable".into() }, "1.2.3.4:7777", "", Some(7_000));
    assert!(!t.update(2_500, Some(&failed), jc(60, 6, 6), &mut sizes));
    assert_eq!(sizes.get("mods:1.2.3.4:7777"), None, "a failed step is not a size record");
    let v = t.view(3_000, Some(&failed)).unwrap();
    assert!(v.failed && !v.finished && v.bytes.is_none());
    assert_eq!((v.step, v.title.as_str()), (1, "Join failed: Server unreachable"));
    assert_eq!(strip_captions(&v), ("Back to the menu".to_string(), String::new()));

    // Back at the menu mid-load (join_overlay hides without a spawn): frozen, not recorded, not "joined".
    let mut sizes2 = StageSizes::default();
    let mut t = JoinTracker::default();
    let map = js(JoinPhase::LoadingMap, "1.2.3.4:7777", "TheIsland", None);
    t.update(0, Some(&map), jc(0, 0, 0), &mut sizes2);
    let menu = js(JoinPhase::LoadingMap, "1.2.3.4:7777", "TheIsland", Some(3_000));
    assert!(!t.update(1_000, Some(&menu), jc(20, 0, 0), &mut sizes2));
    assert!(!t.view(1_000, Some(&menu)).unwrap().finished && sizes2.stages.is_empty());

    // A retry after a failure is a new join (new start time): bytes and totals restart.
    let mut t = JoinTracker::default();
    let fail = js(JoinPhase::Failed { reason: "x".into() }, "1.2.3.4:7777", "", Some(9_000));
    t.update(1_000, Some(&js(JoinPhase::LoadingMods { mod_count: 1 }, "1.2.3.4:7777", "", None)), jc(10, 0, 0), &mut sizes2);
    t.update(2_000, Some(&fail), jc(30, 0, 0), &mut sizes2);
    let retry = JoinSnapshot { started_ms: 3_000, ..js(JoinPhase::LoadingMods { mod_count: 1 }, "1.2.3.4:7777", "", None) };
    t.update(3_000, Some(&retry), jc(40, 0, 0), &mut sizes2);
    t.update(4_000, Some(&retry), jc(45, 0, 0), &mut sizes2);
    let v = t.view(4_000, Some(&retry)).unwrap();
    assert_eq!((v.bytes.unwrap().progress.done, v.total.0), (5 * MB, 5 * MB));
}

#[test]
fn mod_download_strip_shows_live_bytes_speed_unpacking_and_clean_server() {
    use crate::modsync::DownloadProgress;
    let mut sizes = StageSizes::default();
    let mut t = JoinTracker::default();
    // Placeholder `:0` port before A2S resolves must not appear in context.
    let s0 = js(JoinPhase::DownloadingMods { ready: 0, total: 8, mb: 0 }, "147.135.6.166:0", "", None);
    let dl0 = DownloadProgress { ready: 0, downloaded: 0, total: 8, bytes: 0, unpacking: false };
    t.update_with(0, Some(&s0), jc(0, 0, 0), Some(dl0), 0, &mut sizes);
    let v0 = t.view(0, Some(&s0)).unwrap();
    assert_eq!(v0.context, "147.135.6.166");
    assert_eq!(strip_frac(&v0), None, "0 downloaded with no prior record glides instead of freezing at 0%");

    let dl1 = DownloadProgress { ready: 0, downloaded: 1, total: 8, bytes: 20 * MB, unpacking: false };
    t.update_with(1_000, Some(&s0), jc(0, 0, 0), Some(dl1), 0, &mut sizes);
    let dl2 = DownloadProgress { ready: 0, downloaded: 2, total: 8, bytes: 40 * MB, unpacking: false };
    t.update_with(2_000, Some(&s0), jc(0, 0, 0), Some(dl2), 0, &mut sizes);
    let v2 = t.view(2_000, Some(&s0)).unwrap();
    assert_eq!(v2.title, "Downloading mods  2/8");
    assert_eq!(strip_captions(&v2), ("40.0 MB downloaded".to_string(), "2/8 mods  ·  ↓ 20.0 MB/s".to_string()));

    let unpack = DownloadProgress { ready: 5, downloaded: 8, total: 8, bytes: 180 * MB, unpacking: true };
    t.update_with(5_000, Some(&s0), jc(0, 0, 0), Some(unpack), 0, &mut sizes);
    let vu = t.view(5_000, Some(&s0)).unwrap();
    assert_eq!(vu.title, "Unpacking mods  5/8");
    assert_eq!(strip_frac(&vu), Some(5.0 / 8.0));
    assert_eq!(strip_captions(&vu), ("5 of 8 mods unpacked".to_string(), "180 MB from Steam Workshop  ·  unpacking".to_string()));

    // Transition to LoadingMods with all files local (0 stream bytes, live asset count).
    let lm = js(JoinPhase::LoadingMods { mod_count: 8 }, "147.135.6.166:7821", "", None);
    t.update_with(6_000, Some(&lm), jc(0, 0, 0), None, 100, &mut sizes);
    t.update_with(7_000, Some(&lm), jc(0, 0, 0), None, 4_350, &mut sizes);
    let vl = t.view(7_000, Some(&lm)).unwrap();
    assert_eq!(strip_captions(&vl), ("4250 assets loaded".to_string(), "from local disk".to_string()));
}

#[test]
fn join_snapshot_is_none_when_idle_or_past_its_hide_time() {
    let mut m = JoinPhaseMachine::default();
    assert!(m.snapshot(0).is_none());
    m.on_connecting("1.2.3.4:7777?Password=x", 100);
    let s = m.snapshot(150).unwrap();
    assert_eq!((s.phase, s.target.as_str(), s.started_ms, s.hide_at_ms), (JoinPhase::Connecting, "1.2.3.4:7777", 100, None));
    m.on_failed("boom", 200);
    assert!(m.snapshot(200 + 4_999).is_some());
    assert!(m.snapshot(200 + 5_000).is_none());
}
