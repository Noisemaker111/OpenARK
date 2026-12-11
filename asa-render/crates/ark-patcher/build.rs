// build.rs — Stamps release version (`OPENARK_VERSION`), bakes the ASE Ed25519 verifying key,
// and optionally compresses & embeds every payload from `OPENARK_EMBED_PAYLOAD_DIR` with SHA-256 digests.

use flate2::Compression;
use flate2::write::DeflateEncoder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const FORBIDDEN_EXTENSIONS: &[&str] = &[
    "pak",
    "ucas",
    "utoc",
    "uasset",
    "umap",
    "uexp",
    "ubulk",
    "ark",
    "arkprofile",
    "arktribe",
    "pdb",
    "bk2",
    "mp4",
];

const FORBIDDEN_FILENAMES: &[&str] = &[
    "arkascended.exe",
    "arkascendedserver.exe",
    "arkascended_be.exe",
    "shootergame.exe",
    "shootergameserver.exe",
    "steam_api64.dll",
    "eossdk-win64-shipping.dll",
    "nvngx_dlss.dll",
    "tbbmalloc.dll",
];

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn validate_semver(ver: &str) {
    let core = ver.split('-').next().unwrap_or(ver);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| !p.is_empty() && p.parse::<u64>().is_ok()) {
        panic!("OPENARK_VERSION must be valid semver X.Y.Z (got '{ver}')");
    }
}

fn walk_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, PathBuf>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed reading {}: {e}", dir.display()));
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_dir() {
            walk_files(root, &p, out);
        } else if p.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let base = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if base == "sha256sums.txt" || base == "readme.txt" {
                continue;
            }
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                let low = ext.to_ascii_lowercase();
                if FORBIDDEN_EXTENSIONS.contains(&low.as_str()) {
                    panic!("Refusing to embed forbidden game asset extension '.{low}': {rel}");
                }
            }
            if FORBIDDEN_FILENAMES.contains(&base.as_str()) {
                panic!("Refusing to embed forbidden copyrighted game binary '{base}': {rel}");
            }
            out.insert(rel, p);
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=OPENARK_VERSION");
    println!("cargo:rerun-if-env-changed=OPENARK_EMBED_PAYLOAD_DIR");

    let raw_ver = env::var("OPENARK_VERSION")
        .ok()
        .map(|s| s.trim().trim_start_matches('v').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap());
    validate_semver(&raw_ver);
    println!("cargo:rustc-env=OPENARK_STAMPED_VERSION={raw_ver}");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let pubkey_path = manifest_dir
        .join("..")
        .join("..")
        .join("..")
        .join("ark-render")
        .join("crates")
        .join("ark-loader")
        .join("signing-pubkey.txt");
    println!("cargo:rerun-if-changed={}", pubkey_path.display());
    let pubkey_hex = fs::read_to_string(&pubkey_path)
        .unwrap_or_else(|e| panic!("failed reading {}: {e}", pubkey_path.display()))
        .trim()
        .to_ascii_lowercase();
    if pubkey_hex.len() != 64 || !pubkey_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        panic!("invalid Ed25519 pubkey hex in {}: '{pubkey_hex}'", pubkey_path.display());
    }
    println!("cargo:rustc-env=OPENARK_ASE_SIGNING_PUBKEY={pubkey_hex}");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let embed_rs = out_dir.join("embedded_payloads.rs");
    let embed_dir_env = env::var("OPENARK_EMBED_PAYLOAD_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(embed_dir_str) = embed_dir_env else {
        fs::write(
            &embed_rs,
            "pub const EMBEDDED_PAYLOADS: &[EmbeddedPayload] = &[];\n",
        )
        .unwrap();
        return;
    };

    let embed_dir = PathBuf::from(&embed_dir_str);
    if !embed_dir.is_dir() {
        panic!(
            "OPENARK_EMBED_PAYLOAD_DIR does not exist or is not a directory: {}",
            embed_dir.display()
        );
    }
    println!("cargo:rerun-if-changed={}", embed_dir.display());

    let mut files = BTreeMap::new();
    walk_files(&embed_dir, &embed_dir, &mut files);
    if files.is_empty() {
        panic!(
            "OPENARK_EMBED_PAYLOAD_DIR '{}' contains no payload files to embed",
            embed_dir.display()
        );
    }

    let blobs_dir = out_dir.join("embedded_blobs");
    let _ = fs::remove_dir_all(&blobs_dir);
    fs::create_dir_all(&blobs_dir).unwrap();

    let mut generated = String::from("pub const EMBEDDED_PAYLOADS: &[EmbeddedPayload] = &[\n");
    for (idx, (rel, src_path)) in files.iter().enumerate() {
        println!("cargo:rerun-if-changed={}", src_path.display());
        let raw = fs::read(src_path)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", src_path.display()));
        let digest = sha256_hex(&raw);
        let raw_len = raw.len() as u64;

        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&raw).unwrap();
        let deflated = enc.finish().unwrap();

        let blob_name = format!("blob_{idx:03}.deflate");
        fs::write(blobs_dir.join(&blob_name), &deflated).unwrap();

        generated.push_str(&format!(
            "    EmbeddedPayload {{\n        rel_path: {rel:?},\n        sha256: {digest:?},\n        raw_len: {raw_len},\n        deflated: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded_blobs/{blob_name}\")),\n    }},\n"
        ));
    }
    generated.push_str("];\n");
    fs::write(&embed_rs, generated).unwrap();
}
