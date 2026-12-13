//! Live, read-only proof of the no-login path (repeats the 2026-12-12 Bun prototype):
//! local depot key + cached manifest -> public CDN -> first/middle/last chunk of a file
//! -> decrypt + verify -> byte-compare with the local install. Never prints key bytes.
//!
//!   cargo run -p steam-content --example prove_local --profile fast [-- <depot-relative path>]

use std::io::{Read, Seek, SeekFrom};
use std::time::Instant;

use steam_content::{ASE_APP_ID, ASE_DEPOT_ID, Cdn, Manifest, SteamRoot};

const DEFAULT_FILE: &str = "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rel = std::env::args().nth(1).unwrap_or_else(|| DEFAULT_FILE.to_string());
    let t = Instant::now();
    let steam = SteamRoot::discover()?;
    let key = steam.depot_key(ASE_DEPOT_ID)?;
    let gid = steam.installed_manifest_gid(ASE_APP_ID, ASE_DEPOT_ID)?;
    let manifest = Manifest::parse(&steam.cached_manifest(ASE_DEPOT_ID, gid)?, Some(&key))?;
    println!(
        "steam {} | key + manifest {} ms: gid {gid}, {} files, {} chunks (no login)",
        steam.path().display(),
        t.elapsed().as_millis(),
        manifest.files.len(),
        manifest.chunk_count()
    );
    let state = steam.app_state(ASE_APP_ID)?;
    println!(
        "app state: flags {}, build {}, install {}",
        state.state_flags,
        state.build_id,
        state.install_dir.display()
    );

    let file = manifest
        .file(&rel)
        .ok_or_else(|| format!("{rel} not in depot {ASE_DEPOT_ID}"))?;
    let local_path = state.install_dir.join(&file.name);
    let mut local = std::fs::File::open(&local_path)?;
    let local_size = local.metadata()?.len();
    if local_size != file.size {
        println!(
            "WARN local size {local_size} != manifest size {} (different build?)",
            file.size
        );
    }

    let t = Instant::now();
    let cdn = Cdn::discover()?;
    println!("CDN list {} ms: {} hosts", t.elapsed().as_millis(), cdn.hosts().len());

    let c = &file.chunks;
    let mut picks = vec![&c[0], &c[c.len() / 2], &c[c.len() - 1]];
    picks.dedup_by_key(|x| x.offset);
    let mut pass = 0;
    for (i, chunk) in picks.iter().enumerate() {
        let t = Instant::now();
        let enc = cdn.fetch_chunk(ASE_DEPOT_ID, chunk)?;
        let fetch_ms = t.elapsed().as_millis();
        let t = Instant::now();
        let plain = steam_content::decrypt_chunk(&enc, &key, chunk)?;
        let verify_ms = t.elapsed().as_millis();
        let mut want = vec![0u8; plain.len()];
        local.seek(SeekFrom::Start(chunk.offset))?;
        local.read_exact(&mut want)?;
        let same = plain == want;
        pass += same as usize;
        println!(
            "chunk {}/{} @{} {}->{} B: fetch {fetch_ms} ms, decrypt+verify {verify_ms} ms, {}",
            i + 1,
            picks.len(),
            chunk.offset,
            enc.len(),
            plain.len(),
            if same { "MATCHES local" } else { "DIFFERS from local" }
        );
    }

    let t = Instant::now();
    let span = cdn.read_range(ASE_DEPOT_ID, &key, file, c[0].end() - 100, 200)?;
    let mut want = vec![0u8; span.len()];
    local.seek(SeekFrom::Start(c[0].end() - 100))?;
    local.read_exact(&mut want)?;
    println!(
        "read_range across chunk 0/1 boundary: {} B in {} ms, {}",
        span.len(),
        t.elapsed().as_millis(),
        if span == want { "MATCHES" } else { "DIFFERS" }
    );

    // Whole-file download (installer core path) into a temp folder, compared with the install.
    let dest = std::env::temp_dir()
        .join("steam-content-prove")
        .join(file.name.rsplit('/').next().unwrap_or("file"));
    let t = Instant::now();
    let n = cdn.download_file(ASE_DEPOT_ID, &key, file, &dest, 8)?;
    let same_file = std::fs::read(&dest)? == std::fs::read(&local_path)?;
    println!(
        "download_file {n} B ({} chunks, 8 threads) in {} ms: {}",
        c.len(),
        t.elapsed().as_millis(),
        if same_file { "MATCHES local" } else { "DIFFERS" }
    );
    let _ = std::fs::remove_dir_all(dest.parent().unwrap_or(&dest));

    println!("{pass}/{} chunks byte-identical to {rel}", picks.len());
    if pass != picks.len() || span != want || !same_file {
        std::process::exit(1);
    }
    Ok(())
}
