use super::*;
use crate::origin::local_copies::allocated_bytes;
use crate::server::NetProfile;

const BIG: &str = "ShooterGame/Content/PrimalEarth/Big.uasset";
const OTHER: &str = "ShooterGame/Content/PrimalEarth/Other.uasset";
const BLK: usize = ORIGIN_BLOCK_SIZE;

/// Incompressible bytes, so sparse allocation is visible block by block.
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
    tiny: PathBuf,
    srv: OriginServerHandle,
    big: Vec<u8>,
    other: Vec<u8>,
}

fn rig(tag: &str) -> Rig {
    let base = std::env::temp_dir().join(format!("ark-mirror-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dir = base.join("ARK/ShooterGame/Content/PrimalEarth");
    fs::create_dir_all(&dir).unwrap();
    let big = noise(2 * 1024 * 1024 + 4321, 0x1234_5678_9abc_def1);
    let other = noise(1024 * 1024 + 77, 0x0fed_cba9_8765_4321);
    fs::write(dir.join("Big.uasset"), &big).unwrap();
    fs::write(dir.join("Other.uasset"), &other).unwrap();
    let idx = Arc::new(OriginIndex::scan(&base.join("ARK"), true).unwrap());
    let srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 16 * 1024 * 1024).unwrap();
    let tiny = base.join("Tiny");
    fs::create_dir_all(&tiny).unwrap();
    Rig { base, tiny, srv, big, other }
}

fn connect(r: &Rig, mirror: bool) -> Arc<OriginClient> {
    OriginClient::connect(OriginClientConfig {
        server_addr: r.srv.addr.to_string(),
        disk_cache_dir: Some(r.base.join("cache")),
        max_ram_bytes: 4 * 1024 * 1024,
        read_ahead_blocks: 0,
        enable_bg_prefetch: false,
        mirror_root: mirror.then(|| r.tiny.clone()),
        ..Default::default()
    })
    .unwrap()
}

fn read_at(c: &Arc<OriginClient>, path: &str, off: u64, len: usize) -> Vec<u8> {
    let mut fh = c.open_read(path).unwrap();
    assert!(fh.seek(off as i64));
    let mut out = vec![0u8; len];
    assert!(fh.read(&mut out), "read {path} @{off}+{len}");
    out
}

#[test]
fn partial_reads_live_in_a_sparse_part_file_and_full_reads_become_the_real_file() {
    let mut r = rig("partial");
    let c = connect(&r, true);
    let done: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&done);
    c.on_file_local(move |p| seen.lock().unwrap().push(p.to_string()));

    // The game reads block 0-1 and block 16 of Big.
    assert_eq!(read_at(&c, BIG, 0, 70_000), r.big[..70_000]);
    assert_eq!(read_at(&c, BIG, 16 * BLK as u64, BLK), r.big[16 * BLK..17 * BLK]);
    let real = r.tiny.join(BIG);
    let part = with_suffix(&real, PART_SUFFIX);
    let ranges = with_suffix(&real, RANGES_SUFFIX);
    assert!(!real.exists(), "a part-read file never sits at its real path (UE4 would read the holes)");
    assert_eq!(fs::metadata(&part).unwrap().len(), r.big.len() as u64, "part file has the real size");
    if cfg!(windows) {
        assert!(allocated_bytes(&part) <= 4 * BLK as u64, "only the read blocks take space: {}", allocated_bytes(&part));
    }
    assert_eq!(c.measure_disk_bytes_on_fs(), 0, "the packed ring gets nothing");
    let stats = c.mirror_stats().unwrap();
    assert_eq!((stats.blocks_written, stats.files_completed), (3, 0));
    c.shutdown();
    drop(c);
    assert_eq!(load_ranges(&ranges, r.big.len() as u64).unwrap().1, 3, "range map names exactly the read blocks");

    // Next launch: the same reads come from the part file, no download.
    let c = connect(&r, true);
    assert_eq!(read_at(&c, BIG, 0, 70_000), r.big[..70_000]);
    assert_eq!(read_at(&c, BIG, 16 * BLK as u64, BLK), r.big[16 * BLK..17 * BLK]);
    assert_eq!(c.net_misses_count(), 0, "every block the first session read is served from disk");

    // The game reads the rest: only the missing blocks download, then it is the real file.
    let c_done: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&c_done);
    c.on_file_local(move |p| seen.lock().unwrap().push(p.to_string()));
    assert_eq!(read_at(&c, BIG, 0, r.big.len()), r.big);
    assert_eq!(c.net_misses_count(), 30, "33 blocks, 3 already on disk");
    assert_eq!(fs::read(&real).unwrap(), r.big, "complete file at its real path, exact bytes");
    #[cfg(windows)]
    {
        // UE4 opens a package again by name (bulk data) sharing read only: no write handle may
        // be left on it (the Dec 14 rig crash, `Ar != NULL` in BulkData.cpp).
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let ue4 = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&real);
        assert!(ue4.is_ok(), "UE4-style open of a completed file: {ue4:?}");
        assert_eq!(read_at(&c, BIG, 5 * BLK as u64, BLK), r.big[5 * BLK..6 * BLK], "stream reads still work beside it");
    }
    assert!(!part.exists() && !ranges.exists());
    assert_eq!(*c_done.lock().unwrap(), vec![BIG.to_ascii_lowercase()]);
    assert!(done.lock().unwrap().is_empty());
    c.shutdown();
    drop(c);

    // A file completed while a read held its part file (disk-served blocks): renamed on the
    // next call, and UE4 can open it.
    let c = connect(&r, true);
    assert_eq!(read_at(&c, OTHER, 0, 2 * BLK), r.other[..2 * BLK]);
    c.shutdown();
    drop(c);
    let c = connect(&r, true);
    assert_eq!(read_at(&c, OTHER, 0, r.other.len()), r.other, "two blocks from the part file, the rest fetched");
    let _ = read_at(&c, BIG, 0, 1);
    let other_real = r.tiny.join(OTHER);
    assert_eq!(fs::read(&other_real).unwrap(), r.other);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        assert!(OpenOptions::new().read(true).share_mode(1).open(&other_real).is_ok());
    }
    c.shutdown();
    drop(c);

    // A stream handle on a complete file reads it from disk.
    let c = connect(&r, true);
    assert_eq!(read_at(&c, BIG, 0, r.big.len()), r.big);
    assert_eq!(c.net_misses_count(), 0);
    c.shutdown();
    r.srv.stop();
    let _ = fs::remove_dir_all(&r.base);
}

#[test]
fn an_older_clients_packed_cache_moves_into_the_files_and_the_ring_is_deleted() {
    let mut r = rig("move");
    let c = connect(&r, false);
    assert_eq!(read_at(&c, BIG, 0, r.big.len()), r.big);
    assert_eq!(read_at(&c, OTHER, 0, 3 * BLK), r.other[..3 * BLK]);
    c.shutdown();
    drop(c);
    assert!(r.base.join("cache").join(L2_RING_FILE_NAME).exists());
    // The old unpacker already wrote Big in full (Jon's duplicate).
    let real_big = r.tiny.join(BIG);
    fs::create_dir_all(real_big.parent().unwrap()).unwrap();
    fs::write(&real_big, &r.big).unwrap();

    let c = connect(&r, true);
    let s = c.move_cache_into_mirror();
    assert_eq!((s.files, s.blocks, s.duplicate_blocks), (1, 3, 33), "{s:?}");
    assert!(!r.base.join("cache").join(L2_RING_FILE_NAME).exists(), "ring deleted");
    assert!(!r.base.join("cache").join(L2_INDEX_FILE_NAME).exists());
    assert_eq!(read_at(&c, OTHER, 0, 3 * BLK), r.other[..3 * BLK]);
    assert_eq!(c.net_misses_count(), 0, "moved blocks serve from the part file");
    c.shutdown();
    drop(c);

    let c = connect(&r, true);
    assert_eq!(c.move_cache_into_mirror(), MoveStats::default(), "nothing left to move");
    assert_eq!(read_at(&c, OTHER, 0, 3 * BLK), r.other[..3 * BLK]);
    assert_eq!(c.net_misses_count(), 0);
    c.shutdown();
    r.srv.stop();
    let _ = fs::remove_dir_all(&r.base);
}
