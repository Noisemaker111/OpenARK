use super::*;
use crate::server::NetProfile;

const BIG: &str = "ShooterGame/Content/PrimalEarth/Big.uasset";
const OTHER: &str = "ShooterGame/Content/PrimalEarth/Other.uasset";

/// Incompressible bytes, so each 64 KiB block stays ~64 KiB in the cache file and a released
/// file leaves holes NTFS can free.
fn noise(len: usize, mut rng: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng & 0xff) as u8
        })
        .collect()
}

struct Rig {
    base: PathBuf,
    srv: OriginServerHandle,
    big: Vec<u8>,
    other: Vec<u8>,
}

fn rig(tag: &str) -> Rig {
    let base = std::env::temp_dir().join(format!("ark-local-copies-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dir = base.join("ARK/ShooterGame/Content/PrimalEarth");
    fs::create_dir_all(&dir).unwrap();
    let big = noise(2 * 1024 * 1024 + 4321, 0x1234_5678_9abc_def1);
    let other = noise(1024 * 1024 + 77, 0x0fed_cba9_8765_4321);
    fs::write(dir.join("Big.uasset"), &big).unwrap();
    fs::write(dir.join("Other.uasset"), &other).unwrap();
    let idx = Arc::new(OriginIndex::scan(&base.join("ARK"), true).unwrap());
    let srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 16 * 1024 * 1024).unwrap();
    Rig { base, srv, big, other }
}

fn connect(r: &Rig) -> Arc<OriginClient> {
    OriginClient::connect(OriginClientConfig {
        server_addr: r.srv.addr.to_string(),
        disk_cache_dir: Some(r.base.join("cache")),
        max_ram_bytes: 4 * 1024 * 1024,
        read_ahead_blocks: 0,
        enable_bg_prefetch: false,
        ..Default::default()
    })
    .unwrap()
}

fn read_all(fh: &mut OriginFileHandle) -> Option<Vec<u8>> {
    let mut out = vec![0u8; fh.size() as usize];
    fh.read(&mut out).then_some(out)
}

fn ring_bytes(r: &Rig) -> u64 {
    allocated_bytes(&r.base.join("cache").join(L2_RING_FILE_NAME))
}

#[test]
fn unpack_needs_a_full_read_downloads_nothing_and_frees_the_cached_copy() {
    let mut r = rig("unpack");
    let c = connect(&r);
    let done: Arc<Mutex<Vec<u32>>> = Arc::default();
    let seen = Arc::clone(&done);
    c.on_file_complete(move |fid| seen.lock().unwrap().push(fid));
    let big = c.file_id(BIG).unwrap();

    // A part read: the hook stays quiet and the cache-only handle cannot assemble the file.
    let mut part = c.open_read(BIG).unwrap();
    assert!(part.read(&mut [0u8; 70_000]));
    drop(part);
    assert!(done.lock().unwrap().is_empty(), "a part-read file is never queued for unpacking");
    assert!(!c.is_fully_cached(big));
    let net = c.net_misses_count();
    assert_eq!(read_all(&mut c.open_read_cached(BIG).unwrap()), None, "cache-only read fails on a missing block");
    assert_eq!(c.net_misses_count(), net, "the unpacker's handle downloads nothing");

    // The game reads the rest: last close of a fully cached file fires the hook once.
    let mut game = c.open_read(BIG).unwrap();
    assert_eq!(read_all(&mut game).as_deref(), Some(&r.big[..]));
    drop(game);
    assert_eq!(*done.lock().unwrap(), vec![big]);
    let net = c.net_misses_count();
    assert_eq!(read_all(&mut c.open_read_cached(BIG).unwrap()).as_deref(), Some(&r.big[..]));
    assert_eq!(c.net_misses_count(), net, "assembly comes from the cache alone");

    // Released while the game still holds a handle: waits for the last close.
    let still_open = c.open_read(BIG).unwrap();
    assert_eq!(c.release_local_file(big), 0);
    assert!(c.is_fully_cached(big));
    drop(still_open);
    assert!(!c.is_fully_cached(big), "the last close drops the blocks");
    assert_eq!(done.lock().unwrap().len(), 1, "a released file is not queued again");

    let before = ring_bytes(&r);
    c.flush_cache_index().unwrap();
    let after = ring_bytes(&r);
    c.shutdown();
    drop(c);
    // The flush punches right away; a range the OS still held (a scanner mapping the fresh
    // write) comes back at the next launch's gap pass, so measure after one.
    let s = connect(&r).dedupe_local_copies(&r.base.join("no-mirror"));
    if cfg!(windows) {
        assert!(before >= r.big.len() as u64 && after <= before, "{before} -> {after}");
        assert!(s.allocated_after <= 128 * 1024, "launch leaves at most the partial edge units: {s:?}");
    }
    r.srv.stop();
    let _ = fs::remove_dir_all(&r.base);
}

#[test]
fn launch_cleanup_drops_blocks_of_unpacked_files_and_keeps_the_rest_warm() {
    let mut r = rig("launch");
    let c = connect(&r);
    for p in [BIG, OTHER] {
        read_all(&mut c.open_read(p).unwrap()).unwrap();
    }
    c.shutdown();
    drop(c);

    // An older client unpacked Big but kept its blocks (Jon's 65 GiB Tiny folder).
    let mirror = r.base.join("Tiny");
    let dest = mirror.join(BIG);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, &r.big).unwrap();
    // A wrong-size file is not a finished unpack and keeps its blocks.
    let other_dest = mirror.join(OTHER);
    fs::write(&other_dest, b"torn").unwrap();

    let c = connect(&r);
    let s = c.dedupe_local_copies(&mirror);
    assert_eq!((s.files, s.blocks), (1, 33), "{s:?}");
    if cfg!(windows) {
        assert!(s.allocated_before - s.allocated_after >= 2 * 1024 * 1024 - 128 * 1024, "{s:?}");
        assert!(s.allocated_after >= r.other.len() as u64, "{s:?}");
    }
    let net = c.net_misses_count();
    assert_eq!(read_all(&mut c.open_read(OTHER).unwrap()).as_deref(), Some(&r.other[..]));
    assert_eq!(c.net_misses_count(), net, "the file that is not unpacked stays warm");
    c.shutdown();
    drop(c);

    // The persisted index matches what is left; a second launch has nothing to drop.
    let c = connect(&r);
    assert_eq!(c.metrics().l2_restored_blocks, 17);
    assert_eq!(c.dedupe_local_copies(&mirror).files, 0);
    assert_eq!(read_all(&mut c.open_read(OTHER).unwrap()).as_deref(), Some(&r.other[..]));
    c.shutdown();
    r.srv.stop();
    let _ = fs::remove_dir_all(&r.base);
}
