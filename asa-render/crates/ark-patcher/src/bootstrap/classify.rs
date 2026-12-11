use super::*;

pub(super) fn normalize_rel(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_start_matches('/').to_string()
}

pub(super) fn has_dir_prefix(lower: &str, prefix: &str) -> bool {
    lower == prefix || lower.starts_with(&format!("{prefix}/"))
}

pub(super) fn is_versioned_ase_dev_dll(leaf: &str) -> bool {
    let Some(stem) = leaf.strip_suffix(".dll") else {
        return false;
    };
    for prefix in ["payload-v", "run-v"] {
        if let Some(rest) = stem.strip_prefix(prefix) {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_patcher_or_temp_artifact(lower: &str) -> bool {
    lower.ends_with(".arktmp")
        || lower.ends_with(".ark-patcher.bak")
        || lower.ends_with("/.ark-patcher-state.json")
        || lower == ".ark-patcher-state.json"
        || lower.ends_with("/.ark-patcher-stream.json")
        || lower == ".ark-patcher-stream.json"
}

pub(super) fn is_patcher_owned_source_file(game: Game, lower: &str) -> bool {
    if is_patcher_or_temp_artifact(lower) {
        return true;
    }
    match game {
        Game::Asa => {
            has_dir_prefix(lower, "shootergame/binaries/win64/ark-stream-cache")
                || matches!(
                    lower,
                    "shootergame/binaries/win64/version.dll"
                        | "shootergame/binaries/win64/asa_client_prof.dll"
                        | "shootergame/binaries/win64/ark_vk_pipeline.dll"
                        | "shootergame/binaries/win64/ark_renderer_host.dll"
                        | "shootergame/binaries/win64/asa-client-stream.exe"
                        | "shootergame/binaries/win64/ark-perf.json"
                        | "shootergame/binaries/win64/ark-stream.json"
                        | "shootergame/binaries/win64/ark-stream-manifest.json"
                )
        }
        Game::Ase => {
            has_dir_prefix(lower, "shootergame/binaries/win64/ark-payload")
                || lower.strip_prefix("shootergame/binaries/win64/").is_some_and(|leaf| {
                    !leaf.contains('/')
                        && (matches!(
                            leaf,
                            "d3d11.dll"
                                | "ark_vk_pipeline.dll"
                                | "ark_renderer_host.dll"
                                | "ark_payload.dll"
                                | "ark_symbols.bin"
                                | "ark-perf.json"
                                | "ark-stream.json"
                                | "ark-stream-manifest.json"
                                | "ark-stream.exe"
                                | "ark-render.log"
                                | "ark-render-diag.jsonl"
                        ) || is_versioned_ase_dev_dll(leaf))
                })
        }
    }
}

impl StreamBootstrap {
    /// Classify a relative path from an existing local Steam ARK install according to the
    /// minimal ~0.642 GiB ASA (`docs/ASA_SUB1GB_STREAMING.md`) and ~0.37 GiB ASE
    /// (`ark-render/tools/ase-thin-seed.ts`) core contracts.
    pub fn classify_file(game: Game, rel_path: &str) -> StreamCoreDecision {
        let norm = normalize_rel(rel_path);
        let lower = norm.to_ascii_lowercase();

        if lower.is_empty() || is_patcher_or_temp_artifact(&lower) {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(&lower, ".depotdownloader") {
            return StreamCoreDecision::SkipExcluded;
        }

        match game {
            Game::Asa => Self::classify_asa(&lower),
            Game::Ase => Self::classify_ase(&lower),
        }
    }

    fn classify_asa(lower: &str) -> StreamCoreDecision {
        // 1. Excluded runtime caches, build manifests, debug symbols, optional anti-cheat/crash tools,
        //    and preexisting patcher files inside Steam Win64 (replaced by verified staged payloads).
        if lower.ends_with(".pdb") {
            return StreamCoreDecision::SkipExcluded;
        }
        if lower.starts_with("manifest_") && lower.ends_with(".txt") {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(lower, "shootergame/saved")
            || has_dir_prefix(lower, "shootergame/content/movies")
            || has_dir_prefix(lower, "shootergame/binaries/win64/battleye")
            || has_dir_prefix(lower, "shootergame/binaries/win64/ark-stream-cache")
            || has_dir_prefix(lower, "engine/programs/crashreportclient")
            || lower.contains("crashreportclient")
        {
            return StreamCoreDecision::SkipExcluded;
        }
        if matches!(
            lower,
            "shootergame/binaries/win64/arkascendedserver.exe"
                | "shootergame/binaries/win64/arkascended_be.exe"
                | "shootergame/binaries/win64/version.dll"
                | "shootergame/binaries/win64/asa_client_prof.dll"
                | "shootergame/binaries/win64/ark_vk_pipeline.dll"
                | "shootergame/binaries/win64/ark_renderer_host.dll"
                | "shootergame/binaries/win64/asa-client-stream.exe"
                | "shootergame/binaries/win64/ark-perf.json"
                | "shootergame/binaries/win64/ark-stream.json"
                | "shootergame/binaries/win64/ark-stream-manifest.json"
        ) {
            return StreamCoreDecision::SkipExcluded;
        }

        // 2. IoStore & Pak containers: NEVER copy multi-GiB `.pak` or virtualized `.ucas` files!
        //    Keep ONLY `global.ucas` (4.64 MiB), small `.utoc` TOC indexes, and `.header-blocks.{json,bin}` sidecars.
        if has_dir_prefix(lower, "shootergame/content/paks") {
            if lower == "shootergame/content/paks/global.ucas" {
                return StreamCoreDecision::CopyCore;
            }
            if lower.ends_with(".pak") || lower.ends_with(".ucas") {
                return StreamCoreDecision::StreamOnDemand;
            }
            return StreamCoreDecision::CopyCore;
        }

        // Defense-in-depth: never copy any stray `.pak` or `.ucas` outside Paks either.
        if lower.ends_with(".pak") || lower.ends_with(".ucas") {
            return StreamCoreDecision::StreamOnDemand;
        }

        // 3. Minimal local runtime core (~0.58–0.64 GiB):
        //    `ArkAscended.exe`, Win64 DLLs (EOS/DML/tbbmalloc/Steam), Engine/Plugins (DLSS/FSR/ORT),
        //    Engine core, ShooterGame/Config, and small non-movie config/metadata files.
        StreamCoreDecision::CopyCore
    }

    fn classify_ase(lower: &str) -> StreamCoreDecision {
        // 1. Dead weight & local dev/patcher artifacts (never copied).
        if lower.ends_with(".sm4") || lower.ends_with(".pdb") {
            return StreamCoreDecision::SkipExcluded;
        }
        if lower.starts_with("manifest_") && lower.ends_with(".txt") {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(lower, "shootergame/saved")
            || has_dir_prefix(lower, "shootergame/content/movies")
            || has_dir_prefix(lower, "shootergame/binaries/win64/battleye")
            || has_dir_prefix(lower, "shootergame/binaries/win64/ark-payload")
            || has_dir_prefix(lower, "engine/programs/crashreportclient")
            || has_dir_prefix(lower, "engine/extras")
            || lower.contains("crashreportclient")
        {
            return StreamCoreDecision::SkipExcluded;
        }
        if let Some(leaf) = lower.strip_prefix("shootergame/binaries/win64/") {
            if !leaf.contains('/')
                && (matches!(
                    leaf,
                    "shootergameserver.exe"
                        | "shootergame_be.exe"
                        | "d3d11.dll"
                        | "ark_vk_pipeline.dll"
                        | "ark_renderer_host.dll"
                        | "ark_payload.dll"
                        | "ark_symbols.bin"
                        | "ark-perf.json"
                        | "ark-stream.json"
                        | "ark-stream-manifest.json"
                        | "ark-stream.exe"
                        | "ark-render.log"
                        | "ark-render-diag.jsonl"
                ) || is_versioned_ase_dev_dll(leaf))
            {
                return StreamCoreDecision::SkipExcluded;
            }
        }

        // 2. Streamable game assets (NEVER copied — served on demand by `-arkstream`):
        //    All `.pak`s, `SeekFreeContent/`, `Content/Maps|PrimalEarth|Mods|Localization|Ogg`, `Plugins/`.
        if lower.ends_with(".pak") || lower.ends_with(".ucas") {
            return StreamCoreDecision::StreamOnDemand;
        }
        if has_dir_prefix(lower, "shootergame/seekfreecontent") || has_dir_prefix(lower, "shootergame/plugins") {
            return StreamCoreDecision::StreamOnDemand;
        }
        if has_dir_prefix(lower, "shootergame/content") {
            if lower == "shootergame/content/cookinfo.bin"
                || has_dir_prefix(lower, "shootergame/content/splash")
                || has_dir_prefix(lower, "shootergame/content/shaders")
            {
                return StreamCoreDecision::CopyCore;
            }
            return StreamCoreDecision::StreamOnDemand;
        }

        // 3. Minimal ASE core (~0.37–0.54 GiB):
        //    `ShooterGame/Binaries`, `Engine/`, `ShooterGame/Config/`, `PackageInfo.bin`,
        //    `ShooterGame/AssetRegistry.bin`, `ShooterGame/ShooterGame.uproject`.
        if has_dir_prefix(lower, "shootergame/binaries")
            || has_dir_prefix(lower, "engine")
            || has_dir_prefix(lower, "shootergame/config")
            || matches!(
                lower,
                "packageinfo.bin" | "shootergame/assetregistry.bin" | "shootergame/shootergame.uproject"
            )
        {
            return StreamCoreDecision::CopyCore;
        }

        StreamCoreDecision::SkipExcluded
    }
}
