//! Read a small slice of a local map through the real loopback origin. The
//! route is scripted, not a gameplay trace. No game files are written back.
use ark_stream::origin::{OriginClient, OriginClientConfig, OriginIndex, OriginServerHandle, ORIGIN_BLOCK_SIZE};
use ark_stream::server::NetProfile;
use std::{fs, io::Read, path::PathBuf, sync::Arc, time::Instant};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const BLOCK: usize = ORIGIN_BLOCK_SIZE;
const FILE: &str = "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near.umap";


fn main() -> std::io::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .expect("pass a local map file of at least 8 MiB");
    let mut data = vec![0u8; 128 * BLOCK];
    fs::File::open(path)?.read_exact(&mut data)?;
    let dir = std::env::temp_dir().join(format!("openark-return-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let scratch = Scratch(dir);
    let root = scratch.0.join("origin");
    let file = root.join(FILE);
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(file, &data)?;
    let index = Arc::new(OriginIndex::scan(&root, true)?);
    let mut origin = OriginServerHandle::start(index, "127.0.0.1:0", NetProfile::LAN, 0)?;
    let addr = origin.addr.to_string();
    let connect = || {
        OriginClient::connect(OriginClientConfig {
            server_addr: addr.clone(),
            disk_cache_dir: Some(scratch.0.join("player")),
            max_ram_bytes: 4 * BLOCK,

            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
    };
    let read = |client: &Arc<OriginClient>, stage: &str, first: usize, count: usize, repeats: usize| {
        let mut handle = client.open_read(FILE).unwrap();
        let before = client.metrics();
        let mut buf = vec![0; BLOCK];
        let start = Instant::now();
        for _ in 0..repeats {
            for i in first..first + count {
                assert!(handle.seek((i * BLOCK) as i64));
                assert!(handle.read(&mut buf));
                assert!(
                    buf == data[i * BLOCK..(i + 1) * BLOCK],
                    "byte mismatch in {stage} block {i}"
                );
            }
        }
        let elapsed = start.elapsed();
        let after = client.metrics();
        let bytes = after.wire_bytes_fetched - before.wire_bytes_fetched;
        let disk = client.measure_disk_bytes_on_fs();
        assert!(disk <= data.len() as u64);
        println!(
            "{}",
            serde_json::json!({
                "stage":stage, "ms":elapsed.as_secs_f64()*1000.0, "bytes_in":bytes,
                "bytes_out":count*repeats*BLOCK, "items":count*repeats, "diskBytes":disk,
                "keepDownloads":true, "misses":after.net_misses-before.net_misses,
                "restored":after.l2_restored_blocks, "catalogBytesPerConnection":after.catalog_wire_bytes,
                "lineRateFloorMsAt5Mbps":bytes as f64 * 8.0 / 5000.0
            })
        );
    };
    let client = connect()?;
    read(&client, "First visit", 0, 4, 1);
    read(&client, "Reuse at base", 0, 4, 5);
    read(&client, "Explore", 4, 124, 1);
    assert_eq!(client.metrics().l2_evictions, 0);
    client.shutdown();
    drop(client);
    let restarted = connect()?;
    read(&restarted, "Return after restart", 0, 4, 1);
    read(&restarted, "Revisit explored area", 4, 124, 1);
    assert_eq!(restarted.metrics().wire_bytes_fetched, 0, "saved assets downloaded again");
    restarted.shutdown();
    drop(restarted);
    origin.stop();
    Ok(())
}
