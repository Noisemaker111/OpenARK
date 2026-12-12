// stream_cache_retention.rs — Tiny cache choices: new default, button cycle,
// decimal labels, and receipt retention across reapply (no migration).

mod common;

use ark_patcher::game::{
    format_stream_cache_mb, next_larger_stream_cache_mb, next_stream_cache_mb,
    resolve_stream_cache_mb, stream_cache_is_max, DEFAULT_STREAM_CACHE_MB, MAX_STREAM_CACHE_MB,
    STREAM_CACHE_MB_CHOICES,
};
use common::*;

fn persisted_cache_mb(fx: &TempFixture) -> u32 {
    let receipt = StreamInstallReceipt::load(Game::Ase, &fx.ase_stream_dir)
        .unwrap()
        .expect("stream receipt");
    let cfg: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(
            Game::Ase
                .win64_dir(&fx.ase_stream_dir)
                .join(STREAM_CONFIG_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        cfg["cache_mb"].as_u64().expect("cache_mb in ark-stream.json") as u32,
        receipt.stream_cache_mb,
        "ark-stream.json and the receipt must agree"
    );
    receipt.stream_cache_mb
}

#[test]
fn cache_choices_cycle_and_decimal_labels() {
    assert_eq!(DEFAULT_STREAM_CACHE_MB, 3072);
    assert_eq!(STREAM_CACHE_MB_CHOICES, [128, 512, 3072, 8192]);
    assert_eq!(next_stream_cache_mb(128), 512);
    assert_eq!(next_stream_cache_mb(512), 3072);
    assert_eq!(next_stream_cache_mb(3072), 8192);
    assert_eq!(next_stream_cache_mb(8192), 128);
    // Non-cycle receipt values advance to the next larger choice, never reset.
    assert_eq!(next_stream_cache_mb(0), 128);
    assert_eq!(next_stream_cache_mb(1024), 3072);
    assert_eq!(next_stream_cache_mb(9000), 128);

    assert_eq!(format_stream_cache_mb(128), "134 MB");
    assert_eq!(format_stream_cache_mb(512), "537 MB");
    assert_eq!(format_stream_cache_mb(3072), "3.22 GB");
    assert_eq!(format_stream_cache_mb(8192), "8.59 GB");
}

#[test]
fn resolve_retains_receipt_choice_and_honours_explicit_override() {
    // Fresh install: new default.
    assert_eq!(resolve_stream_cache_mb(None, None), 3072);
    // Existing receipt: retained, no automatic migration to the new default.
    assert_eq!(resolve_stream_cache_mb(None, Some(128)), 128);
    assert_eq!(resolve_stream_cache_mb(None, Some(512)), 512);
    assert_eq!(resolve_stream_cache_mb(None, Some(8192)), 8192);
    // Explicit (GUI button / caller) choice wins over the receipt.
    assert_eq!(resolve_stream_cache_mb(Some(8192), Some(128)), 8192);
}

#[test]
fn fresh_install_uses_default_and_reapply_retains_receipt_choice() {
    // Fresh install with no explicit choice -> 3072 (3.22 GB).
    let fx = TempFixture::new("cache-default", None);
    let cfg = fx.cfg();
    assert_eq!(cfg.cache_mb, None);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert_eq!(persisted_cache_mb(&fx), 3072);

    // Install with an explicit small choice, then reapply Stream with no
    // explicit choice (CLI / reinstall path): the receipt choice survives.
    let fx = TempFixture::new("cache-retain-reapply", None);
    let mut cfg = fx.cfg();
    cfg.cache_mb = Some(128);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert_eq!(persisted_cache_mb(&fx), 128);

    let mut reapply = fx.cfg();
    reapply.cache_mb = None;
    install_modules(&reapply, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert_eq!(persisted_cache_mb(&fx), 128, "reapply must not migrate 128 -> 3072");

    // GUI "Reapply patch" is Perf-only; it must not touch the stream choice
    // even when the caller's config carries a different cache value.
    let mut perf_reapply = fx.cfg();
    perf_reapply.cache_mb = Some(8192);
    install_modules(&perf_reapply, Game::Ase, &[PatchModule::Perf]).unwrap();
    assert_eq!(persisted_cache_mb(&fx), 128);

    // An explicit new choice (user cycled the button, then reinstalls) wins.
    let mut override_cfg = fx.cfg();
    override_cfg.cache_mb = Some(8192);
    install_modules(&override_cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert_eq!(persisted_cache_mb(&fx), 8192);

    // But reapply never shrinks an existing owner's cache.
    let mut shrink_cfg = fx.cfg();
    shrink_cfg.cache_mb = Some(128);
    install_modules(&shrink_cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert_eq!(persisted_cache_mb(&fx), 8192, "reapply must not shrink 8192 -> 128");
}

fn stream_cfg_path(fx: &TempFixture) -> PathBuf {
    Game::Ase
        .win64_dir(&fx.ase_stream_dir)
        .join(STREAM_CONFIG_FILENAME)
}

fn grow_cfg(fx: &TempFixture) -> PatcherConfig {
    let mut cfg = fx.cfg();
    cfg.stream_dir_override = Some(fx.ase_stream_dir.clone());
    cfg
}

/// Add unrelated fields to ark-stream.json the way a legitimate prior writer
/// would: update the receipt integrity entry to match the new bytes.
fn add_unrelated_fields(fx: &TempFixture) {
    let path = stream_cfg_path(fx);
    let mut v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    v["user_note"] = serde_json::json!("keep-me");
    v["custom_list"] = serde_json::json!([1, 2, 3]);
    let bytes = format!("{}\n", serde_json::to_string_pretty(&v).unwrap()).into_bytes();
    fs::write(&path, &bytes).unwrap();
    let mut receipt =
        StreamInstallReceipt::load(Game::Ase, &fx.ase_stream_dir).unwrap().unwrap();
    let key = StreamInstallReceipt::file_key("ShooterGame/Binaries/Win64/ark-stream.json");
    let entry = receipt.files.get_mut(&key).expect("config entry");
    entry.sha256 = sha256_bytes(&bytes);
    entry.bytes = bytes.len() as u64;
    receipt.save(&fx.ase_stream_dir).unwrap();
}

#[test]
fn grow_helpers_never_shrink_or_wrap() {
    assert_eq!(MAX_STREAM_CACHE_MB, 8192);
    assert_eq!(next_larger_stream_cache_mb(128), Some(512));
    assert_eq!(next_larger_stream_cache_mb(3072), Some(8192));
    assert_eq!(next_larger_stream_cache_mb(1024), Some(3072));
    assert_eq!(next_larger_stream_cache_mb(8192), None);
    assert_eq!(next_larger_stream_cache_mb(9000), None);
    assert!(stream_cache_is_max(8192));
    assert!(!stream_cache_is_max(3072));
}

#[test]
fn grow_in_place_preserves_data_fields_and_other_receipt_entries() {
    let fx = TempFixture::new("cache-grow", None);
    let mut cfg = fx.cfg();
    cfg.cache_mb = Some(128);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();

    // Simulate downloaded cache data that a wipe/reinstall would destroy.
    let sentinel = fx.ase_stream_dir.join("ark-cache").join("block.bin");
    fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
    fs::write(&sentinel, b"downloaded-cache-bytes").unwrap();
    add_unrelated_fields(&fx);

    let before_cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(stream_cfg_path(&fx)).unwrap()).unwrap();
    let before_receipt =
        StreamInstallReceipt::load(Game::Ase, &fx.ase_stream_dir).unwrap().unwrap();
    let cfg_key = StreamInstallReceipt::file_key("ShooterGame/Binaries/Win64/ark-stream.json");
    let before_tree = snapshot_tree(&fx.ase_stream_dir);

    // Grow with a stale/smaller explicit cfg value: receipt is authoritative.
    let mut g = grow_cfg(&fx);
    g.cache_mb = Some(128);
    assert_eq!(grow_stream_cache_in_place(&g, Game::Ase, false).unwrap(), 512);
    assert_eq!(persisted_cache_mb(&fx), 512);

    let after_cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(stream_cfg_path(&fx)).unwrap()).unwrap();
    assert_eq!(after_cfg["cache_mb"], 512);
    assert_eq!(after_cfg["user_note"], "keep-me", "unrelated fields preserved");
    assert_eq!(after_cfg["custom_list"], serde_json::json!([1, 2, 3]));
    for (k, v) in before_cfg.as_object().unwrap() {
        if k != "cache_mb" {
            assert_eq!(&after_cfg[k], v, "field {k} preserved");
        }
    }

    let after_receipt =
        StreamInstallReceipt::load(Game::Ase, &fx.ase_stream_dir).unwrap().unwrap();
    assert_eq!(after_receipt.stream_cache_mb, 512);
    for (k, v) in &before_receipt.files {
        if k != &cfg_key {
            assert_eq!(after_receipt.files.get(k), Some(v), "receipt entry {k} preserved");
        }
    }
    assert_eq!(after_receipt.stream_origin_url, before_receipt.stream_origin_url);
    assert_eq!(after_receipt.stream_ram_mb, before_receipt.stream_ram_mb);

    // Only the config and receipt changed; payloads and cache data retained.
    let after_tree = snapshot_tree(&fx.ase_stream_dir);
    for (rel, hash) in &before_tree {
        if rel.ends_with(STREAM_CONFIG_FILENAME) || rel.ends_with(STREAM_RECEIPT_FILENAME) {
            continue;
        }
        assert_eq!(after_tree.get(rel), Some(hash), "{rel} must be retained byte-for-byte");
    }
    assert_eq!(fs::read(&sentinel).unwrap(), b"downloaded-cache-bytes");

    // Grow again to the maximum, then refuse (no wrap/shrink).
    assert_eq!(grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).unwrap(), 3072);
    assert_eq!(grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).unwrap(), 8192);
    let err = grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).unwrap_err();
    assert!(err.contains("largest"), "max grow must refuse: {err}");
    assert_eq!(persisted_cache_mb(&fx), 8192);
}

#[test]
fn grow_failures_write_nothing() {
    // Game running.
    let fx = TempFixture::new("cache-grow-running", None);
    let mut cfg = fx.cfg();
    cfg.cache_mb = Some(512);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let cfg_before = fs::read(stream_cfg_path(&fx)).unwrap();
    let receipt_before = fs::read(StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)).unwrap();
    let err = grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, true).unwrap_err();
    assert!(err.contains("Close ARK"), "{err}");
    assert_eq!(fs::read(stream_cfg_path(&fx)).unwrap(), cfg_before);
    assert_eq!(fs::read(StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)).unwrap(), receipt_before);

    // No managed Tiny install.
    let fx = TempFixture::new("cache-grow-none", None);
    assert!(grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).is_err());
    assert!(!stream_cfg_path(&fx).exists());

    // Steam install pointed at as the Tiny folder: never write there.
    let fx = TempFixture::new("cache-grow-steam", None);
    let mut cfg = fx.cfg();
    cfg.cache_mb = Some(512);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let mut steam_cfg = fx.cfg();
    steam_cfg.stream_dir_override = Some(fx.ase_dir.clone());
    assert!(grow_stream_cache_in_place(&steam_cfg, Game::Ase, false).is_err());
    assert!(!fx.ase_dir.join("ShooterGame/Binaries/Win64").join(STREAM_CONFIG_FILENAME).exists());
    assert_eq!(persisted_cache_mb(&fx), 512);
    let staged = stream_cfg_path(&fx).with_extension("json.tmp");
    fs::write(&staged, b"other install in progress").unwrap();
    assert!(grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).is_err());
    assert_eq!(fs::read(&staged).unwrap(), b"other install in progress");
    assert_eq!(persisted_cache_mb(&fx), 512);

    // Tampered config (hash no longer matches receipt): refuse, no writes.
    let fx = TempFixture::new("cache-grow-tampered", None);
    let mut cfg = fx.cfg();
    cfg.cache_mb = Some(512);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let path = stream_cfg_path(&fx);
    let mut v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    v["cache_mb"] = serde_json::json!(8192);
    let tampered = format!("{}\n", serde_json::to_string_pretty(&v).unwrap()).into_bytes();
    fs::write(&path, &tampered).unwrap();
    let receipt_before = fs::read(StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)).unwrap();
    assert!(grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).is_err());
    assert_eq!(fs::read(&path).unwrap(), tampered);
    assert_eq!(fs::read(StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)).unwrap(), receipt_before);

    // Symlinked config file: refuse and leave the target untouched.
    #[cfg(unix)]
    {
        let fx = TempFixture::new("cache-grow-symlink", None);
        let mut cfg = fx.cfg();
        cfg.cache_mb = Some(512);
        install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
        let path = stream_cfg_path(&fx);
        let target = fx.root.join("outside-target.json");
        fs::copy(&path, &target).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let err = grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        assert_eq!(fs::read(&target).unwrap(), fs::read(&path).unwrap());
    }
}

#[test]
fn grow_rolls_back_config_when_receipt_save_fails() {
    let fx = TempFixture::new("cache-grow-rollback", None);
    let mut cfg = fx.cfg();
    cfg.cache_mb = Some(512);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let cfg_before = fs::read(stream_cfg_path(&fx)).unwrap();
    let receipt_before = fs::read(StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)).unwrap();

    // Receipt save writes "<receipt>.json.tmp" via a sibling temp file;
    // occupying that path with a directory makes the receipt commit fail
    // after the config commit, exercising rollback on every platform.
    let tmp_blocker = StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)
        .with_extension("json.tmp");
    fs::create_dir_all(&tmp_blocker).unwrap();

    let err = grow_stream_cache_in_place(&grow_cfg(&fx), Game::Ase, false).unwrap_err();
    assert!(err.contains("receipt"), "{err}");
    assert_eq!(fs::read(stream_cfg_path(&fx)).unwrap(), cfg_before, "config rolled back");
    assert_eq!(
        fs::read(StreamInstallReceipt::path_in_stream_dir(&fx.ase_stream_dir)).unwrap(),
        receipt_before,
        "receipt unchanged"
    );
    assert_eq!(persisted_cache_mb(&fx), 512);
}
