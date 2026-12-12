use super::*;

#[test]
fn range_parser_covers_rfc9110_single_range_forms() {
    assert_eq!(parse_range("bytes=0-99", 1000), RangeSpec::Satisfiable(0, 99));
    assert_eq!(parse_range("bytes=900-", 1000), RangeSpec::Satisfiable(900, 999));
    assert_eq!(parse_range("bytes=990-5000", 1000), RangeSpec::Satisfiable(990, 999));
    assert_eq!(parse_range("bytes=-100", 1000), RangeSpec::Satisfiable(900, 999));
    assert_eq!(parse_range("bytes=-5000", 1000), RangeSpec::Satisfiable(0, 999));
    assert_eq!(parse_range("bytes=1000-", 1000), RangeSpec::Unsatisfiable);
    assert_eq!(parse_range("bytes=-0", 1000), RangeSpec::Unsatisfiable);
    assert_eq!(parse_range("bytes=0-", 0), RangeSpec::Unsatisfiable);
    assert_eq!(parse_range("bytes=5-1", 1000), RangeSpec::Ignore);
    assert_eq!(parse_range("bytes=0-1,5-9", 1000), RangeSpec::Ignore);
    assert_eq!(parse_range("items=0-1", 1000), RangeSpec::Ignore);
    assert_eq!(parse_range("bytes=x-1", 1000), RangeSpec::Ignore);
}

#[test]
fn request_parser_reads_conditional_encoding_and_connection_headers() {
    let r = parse_request([
        "GET /ShooterGame/a.uasset?x=1 HTTP/1.1",
        "Host: o",
        "Range: bytes=0-9",
        "If-None-Match: \"a-b\"",
        "If-Range: \"a-b\"",
        "Accept-Encoding: gzip, zstd;q=0.9",
    ])
    .unwrap();
    assert_eq!(r.method, "GET");
    assert_eq!(r.target, "/ShooterGame/a.uasset?x=1");
    assert_eq!(r.range.as_deref(), Some("bytes=0-9"));
    assert_eq!(r.if_none_match.as_deref(), Some("\"a-b\""));
    assert!(r.accept_zstd && !r.close && !r.http10);

    let r10 = parse_request(["HEAD / HTTP/1.0", "Accept-Encoding: zstd;q=0"]).unwrap();
    assert!(r10.http10 && r10.close && !r10.accept_zstd);
    let r10ka = parse_request(["GET / HTTP/1.0", "Connection: keep-alive"]).unwrap();
    assert!(!r10ka.close);
    assert!(parse_request(["GET / SPDY/3"]).is_none());
    assert!(parse_request(["GARBAGE"]).is_none());
}

#[test]
fn bounded_line_reader_rejects_oversized_lines_and_splits_crlf() {
    let shutdown = AtomicBool::new(false);
    let far = Instant::now() + Duration::from_secs(5);
    let mut cur = io::Cursor::new(b"GET / HTTP/1.1\r\nHost: x\n\r\n".to_vec());
    let mut line = Vec::new();
    assert!(read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap());
    assert_eq!(line, b"GET / HTTP/1.1");
    assert!(read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap());
    assert_eq!(line, b"Host: x");
    assert!(read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap());
    assert!(line.is_empty());
    assert!(!read_line_bounded(&mut cur, &mut line, far, &shutdown).unwrap(), "EOF");

    let mut huge = io::BufReader::with_capacity(512, io::Cursor::new(vec![b'a'; MAX_LINE_BYTES + 4096]));
    let err = read_line_bounded(&mut huge, &mut line, far, &shutdown).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn latency_histogram_percentiles_stay_within_one_bucket() {
    for us in [0u64, 1, 15, 16, 17, 31, 32, 1000, 123_456, 9_999_999] {
        let i = lat_bucket(us);
        assert!(lat_bucket_upper(i) >= us, "{us} -> bucket {i} upper {}", lat_bucket_upper(i));
        if i > 0 {
            assert!(lat_bucket_upper(i - 1) < us, "{us} lower bound");
        }
    }
    let h = LatencyHistogram::default();
    for us in 1..=1000u64 {
        h.record(us);
    }
    let p50 = h.percentile_us(0.5);
    let p95 = h.percentile_us(0.95);
    assert!((500..=563).contains(&p50), "p50={p50}");
    assert!((950..=1000).contains(&p95), "p95={p95}");
    assert_eq!(h.percentile_us(1.0), 1000);
    assert_eq!(h.count(), 1000);
}

#[test]
fn blocks_spec_and_percent_decoding() {
    assert_eq!(parse_blocks_spec("00000000000000ff/12/3-9"), Some((255, 12, 3, 9)));
    assert_eq!(parse_blocks_spec("ff/12/9-3"), None);
    assert_eq!(parse_blocks_spec("ff/12/3-9/x"), None);
    assert_eq!(parse_blocks_spec("zz/1/0-0"), None);
    assert_eq!(percent_decode("A%20B%2fC+D%"), "A B/C+D%");
    assert_eq!(percent_decode("%4"), "%4");
    assert!(etag_matches("W/\"1-2\", \"3-4\"", "\"1-2\""));
    assert!(etag_matches("*", "\"x\""));
    assert!(!etag_matches("\"1-3\"", "\"1-2\""));
}

#[test]
fn every_bucket_has_a_distinct_name() {
    let names: std::collections::HashSet<_> = (0..N_BUCKETS).map(bucket_name).collect();
    assert_eq!(names.len(), N_BUCKETS);
    assert_eq!(bucket_name(bucket_of_path("shootergame/content/primalearth/x.uasset") as usize), "primalearth");
    assert_eq!(bucket_name(bucket_of_path("engine/content/x.uasset") as usize), "engine");
}

#[test]
fn block_chunk_writes_byte_identical_envelope_without_staging_copy() {
    let cases: [(WireCodec, u32, Vec<u8>); 5] = [
        (WireCodec::Raw, 0, Vec::new()),
        (WireCodec::Zstd, 5, b"hello".to_vec()),
        (WireCodec::Lz4, 65_536, (0..65_536u32).map(|i| (i % 251) as u8).collect()),
        (WireCodec::TexWireBcnRdo, 70_000, (0..70_000u32).map(|i| (i * 31 % 253) as u8).collect()),
        (WireCodec::Raw, u32::MAX, vec![0xAB; 17]),
    ];
    for (codec, raw_len, wire) in &cases {
        // Old wire format: chunk-size line + encode_parts_into(None texwire) frame + CRLF.
        let mut frame = Vec::new();
        ChunkEnvelope::encode_parts_into(&mut frame, *codec, *raw_len, None, wire);
        let mut want = format!("{:x}\r\n", frame.len()).into_bytes();
        want.extend_from_slice(&frame);
        want.extend_from_slice(b"\r\n");

        let mut got = Vec::new();
        let n = write_block_chunk(&mut got, *codec, *raw_len, wire).unwrap();
        assert_eq!(n, frame.len(), "frame len for {codec:?}");
        assert_eq!(got, want, "bytes for {codec:?} raw_len={raw_len}");

        let (dec, used) = ChunkEnvelope::decode_prefix(&frame).unwrap();
        assert_eq!((dec.codec, dec.raw_len, dec.texwire.as_ref()), (*codec, *raw_len, None));
        assert_eq!(dec.wire_bytes, *wire);
        assert_eq!(used, frame.len());
    }
}

/// Measures the eliminated staging copy: old path memcpy'd each payload into a frame `Vec`
/// before writing; new path writes the borrowed payload straight to the sink. Run explicitly:
/// `cargo test -p ark-stream block_chunk_staging_copy_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn block_chunk_staging_copy_cost() {
    use std::hint::black_box;
    let wire: Vec<u8> = (0..65_536u32).map(|i| (i * 7 % 241) as u8).collect();
    let iters = 2_000u32;

    let t0 = Instant::now();
    let mut old_total = 0usize;
    for _ in 0..iters {
        let mut frame = Vec::with_capacity(ChunkEnvelope::FIXED_HEADER_LEN + wire.len());
        ChunkEnvelope::encode_parts_into(&mut frame, WireCodec::Zstd, 65_536, None, &wire);
        let mut sink = io::sink();
        write!(sink, "{:x}\r\n", frame.len()).unwrap();
        sink.write_all(&frame).unwrap();
        sink.write_all(b"\r\n").unwrap();
        old_total += frame.len();
    }
    let old_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let mut new_total = 0usize;
    for _ in 0..iters {
        let mut sink = io::sink();
        new_total += write_block_chunk(&mut sink, WireCodec::Zstd, 65_536, &wire).unwrap();
    }
    let new_ms = t1.elapsed().as_secs_f64() * 1e3;

    let bytes = iters as f64 * 65_536.0;
    println!(
        "staging-copy: old_frame={old_ms:.2}ms ({:.0} MB/s) new_direct={new_ms:.2}ms ({:.0} MB/s) bytes={bytes:.0}",
        bytes / (old_ms / 1e3) / 1e6,
        bytes / (new_ms / 1e3) / 1e6,
    );
    assert_eq!(old_total, new_total);
    assert_eq!(old_total, iters as usize * (ChunkEnvelope::FIXED_HEADER_LEN + wire.len()));
    black_box((old_total, new_total));
}
