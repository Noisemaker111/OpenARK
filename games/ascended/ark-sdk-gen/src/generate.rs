// generate.rs — `run_generation` entry point: load SDK JSON + `.asaindex`,
// resolve CVars/fingerprint, emit (or `--check`) the generated crate files.

use std::fs;
use std::path::Path;

use crate::allowlist::Allowlist;
use crate::asaindex::AsaIndexReader;
use crate::codegen::{
    generate_sdk_allowlist, generate_sdk_for_target, BuildFingerprint, GeneratedFiles, DEFAULT_CLIENT_CVARS,
    DEFAULT_SERVER_CVARS,
};
use crate::pak::ShippedIniGroundTruth;
use crate::sdk_json::SdkDb;
use crate::{GenConfig, GenTarget};

pub fn run_generation(cfg: &GenConfig) -> Result<GeneratedFiles, String> {
    let db = if cfg.bootstrap_stub && !cfg.sdk_path.exists() {
        SdkDb::empty(cfg.target.as_str(), "5.8.3")
    } else {
        SdkDb::load(&cfg.sdk_path).map_err(|e| {
            if cfg.target == GenTarget::Client && !cfg.sdk_path.exists() {
                format!(
                    "{e}\n  Hint: dump client reflection once with `ASA_DUMP_SDK=1` (via `asa_sdk_dump::dump_if_requested(CLIENT_98_15_CONFIG)`), then re-run `ark-sdk-gen --target client` (or pass `--bootstrap-stub` for CVars-only bootstrap)."
                )
            } else {
                e
            }
        })?
    };

    let client_ini = cfg
        .client_pak_path
        .as_deref()
        .or(cfg.server_pak_path.as_deref())
        .and_then(|p| ShippedIniGroundTruth::load_from_pak(p).ok())
        .unwrap_or_default();

    let server_ini = cfg
        .server_pak_path
        .as_deref()
        .or(cfg.client_pak_path.as_deref())
        .and_then(|p| ShippedIniGroundTruth::load_from_pak(p).ok())
        .unwrap_or_default();

    let (client_cvars, client_ts, client_size) = match &cfg.client_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(DEFAULT_CLIENT_CVARS, cfg.client_exe_path.as_deref(), &client_ini);
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (
            Vec::new(),
            if cfg.target == GenTarget::Client {
                db.exe_timestamp
            } else {
                0
            },
            if cfg.target == GenTarget::Client {
                db.exe_size
            } else {
                0
            },
        ),
    };

    let (server_cvars, server_ts, server_size) = match &cfg.server_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(DEFAULT_SERVER_CVARS, cfg.server_exe_path.as_deref(), &server_ini);
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (
            Vec::new(),
            if cfg.target == GenTarget::Server {
                db.exe_timestamp
            } else {
                0
            },
            if cfg.target == GenTarget::Server {
                db.exe_size
            } else {
                0
            },
        ),
    };

    let fp = BuildFingerprint {
        ue_version: db.ue_version.clone(),
        server_exe_timestamp: if server_ts != 0 {
            server_ts
        } else if cfg.target == GenTarget::Server {
            db.exe_timestamp
        } else {
            0
        },
        server_exe_size: if server_size != 0 {
            server_size
        } else if cfg.target == GenTarget::Server {
            db.exe_size
        } else {
            0
        },
        client_exe_timestamp: if client_ts != 0 {
            client_ts
        } else if cfg.target == GenTarget::Client {
            db.exe_timestamp
        } else {
            0
        },
        client_exe_size: if client_size != 0 {
            client_size
        } else if cfg.target == GenTarget::Client {
            db.exe_size
        } else {
            0
        },
        sdk_class_count: db.stats.classes,
        sdk_struct_count: db.stats.structs,
        sdk_prop_count: db.stats.fields,
        sdk_ufunc_count: db.stats.ufuncs,
    };

    let files = if cfg.allowlist && !cfg.all_classes {
        generate_sdk_allowlist(
            &db,
            Allowlist::for_target(cfg.target.as_str()),
            &client_cvars,
            &server_cvars,
            &fp,
            cfg.target.as_str(),
        )?
    } else {
        generate_sdk_for_target(
            &db,
            &cfg.classes,
            cfg.all_classes,
            &client_cvars,
            &server_cvars,
            &fp,
            cfg.target.as_str(),
        )?
    };

    if cfg.check_only {
        verify_generated_dir(&cfg.out_dir, &files)?;
    } else {
        write_generated_dir(&cfg.out_dir, &files)?;
    }
    Ok(files)
}

pub fn write_generated_dir(out_dir: &Path, files: &GeneratedFiles) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("create_dir_all {}: {e}", out_dir.display()))?;
    for (name, content) in [
        ("mod.rs", &files.mod_rs),
        ("classes.rs", &files.classes_rs),
        ("ufuncs.rs", &files.ufuncs_rs),
        ("cvars.rs", &files.cvars_rs),
    ] {
        let p = out_dir.join(name);
        fs::write(&p, content.as_bytes()).map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    Ok(())
}

pub fn verify_generated_dir(out_dir: &Path, files: &GeneratedFiles) -> Result<(), String> {
    for (name, expected) in [
        ("mod.rs", &files.mod_rs),
        ("classes.rs", &files.classes_rs),
        ("ufuncs.rs", &files.ufuncs_rs),
        ("cvars.rs", &files.cvars_rs),
    ] {
        let p = out_dir.join(name);
        let actual =
            fs::read_to_string(&p).map_err(|e| format!("missing/unreadable generated file {}: {e}", p.display()))?;
        if actual != *expected {
            return Err(format!(
                "generated SDK drift detected in {} (run `cargo run --release -p ark-sdk-gen`)",
                p.display()
            ));
        }
    }
    Ok(())
}
