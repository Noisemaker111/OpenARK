use super::*;

const MB: u64 = 1 << 20;

fn c(served: u64, from_origin: u64) -> Counters {
    Counters { served, from_origin }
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
