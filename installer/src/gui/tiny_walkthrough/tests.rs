use super::*;

fn snap(has_key: bool, gid: Option<u64>, app: AppPresence) -> Snapshot {
    Snapshot {
        has_key,
        manifest_gid: gid,
        app,
    }
}

#[test]
fn key_and_manifest_present_skip_to_install() {
    assert_eq!(
        first_step(&snap(true, Some(7), AppPresence::Absent)),
        Step::Install {
            from_local: false,
            note: None
        }
    );
    // Without either, step 1.
    assert_eq!(first_step(&snap(true, None, AppPresence::Absent)), Step::Unlock);
    assert_eq!(first_step(&snap(false, Some(7), AppPresence::Absent)), Step::Unlock);
}

#[test]
fn key_appearing_moves_to_stop_download() {
    let downloading = snap(false, None, AppPresence::Downloading);
    assert_eq!(advance(&Step::Unlock, &downloading, None), None);
    // Manifest without key yet: keep waiting.
    assert_eq!(advance(&Step::Unlock, &snap(false, Some(7), AppPresence::Downloading), None), None);
    assert_eq!(
        advance(&Step::Unlock, &snap(true, Some(7), AppPresence::Downloading), None),
        Some(Step::StopDownload)
    );
}

#[test]
fn uninstall_detected_moves_to_install() {
    assert_eq!(advance(&Step::StopDownload, &snap(true, Some(7), AppPresence::Downloading), None), None);
    assert_eq!(
        advance(&Step::StopDownload, &snap(true, Some(7), AppPresence::Absent), None),
        Some(Step::Install {
            from_local: false,
            note: Some(STOPPED_NOTE)
        })
    );
    assert_eq!(
        advance(&Step::StopDownload, &snap(true, Some(7), AppPresence::Paused), None),
        Some(Step::Install {
            from_local: false,
            note: Some(PAUSED_NOTE)
        })
    );
}

#[test]
fn full_install_never_offers_uninstall() {
    let full = snap(true, Some(7), AppPresence::FullyInstalled);
    assert_eq!(
        first_step(&full),
        Step::Install {
            from_local: true,
            note: None
        }
    );
    // Full install but Steam lost its file list: explain, never step 1-2.
    assert_eq!(
        first_step(&snap(false, None, AppPresence::FullyInstalled)),
        Step::Failed(FILE_LIST_MISSING.into())
    );
    // Download finished while on step 2: install from it, uninstall nothing.
    assert_eq!(
        advance(&Step::StopDownload, &full, None),
        Some(Step::Install {
            from_local: true,
            note: None
        })
    );
    for app in [AppPresence::Absent, AppPresence::Downloading, AppPresence::Paused, AppPresence::FullyInstalled] {
        let s = snap(true, Some(1), app);
        assert_ne!(first_step(&s), Step::StopDownload);
    }
}

#[test]
fn no_license_reported_after_steam_never_starts() {
    let nothing = snap(false, None, AppPresence::Absent);
    assert_eq!(advance(&Step::Unlock, &nothing, None), None);
    assert_eq!(advance(&Step::Unlock, &nothing, Some(Duration::from_secs(60))), None);
    assert_eq!(
        advance(&Step::Unlock, &nothing, Some(NOT_OWNED_AFTER)),
        Some(Step::Failed(NOT_OWNED.into()))
    );
    // Steam created the install entry: it owns ARK, keep waiting.
    assert_eq!(
        advance(&Step::Unlock, &snap(false, None, AppPresence::Downloading), Some(NOT_OWNED_AFTER)),
        None
    );
}

#[test]
fn steps_number_per_path() {
    let install = |from_local| Step::Install { from_local, note: None };
    // Path B: Unlock, Stop, Install, Launch.
    assert_eq!(Step::Unlock.number(false), Some((1, 4)));
    assert_eq!(Step::StopDownload.number(false), Some((2, 4)));
    assert_eq!(install(false).number(false), Some((3, 4)));
    assert_eq!(Step::Ready { note: None }.number(false), Some((4, 4)));
    // Path A: Install, Free space, Launch.
    assert_eq!(install(true).number(true), Some((1, 3)));
    assert_eq!(Step::FreeSpace { bytes: 1 }.number(true), Some((2, 3)));
    assert_eq!(Step::Ready { note: None }.number(true), Some((3, 3)));
    assert_eq!(Step::Failed(String::new()).number(true), None);
}

#[test]
fn path_a_full_install_offers_optional_uninstall_and_detects_it() {
    let full = snap(true, Some(7), AppPresence::FullyInstalled);
    // 1. Install from the local files.
    let step = first_step(&full);
    assert_eq!(step, Step::Install { from_local: true, note: None });
    // 2. Offer the uninstall only when the full game is still there and sized.
    let free = after_install(true, 352_000_000_000, AppPresence::FullyInstalled);
    assert_eq!(free, Step::FreeSpace { bytes: 352_000_000_000 });
    assert_eq!(after_install(true, 0, AppPresence::FullyInstalled), Step::Ready { note: None });
    assert_eq!(after_install(true, 5, AppPresence::Absent), Step::Ready { note: None });
    // Path B never sees the free-space step.
    assert_eq!(after_install(false, 5, AppPresence::FullyInstalled), Step::Ready { note: None });
    // Never automatic: waiting while ARK is still installed.
    assert_eq!(advance(&free, &full, None), None);
    assert_eq!(advance(&free, &snap(true, Some(7), AppPresence::Downloading), None), None);
    // Player uninstalled in Steam: say so, then Launch.
    assert_eq!(
        advance(&free, &snap(true, Some(7), AppPresence::Absent), None),
        Some(Step::Ready { note: Some(REMOVED_NOTE) })
    );
}

#[test]
fn acf_size_on_disk_parses() {
    assert_eq!(
        acf_size_on_disk("\"AppState\"\n{\n\t\"appid\"\t\t\"346110\"\n\t\"SizeOnDisk\"\t\t\"352400000000\"\n}"),
        Some(352_400_000_000)
    );
    assert_eq!(acf_size_on_disk("\"AppState\" { \"appid\" \"1\" }"), None);
}

#[test]
fn player_settings_copy_keeps_existing_tiny_files() {
    let game = tempfile::tempdir().unwrap();
    let tiny = tempfile::tempdir().unwrap();
    let cfg = game.path().join("ShooterGame/Saved/Config/WindowsNoEditor");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("Input.ini"), b"keys").unwrap();
    std::fs::write(cfg.join("GameUserSettings.ini"), b"full").unwrap();
    let prof = game.path().join("ShooterGame/Saved/LocalProfiles");
    std::fs::create_dir_all(&prof).unwrap();
    std::fs::write(prof.join("PlayerLocalData.arkprofile"), b"me").unwrap();
    std::fs::create_dir_all(game.path().join("ShooterGame/Saved/SavedArksLocal")).unwrap();
    std::fs::write(game.path().join("ShooterGame/Saved/SavedArksLocal/TheIsland.ark"), b"world").unwrap();
    let tcfg = tiny.path().join("ShooterGame/Saved/Config/WindowsNoEditor");
    std::fs::create_dir_all(&tcfg).unwrap();
    std::fs::write(tcfg.join("GameUserSettings.ini"), b"tiny").unwrap();

    assert_eq!(copy_player_settings(game.path(), tiny.path()).unwrap(), 2);
    assert_eq!(std::fs::read(tcfg.join("Input.ini")).unwrap(), b"keys");
    assert_eq!(std::fs::read(tcfg.join("GameUserSettings.ini")).unwrap(), b"tiny");
    assert!(tiny.path().join("ShooterGame/Saved/LocalProfiles/PlayerLocalData.arkprofile").is_file());
    assert!(!tiny.path().join("ShooterGame/Saved/SavedArksLocal").exists());
}

#[test]
fn safe_rel_refuses_escapes() {
    assert_eq!(
        safe_rel("ShooterGame/Binaries/Win64/ShooterGame.exe").unwrap(),
        Path::new("ShooterGame").join("Binaries").join("Win64").join("ShooterGame.exe")
    );
    for bad in ["../x", "a/../../b", "C:/Windows/x", "a\\b", ""] {
        assert!(safe_rel(bad).is_err(), "{bad}");
    }
}

/// Fake Steam root on disk: the walkthrough reads it exactly like a real one.
struct FakeSteam {
    dir: tempfile::TempDir,
}

impl FakeSteam {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in ["config", "steamapps", "depotcache"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        FakeSteam { dir }
    }
    fn root(&self) -> SteamRoot {
        SteamRoot::at(self.dir.path())
    }
    fn set_key(&self) {
        let key = "0123456789abcdef".repeat(4);
        std::fs::write(
            self.dir.path().join("config/config.vdf"),
            format!(
                "\"InstallConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"depots\" {{ \"346111\" {{ \"DecryptionKey\" \"{key}\" }} }} }} }} }} }}"
            ),
        )
        .unwrap();
    }
    fn write_manifest(&self, depot: u32, gid: u64, bytes: &[u8]) {
        std::fs::write(
            self.dir.path().join("depotcache").join(format!("{depot}_{gid}.manifest")),
            bytes,
        )
        .unwrap();
    }
    fn set_app(&self, flags: Option<u32>) {
        let acf = self.dir.path().join("steamapps/appmanifest_346110.acf");
        match flags {
            Some(f) => std::fs::write(
                acf,
                format!("\"AppState\" {{ \"appid\" \"346110\" \"installdir\" \"ARK\" \"StateFlags\" \"{f}\" }}"),
            )
            .unwrap(),
            None => {
                let _ = std::fs::remove_file(acf);
            }
        }
    }
}

#[test]
fn walkthrough_follows_a_fake_steam_and_keeps_manifests_after_uninstall() {
    let steam = FakeSteam::new();
    let tiny_parent = tempfile::tempdir().unwrap();
    let tiny = tiny_parent.path().join("ARK (Stream)");
    let mut walk = Walkthrough::new(steam.root(), tiny.clone(), None);

    // Cold PC: no key, no manifest, no install entry -> step 1.
    let s = walk.observe();
    assert_eq!(s, snap(false, None, AppPresence::Absent));
    assert_eq!(first_step(&s), Step::Unlock);

    // Player clicked Install: Steam writes the entry, manifests (base + a DLC) and the key.
    steam.set_app(Some(1026));
    steam.write_manifest(346_111, 42, b"base manifest");
    steam.write_manifest(375_354, 9, b"ragnarok manifest");
    steam.write_manifest(999_999, 1, b"other game");
    assert_eq!(copy_manifests(&steam.root(), &tiny).unwrap(), 2);
    assert_eq!(copy_manifests(&steam.root(), &tiny).unwrap(), 0, "already copied");
    assert_eq!(advance(&Step::Unlock, &walk.observe(), None), None, "no key yet");
    steam.set_key();
    let s = walk.observe();
    assert_eq!(s, snap(true, Some(42), AppPresence::Downloading));
    assert_eq!(advance(&Step::Unlock, &s, None), Some(Step::StopDownload));

    // Player clicked Uninstall: Steam deletes the entry and its depotcache manifests.
    steam.set_app(None);
    std::fs::remove_file(steam.dir.path().join("depotcache/346111_42.manifest")).unwrap();
    let s = walk.observe();
    assert_eq!(s, snap(true, Some(42), AppPresence::Absent), "our copy still names the gid");
    assert_eq!(
        advance(&Step::StopDownload, &s, None),
        Some(Step::Install {
            from_local: false,
            note: Some(STOPPED_NOTE)
        })
    );
    let ours = tiny.join(STEAM_MANIFEST_DIR);
    assert_eq!(std::fs::read(ours.join("346111_42.manifest")).unwrap(), b"base manifest");
    assert_eq!(std::fs::read(ours.join("375354_9.manifest")).unwrap(), b"ragnarok manifest");
    assert!(!ours.join("999999_1.manifest").exists());
    // The depot key is never written into the Tiny folder.
    for e in std::fs::read_dir(&ours).unwrap().flatten() {
        let text = std::fs::read(e.path()).unwrap();
        assert!(!text.windows(16).any(|w| w == b"0123456789abcdef"));
    }

    // A second run on this PC: key + our manifest copy -> straight to step 3.
    let mut again = Walkthrough::new(steam.root(), tiny.clone(), None);
    assert_eq!(
        first_step(&again.observe()),
        Step::Install {
            from_local: false,
            note: None
        }
    );

    // Paused download is detected from StateFlags.
    steam.set_app(Some(1026 | STATE_UPDATE_PAUSED));
    assert_eq!(walk.observe().app, AppPresence::Paused);
    steam.set_app(Some(4));
    assert_eq!(walk.observe().app, AppPresence::FullyInstalled);
}

#[test]
fn core_selection_matches_hydration_rules() {
    let file = |name: &str| ManifestFile {
        name: name.into(),
        size: 1,
        flags: 0,
        sha_content: Vec::new(),
        chunks: Vec::new(),
    };
    let names = [
        "ShooterGame/Binaries/Win64/ShooterGame.exe",
        "ShooterGame/Binaries/Win64/ShooterGame.pdb",
        "ShooterGame/Binaries/Win64/BattlEye/BEClient_x64.dll",
        "ShooterGame/Binaries/Win64/ShooterGameServer.exe",
        "Engine/Config/BaseEngine.ini",
        "ShooterGame/Config/DefaultGame.ini",
        "ShooterGame/Content/Splash/Splash.bmp",
        "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap",
        "ShooterGame/Content/Cookinfo.bin",
        "ShooterGame/AssetRegistry.bin",
        "ShooterGame/ShooterGame.uproject",
        "PackageInfo.bin",
    ];
    let files: Vec<ManifestFile> = names.iter().map(|n| file(n)).collect();
    let picked: Vec<&str> = files
        .iter()
        .filter(|f| StreamBootstrap::classify_file(Game::Ase, &f.name) == StreamCoreDecision::CopyCore)
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(
        picked,
        [
            "ShooterGame/Binaries/Win64/ShooterGame.exe",
            "Engine/Config/BaseEngine.ini",
            "ShooterGame/Config/DefaultGame.ini",
            "ShooterGame/Content/Splash/Splash.bmp",
            "ShooterGame/Content/Cookinfo.bin",
            "ShooterGame/AssetRegistry.bin",
            "ShooterGame/ShooterGame.uproject",
            "PackageInfo.bin",
        ]
    );
}
