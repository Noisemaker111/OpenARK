//! Deterministic single-flight tests: a gated fake HTTP transport holds the
//! leader inside its range GET while followers pile up, so "no second origin
//! fetch" is asserted at the moment overlap is proven — never by timing luck.

use super::flights::FlightRegistry;
use super::*;
use crate::http_origin::{HttpOriginUrl, HttpRangeResponse};
use std::sync::Barrier;

const PATH: &str = "ShooterGame/Content/PrimalEarth/Flight.uasset";
const BLOCK: u64 = ORIGIN_BLOCK_SIZE as u64;

fn flight_payload() -> Vec<u8> {
    (0..5 * ORIGIN_BLOCK_SIZE)
        .map(|i| ((i.wrapping_mul(13) ^ (i >> 4)) & 0xff) as u8)
        .collect()
}

#[derive(Default)]
struct GateState {
    open: bool,
    fail_next: bool,
    entered: usize,
    ranges: Vec<(u64, u64)>,
    bytes_delivered: u64,
}

struct GateInner {
    payload: Vec<u8>,
    catalog_body: Vec<u8>,
    state: Mutex<GateState>,
    cvar: Condvar,
}

#[derive(Clone)]
struct GatedTransport {
    inner: Arc<GateInner>,
}

impl GatedTransport {
    fn new(payload: Vec<u8>) -> Self {
        let meta = OriginFileMeta {
            file_id: 0,
            rel_path: PATH.to_string(),
            lower_path: PATH.to_ascii_lowercase(),
            size: payload.len() as u64,
            mtime_ticks: 133_000_000_000_000_000,
            world_xy: None,
        };
        let catalog_body = zstd_compress_bytes(&encode_file_table(&[meta]).unwrap(), DEFAULT_ZSTD_LEVEL).unwrap();
        Self {
            inner: Arc::new(GateInner {
                payload,
                catalog_body,
                state: Mutex::new(GateState::default()),
                cvar: Condvar::new(),
            }),
        }
    }

    fn connect_client(&self, enable_bg_prefetch: bool) -> Arc<OriginClient> {
        let dyn_t: Arc<dyn HttpRangeTransport> = Arc::new(self.clone());
        OriginClient::connect(OriginClientConfig {
            server_addr: "http://127.0.0.1:9".to_string(),
            disk_cache_dir: None,
            max_ram_bytes: 8 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 0,
            enable_bg_prefetch,
            http_transport: Some(dyn_t),
            ..Default::default()
        })
        .unwrap()
    }

    fn wait_entered(&self, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut state = self.inner.state.lock().unwrap();
        while state.entered < n {
            assert!(
                Instant::now() < deadline,
                "only {} range fetches entered, want {n}",
                state.entered
            );
            state = self
                .inner
                .cvar
                .wait_timeout(state, Duration::from_millis(50))
                .unwrap()
                .0;
        }
    }

    fn open_gate(&self, fail_first: bool) {
        let mut state = self.inner.state.lock().unwrap();
        state.open = true;
        state.fail_next = fail_first;
        self.inner.cvar.notify_all();
    }

    fn ranges(&self) -> Vec<(u64, u64)> {
        self.inner.state.lock().unwrap().ranges.clone()
    }

    fn entered(&self) -> usize {
        self.inner.state.lock().unwrap().entered
    }

    fn bytes_delivered(&self) -> u64 {
        self.inner.state.lock().unwrap().bytes_delivered
    }
}

impl HttpRangeTransport for GatedTransport {
    fn get(&self, _url: &HttpOriginUrl, req_path: &str, range: Option<(u64, u64)>) -> io::Result<HttpRangeResponse> {
        let resp = |status, body| HttpRangeResponse {
            status,
            body,
            content_range: None,
            codec_header: None,
            texwire_header: None,
            is_chunk_envelope: false,
        };
        if req_path.contains("catalog.bin.zst") {
            return Ok(resp(200, self.inner.catalog_body.clone()));
        }
        if req_path.contains("healthz") {
            return Ok(resp(200, b"{}".to_vec()));
        }
        let (start, end) = range.expect("flight range GET");
        let fail = {
            let mut state = self.inner.state.lock().unwrap();
            state.entered += 1;
            state.ranges.push((start, end));
            self.inner.cvar.notify_all();
            while !state.open {
                state = self.inner.cvar.wait(state).unwrap();
            }
            let fail = state.fail_next;
            state.fail_next = false;
            if !fail {
                state.bytes_delivered += end - start + 1;
            }
            fail
        };
        if fail {
            return Err(io::Error::new(io::ErrorKind::Other, "gated transport injected failure"));
        }
        Ok(resp(206, self.inner.payload[start as usize..=end as usize].to_vec()))
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::yield_now();
    }
}

fn spawn_read(client: &Arc<OriginClient>, offset: u64, len: usize) -> thread::JoinHandle<(bool, Vec<u8>)> {
    let client = Arc::clone(client);
    thread::spawn(move || {
        let mut fh = client.open_read(PATH).expect("virtual file must exist");
        assert!(fh.seek(offset as i64));
        let mut buf = vec![0u8; len];
        let ok = fh.read(&mut buf);
        (ok, buf)
    })
}

#[test]
fn duplicate_demand_reads_share_one_origin_fetch() {
    let payload = flight_payload();
    let transport = GatedTransport::new(payload.clone());
    let client = transport.connect_client(false);

    let a = spawn_read(&client, 0, BLOCK as usize);
    transport.wait_entered(1);
    let b = spawn_read(&client, 0, BLOCK as usize);
    wait_until("second reader waiting on the flight", || {
        client.flights.waiter_count(block_key(0, 0)) >= 1
    });
    assert_eq!(transport.entered(), 1, "follower must not pay a second fetch");
    assert_eq!(transport.ranges(), vec![(0, BLOCK - 1)]);

    transport.open_gate(false);
    for handle in [a, b] {
        let (ok, buf) = handle.join().unwrap();
        assert!(ok);
        assert_eq!(buf, payload[..BLOCK as usize]);
    }
    assert_eq!(transport.entered(), 1);
    assert_eq!(transport.bytes_delivered(), BLOCK);
    assert_eq!(client.metrics().http_range_requests, 1);
    assert_eq!(client.flights.inflight_len(), 0, "claim must be freed");
    client.shutdown();
}

#[test]
fn partially_overlapping_demand_reads_fetch_disjoint_blocks_only() {
    let payload = flight_payload();
    let transport = GatedTransport::new(payload.clone());
    let client = transport.connect_client(false);

    // A reads blocks 0-1 (one coalesced range), B reads blocks 1-2: block 1
    // is shared, block 2 is B's alone. B must fetch only block 2 up front.
    let a = spawn_read(&client, 0, (2 * BLOCK) as usize);
    transport.wait_entered(1);
    let b = spawn_read(&client, BLOCK, (2 * BLOCK) as usize);
    transport.wait_entered(2);
    assert_eq!(
        transport.ranges(),
        vec![(0, 2 * BLOCK - 1), (2 * BLOCK, 3 * BLOCK - 1)],
        "block 1 must be fetched once, block 2 by B alone"
    );

    transport.open_gate(false);
    let (ok_a, buf_a) = a.join().unwrap();
    let (ok_b, buf_b) = b.join().unwrap();
    assert!(ok_a && ok_b);
    assert_eq!(buf_a, payload[..2 * BLOCK as usize]);
    assert_eq!(buf_b, payload[BLOCK as usize..3 * BLOCK as usize]);
    assert_eq!(transport.bytes_delivered(), 3 * BLOCK, "3 blocks over the wire, not 4");
    assert_eq!(client.flights.inflight_len(), 0);
    client.shutdown();
}

#[test]
fn demand_read_rides_inflight_prefetch_without_second_fetch() {
    let payload = flight_payload();
    let transport = GatedTransport::new(payload.clone());
    let client = transport.connect_client(true);

    client.enqueue_prefetch_blocks(vec![(0, 0), (0, 1)]);
    transport.wait_entered(1);

    let demand = spawn_read(&client, 0, BLOCK as usize);
    wait_until("demand reader waiting on prefetch flight", || {
        client.flights.waiter_count(block_key(0, 0)) >= 1
    });
    assert_eq!(transport.entered(), 1, "demand must wait, not refetch");

    transport.open_gate(false);
    let (ok, buf) = demand.join().unwrap();
    assert!(ok);
    assert_eq!(buf, payload[..BLOCK as usize]);
    wait_until("prefetch block 1 cached", || {
        client.cache.lock().unwrap().contains_any(block_key(0, 1))
    });
    assert_eq!(transport.ranges(), vec![(0, 2 * BLOCK - 1)]);
    assert_eq!(transport.bytes_delivered(), 2 * BLOCK);
    // Cache insertion precedes claim completion on the bg thread, so its
    // claim may still be freeing when the block first becomes visible.
    wait_until("background claim freed", || client.flights.inflight_len() == 0);
    client.shutdown();
}

#[test]
fn prefetch_skips_block_already_claimed_by_demand() {
    let payload = flight_payload();
    let transport = GatedTransport::new(payload.clone());
    let client = transport.connect_client(true);

    let demand = spawn_read(&client, BLOCK, BLOCK as usize);
    transport.wait_entered(1);

    // FIFO: the background thread can only reach block 2's fetch after
    // disposing of the block-1 task — by skipping it, not fetching it.
    client.enqueue_prefetch_blocks(vec![(0, 1), (0, 2)]);
    transport.wait_entered(2);
    assert_eq!(
        transport.ranges(),
        vec![(BLOCK, 2 * BLOCK - 1), (2 * BLOCK, 3 * BLOCK - 1)],
        "prefetch must not refetch the demanded block"
    );

    transport.open_gate(false);
    let (ok, buf) = demand.join().unwrap();
    assert!(ok);
    assert_eq!(buf, payload[BLOCK as usize..2 * BLOCK as usize]);
    wait_until("prefetched block 2 cached", || {
        client.cache.lock().unwrap().contains_any(block_key(0, 2))
    });
    assert_eq!(transport.bytes_delivered(), 2 * BLOCK);
    wait_until("background claim freed", || client.flights.inflight_len() == 0);
    client.shutdown();
}

#[test]
fn leader_failure_frees_claim_and_waiting_follower_retries() {
    let payload = flight_payload();
    let transport = GatedTransport::new(payload.clone());
    let client = transport.connect_client(false);

    let leader = spawn_read(&client, 0, BLOCK as usize);
    transport.wait_entered(1);
    let follower = spawn_read(&client, 0, BLOCK as usize);
    wait_until("follower waiting on doomed leader", || {
        client.flights.waiter_count(block_key(0, 0)) >= 1
    });

    transport.open_gate(true);
    let (leader_ok, _) = leader.join().unwrap();
    assert!(!leader_ok, "leader sees the injected failure");
    let (follower_ok, buf) = follower.join().unwrap();
    assert!(
        follower_ok,
        "follower must retry as the next leader, not inherit the failure"
    );
    assert_eq!(buf, payload[..BLOCK as usize]);
    assert_eq!(transport.entered(), 2, "one failed attempt + one retry");
    assert_eq!(transport.bytes_delivered(), BLOCK);
    assert_eq!(client.flights.inflight_len(), 0);
    client.shutdown();
}

#[test]
fn reversed_overlapping_batches_complete_their_own_claims_before_waiting() {
    let registry = Arc::new(FlightRegistry::new());
    let barrier = Arc::new(Barrier::new(2));
    let spawn = |keys: [u64; 2]| {
        let registry = Arc::clone(&registry);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            let mut claim = registry.claim(&keys).unwrap();
            barrier.wait(); // both batches hold disjoint claims first
            let owned = claim.owned_keys();
            claim.complete_success(&owned);
            claim
                .wait_for_waiting(&AtomicBool::new(false))
                .expect("reversed overlap must not deadlock or error");
            owned
        })
    };
    let a = spawn([10, 20]);
    let b = spawn([20, 10]);
    let mut all = a.join().unwrap();
    all.extend(b.join().unwrap());
    all.sort_unstable();
    assert_eq!(all, vec![10, 20]);
    assert_eq!(registry.inflight_len(), 0);
    registry.close();
}

#[test]
fn dropped_claim_frees_key_for_the_waiting_follower() {
    let registry = Arc::new(FlightRegistry::new());
    let claim = registry.claim(&[30]).unwrap();
    assert_eq!(claim.owned_keys(), vec![30]);

    let waiter_registry = Arc::clone(&registry);
    let waiter = thread::spawn(move || {
        let first = waiter_registry.claim(&[30]).unwrap();
        assert!(first.owned_keys().is_empty());
        first
            .wait_for_waiting(&AtomicBool::new(false))
            .expect("dropped leader wakes its follower");
        let mut second = waiter_registry.claim(&[30]).unwrap();
        let owned = second.owned_keys();
        second.complete_success(&owned);
        owned
    });
    wait_until("waiter parked on key 30", || registry.waiter_count(30) >= 1);
    drop(claim);
    assert_eq!(waiter.join().unwrap(), vec![30], "follower reclaims the freed key");
    assert_eq!(registry.inflight_len(), 0);
    registry.close();
}

#[test]
fn shutdown_wakes_waiters_frees_claims_and_rejects_new_ones() {
    let registry = Arc::new(FlightRegistry::new());
    let claim = registry.claim(&[40]).unwrap();
    assert!(claim.has_owned());

    let waiter_registry = Arc::clone(&registry);
    let waiter = thread::spawn(move || {
        let claim = waiter_registry.claim(&[40]).unwrap();
        claim.wait_for_waiting(&AtomicBool::new(false)).unwrap_err().kind()
    });
    wait_until("waiter parked on key 40", || registry.waiter_count(40) >= 1);
    registry.close();
    assert_eq!(waiter.join().unwrap(), io::ErrorKind::Interrupted);
    assert!(registry.is_closed());
    assert!(registry.claim(&[41]).is_err(), "closed registry must reject claims");
    drop(claim);
    assert_eq!(registry.inflight_len(), 0);
}

#[test]
fn claim_dedupes_keys_and_partial_completion_frees_only_completed() {
    let registry = Arc::new(FlightRegistry::new());
    let mut claim = registry.claim(&[50, 50, 51]).unwrap();
    assert_eq!(claim.owned_keys(), vec![50, 51]);
    claim.complete_success(&[50]);
    assert_eq!(registry.inflight_len(), 1);
    drop(claim); // frees 51 as Failed
    assert_eq!(registry.inflight_len(), 0);
    let again = registry.claim(&[51]).unwrap();
    assert_eq!(again.owned_keys(), vec![51]);
    registry.close();
}
