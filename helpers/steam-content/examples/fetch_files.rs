//! Download individual ASE files from Steam's CDN with the locally cached depot key.
//! Used to get the dev-only `ShooterGame.pdb` / `ShooterGame.exe` (ark-render's build.rs and
//! the symbol tools read them) on a PC that only has Tiny or no ARK install at all.
//!
//! cargo run -p steam-content --example fetch_files -- <manifest> <dest root> <rel path>...
//! The manifest is any `346111_<gid>.manifest` (Steam's depotcache or a Tiny folder copy).
use std::path::PathBuf;
use steam_content::{Cdn, Manifest, SteamRoot, ASE_DEPOT_ID};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(manifest), Some(dest)) = (args.next(), args.next()) else {
        eprintln!("usage: fetch_files <manifest> <dest root> <rel path>...");
        std::process::exit(2);
    };
    let rels: Vec<String> = args.collect();
    let key = SteamRoot::discover()?.depot_key(ASE_DEPOT_ID)?;
    let bytes = std::fs::read(&manifest)?;
    let m = Manifest::parse(&bytes, Some(&key))?;
    let cdn = Cdn::discover()?;
    for rel in rels {
        let file = m.file(&rel).ok_or_else(|| format!("{rel} is not in depot {ASE_DEPOT_ID}"))?;
        let out = PathBuf::from(&dest).join(&rel);
        let t = std::time::Instant::now();
        let threads = std::env::var("THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
        let n = cdn.download_file(ASE_DEPOT_ID, &key, file, &out, threads)?;
        println!("{rel}: {n} B in {:.1} s -> {}", t.elapsed().as_secs_f64(), out.display());
    }
    Ok(())
}
