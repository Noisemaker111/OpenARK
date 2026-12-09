// server_hot_reload.rs — Real Windows DLL hot-reload proof for `asa-loader` + `asa_payload.dll`:
// load v1 -> attach -> persist LandscapeGrid & player session state -> live mtime/trigger watcher swap to v2 ->
// verify v1 FreeLibrary + shadow cleanup + preserved persistent state -> clean unload!

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use asa_loader::lifecycle;

fn find_built_server_payload_dll() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    for profile in ["debug", "release"] {
        let p = workspace_root
            .join("target")
            .join(profile)
            .join("asa_payload.dll");
        if p.is_file() {
            return p;
        }
    }
    panic!("asa_payload.dll not built yet (build with `cargo build -p asa-payload` first)");
}

#[test]
fn real_windows_server_dll_hot_reload_preserves_persistent_state_and_cleans_shadow_files() {
    let src_dll = find_built_server_payload_dll();
    let tmp_dir = std::env::temp_dir().join(format!(
        "asa_server_hot_reload_proof_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");

    let staged_dll = tmp_dir.join("asa_payload.dll");
    std::fs::copy(&src_dll, &staged_dll).expect("stage server payload v1");

    // 1. Load v1 via shadow copy (`asa_payload.live.<pid>.1.dll` -> `asa_payload_init`).
    let gen1 = lifecycle::load_or_swap_payload_from(&staged_dll).expect("load server v1");
    assert_eq!(gen1, 1);
    assert_eq!(lifecycle::current_generation(), 1);

    // 2. Store persistent LandscapeGrid handle cache & active player controller in loader state.
    let landscape_blob = b"LandscapeGrid:49_cells:0x7FF01234";
    let player_session_blob = 0x0000_01AA_DEAD_BEEFu64.to_le_bytes();
    lifecycle::persist_put("world_pop::landscape_cells_v1", landscape_blob);
    lifecycle::persist_put("local_mp::session_state_v1", &player_session_blob);

    // 3. Start background mtime/hash + trigger watcher and perform atomic replacement to v2!
    let watcher = lifecycle::spawn_payload_watcher(staged_dll.clone(), 25);
    let tmp_v2 = tmp_dir.join("asa_payload.dll.tmp");
    std::fs::copy(&src_dll, &tmp_v2).expect("copy v2 tmp");
    std::fs::rename(&tmp_v2, &staged_dll).expect("atomic rename v2");
    std::fs::write(staged_dll.with_extension("reload"), b"v2").expect("write trigger");

    let deadline = Instant::now() + Duration::from_secs(5);
    while lifecycle::current_generation() < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        lifecycle::current_generation(),
        2,
        "server watcher must hot-swap v1 -> v2 cleanly"
    );
    watcher.stop();

    // 4. Verify v1's shadow copy was freed & removed from disk!
    let v1_shadow = tmp_dir.join(format!("asa_payload.live.{}.1.dll", std::process::id()));
    assert!(
        !v1_shadow.exists(),
        "v1 server shadow DLL must be freed & deleted after hot-swap"
    );

    // 5. Verify persistent LandscapeGrid handles & player session survived v1 -> v2 hot-swap intact!
    assert_eq!(
        lifecycle::persist_get("world_pop::landscape_cells_v1").as_deref(),
        Some(landscape_blob.as_slice())
    );
    assert_eq!(
        lifecycle::persist_get("local_mp::session_state_v1").as_deref(),
        Some(player_session_blob.as_slice())
    );

    // 6. Clean unload (`asa_payload_shutdown` -> `FreeLibrary(v2)` -> delete v2 shadow).
    assert!(lifecycle::shutdown_payload());
    assert_eq!(lifecycle::current_generation(), 0);
    let v2_shadow = tmp_dir.join(format!("asa_payload.live.{}.2.dll", std::process::id()));
    assert!(
        !v2_shadow.exists(),
        "v2 server shadow DLL must be freed & deleted on shutdown"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
