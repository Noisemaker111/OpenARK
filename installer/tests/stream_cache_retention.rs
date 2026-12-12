// stream_cache_retention.rs — Tiny cache choices: new default, button cycle,
// decimal labels, and receipt retention across reapply (no migration).

mod common;

use ark_patcher::game::{
    format_stream_cache_mb, next_stream_cache_mb, resolve_stream_cache_mb, DEFAULT_STREAM_CACHE_MB,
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
}
