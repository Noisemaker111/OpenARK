//! Hot-swap cost of each stream step against Jon's real Tiny folder, read-only.
//!
//! `cargo test --profile fast -p ark-stream --lib swap_timing -- --ignored --nocapture`
//! (from `ark-render/`). Reads the Tiny manifests, the Steam key file and the L2 index; writes
//! only under the temp dir. Set `ARK_TINY_ROOT` for a Tiny folder elsewhere.

use super::*;
use crate::steam_origin::{load_depots, ChunkFetcher, SteamOrigin, DEFAULT_MEMO_CHUNKS};
use ark_contracts::stream_origin::{SteamDepotOrigin, STEAM_MANIFEST_DIR};
use steam_content::{Cdn, Chunk, SteamRoot};

const DEFAULT_TINY_ROOT: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK (Stream)";

struct NoFetch;
impl ChunkFetcher for NoFetch {
    fn fetch_plain(&self, _: u32, _: &Chunk) -> Result<Vec<u8>, String> {
        Err("timing test never fetches".into())
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
#[ignore = "reads Jon's real Tiny folder; run by hand"]
fn swap_step_costs_on_real_tiny() {
    let root = PathBuf::from(std::env::var("ARK_TINY_ROOT").unwrap_or_else(|_| DEFAULT_TINY_ROOT.into()));
    let win64 = root.join("ShooterGame").join("Binaries").join("Win64");
    let cfg: serde_json::Value = serde_json::from_slice(&fs::read(win64.join("ark-stream.json")).unwrap()).unwrap();
    let origin = SteamDepotOrigin::parse(cfg["origin_url"].as_str().unwrap()).unwrap();
    let cache_dir = win64.join("ark-stream-cache");

    let t = Instant::now();
    let steam = SteamRoot::discover().unwrap();
    println!("SteamRoot::discover            {:8.1} ms", ms(t));

    let t = Instant::now();
    let (depots, keys) =
        load_depots(&root.join(STEAM_MANIFEST_DIR), origin, &|d| steam.depot_key(d).map_err(|e| e.to_string())).unwrap();
    println!("load_depots ({} depots)          {:8.1} ms", depots.len(), ms(t));
    drop(keys);

    let t = Instant::now();
    let cdn = Cdn::discover().unwrap();
    println!("Cdn::discover ({} hosts)       {:8.1} ms", cdn.hosts().len(), ms(t));

    let t = Instant::now();
    let src = SteamOrigin::from_depots(depots, Box::new(NoFetch), DEFAULT_MEMO_CHUNKS);
    println!("SteamOrigin::from_depots       {:8.1} ms", ms(t));
    let src: Arc<dyn OriginSource> = Arc::new(src);

    let t = Instant::now();
    let files = src.files();
    println!("source.files() clone ({} files) {:8.1} ms", files.len(), ms(t));
    drop(files);

    let t = Instant::now();
    let client = OriginClient::connect(OriginClientConfig {
        enable_bg_prefetch: false,
        source: Some(Arc::clone(&src)),
        ..Default::default()
    })
    .unwrap();
    println!("OriginClient::connect, no L2   {:8.1} ms (files() + catalog maps)", ms(t));
    let t = Instant::now();
    drop(client);
    println!("drop OriginClient              {:8.1} ms", ms(t));

    let idx = cache_dir.join(L2_INDEX_FILE_NAME);
    let bin = cache_dir.join(L2_RING_FILE_NAME);
    let t = Instant::now();
    let loaded = try_load_ring_index(&idx, &bin, KEEP_DOWNLOADS_BYTES, src.fingerprint());
    let restore_ms = ms(t);
    let Some(loaded) = loaded else {
        println!("L2 restore: index did not load (fingerprint or format) in {restore_ms:.1} ms");
        return;
    };
    println!("L2 restore ({} blocks)      {:8.1} ms", loaded.disk.len(), restore_ms);

    // flush_index into a temp dir (never the Tiny cache).
    let tmp = std::env::temp_dir().join(format!("ark-swap-timing-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let ring = File::create(tmp.join(L2_RING_FILE_NAME)).unwrap();
    let mut cache = BlockLruCache::new(None, 64 << 20, KEEP_DOWNLOADS_BYTES).unwrap();
    cache.disk = loaded.disk;
    cache.ring_order = loaded.ring_order;
    cache.disk_bytes = loaded.disk_bytes;
    cache.disk_dir = Some(tmp.clone());
    cache.ring_file = Some(Arc::new(ring));
    let t = Instant::now();
    cache.flush_index().unwrap();
    println!("flush_index (temp dir)         {:8.1} ms", ms(t));
    let t = Instant::now();
    drop(cache);
    println!("drop restored L2 maps          {:8.1} ms", ms(t));
    let _ = fs::remove_dir_all(&tmp);
}
