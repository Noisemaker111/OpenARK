//! Lightweight real-protocol ARK:SE UE4.5 UDP client swarm for 1-1000 player server scaling benchmarks.
pub mod bitstream;
pub mod bot;
pub mod protocol;
pub mod runner;

#[cfg(test)]
mod tests {
    use super::bitstream::{BitReader, BitWriter};
    use super::protocol::{
        ARK_DEFAULT_BUILD_ID, ARK_INIT_MAGIC, ARK_INIT_PACKET_LEN, ARK_MIN_NET_VERSION,
        ARK_NET_VERSION, ARK_PROJECT_ID, CHTYPE_ACTOR, ControlMessage,
        DEFAULT_MAX_PACKET, MAX_CH_SEQUENCE, MAX_CHANNELS, MAX_PACKET_ID, PacketEntry, WireBunch,
        build_init_packet, decode_packet, encode_packet, unwrap_sequence,
    };
    use super::runner::{SwarmConfig, run_swarm};
    use ark_metrics::MetricId;
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::net::UdpSocket;

    #[test]
    fn bit_writer_and_reader_roundtrip_primitives_and_fstrings() {
        let mut w = BitWriter::new();
        w.write_bit(true);
        w.write_bit(false);
        w.write_bit(true);
        w.write_u8(0xA5);
        w.write_i32(-123_456);
        w.write_u32(0xDEAD_BEEF);
        w.write_u64(0x0123_4567_89AB_CDEF);
        w.write_fstring("");
        w.write_fstring("TheIsland?Name=SwarmBot0001");
        w.write_fstring("UTF16_日本語_Test");
        w.write_fguid(ARK_PROJECT_ID);
        w.write_unique_net_id("76561199000000001");

        let raw = w.finish_packet();
        let mut r = BitReader::from_raw_packet(&raw).expect("strip terminator");
        assert!(r.read_bit().unwrap());
        assert!(!r.read_bit().unwrap());
        assert!(r.read_bit().unwrap());
        assert_eq!(r.read_u8().unwrap(), 0xA5);
        assert_eq!(r.read_i32().unwrap(), -123_456);
        assert_eq!(r.read_u32().unwrap(), 0xDEAD_BEEF);
        assert_eq!(r.read_u64().unwrap(), 0x0123_4567_89AB_CDEF);
        assert_eq!(r.read_fstring().unwrap(), "");
        assert_eq!(r.read_fstring().unwrap(), "TheIsland?Name=SwarmBot0001");
        assert_eq!(r.read_fstring().unwrap(), "UTF16_日本語_Test");
        assert_eq!(r.read_fguid().unwrap(), ARK_PROJECT_ID);
        assert_eq!(r.read_unique_net_id().unwrap(), "76561199000000001");
        assert!(r.at_end());
    }

    #[test]
    fn write_int_wrapped_matches_non_power_of_two_ark_max_channels() {
        // MAX_CHANNELS = 0x2800 (10240) is NOT a power of two. Values >= 2048 use 13 bits,
        // while values < 2048 use 14 bits — matching `FBitWriter::WriteIntWrapped` exactly.
        let test_vals = [0u32, 1, 2, 127, 1023, 2047, 2048, 2049, 4095, 8191, 8192, 10239];
        for &v in &test_vals {
            let mut w = BitWriter::new();
            w.write_int_wrapped(v, MAX_CHANNELS);
            let bits = w.num_bits();
            if (v & 0x1FFF) < 2048 {
                assert_eq!(bits, 14, "v={v} should take 14 bits");
            } else {
                assert_eq!(bits, 13, "v={v} should take 13 bits");
            }
            let bytes = w.into_bytes();
            let mut r = BitReader::new(&bytes, bits);
            assert_eq!(r.read_int_wrapped(MAX_CHANNELS).unwrap(), v);
            assert!(r.at_end());
        }
    }

    #[test]
    fn packet_roundtrip_handles_16th_ack_ping_hash_and_bunches() {
        let hello_bytes = ControlMessage::Hello {
            is_little_endian: 1,
            client_given_ip: "127.0.0.1".into(),
            min_net_version: ARK_MIN_NET_VERSION,
            net_version: ARK_NET_VERSION,
            project_id: ARK_PROJECT_ID,
            build_id: ARK_DEFAULT_BUILD_ID,
        }
        .encode();

        let entries = vec![
            PacketEntry::Ack {
                packet_id: 15,
                has_hash: false,
                hash: None,
            },
            PacketEntry::Ack {
                packet_id: 16, // multiple of 16 -> carries bHasHash bit on client->server!
                has_hash: false,
                hash: None,
            },
            PacketEntry::Ack {
                packet_id: 32, // multiple of 16 with explicit hash
                has_hash: true,
                hash: Some(0x1122_3344),
            },
            PacketEntry::Bunch(WireBunch::control(1, true, hello_bytes.clone())),
            PacketEntry::Bunch(WireBunch {
                b_open: false,
                b_close: true,
                b_dormant: true,
                b_reliable: false,
                ch_index: 2050,
                b_has_package_map_exports: true,
                b_has_must_be_mapped_guids: false,
                b_partial: true,
                ch_sequence: 42,
                b_partial_initial: true,
                b_partial_final: false,
                ch_type: 0,
                num_bits: 13,
                data: vec![0xAB, 0x15],
            }),
        ];

        // Client -> Server framing (with 16th-ACK hash bit).
        let wire = encode_packet(77, &entries, true, DEFAULT_MAX_PACKET);
        let decoded = decode_packet(&wire, true, DEFAULT_MAX_PACKET).expect("decode c2s");
        assert_eq!(decoded.raw_packet_id, 77);
        assert_eq!(decoded.entries.len(), entries.len());
        assert_eq!(decoded.entries[0], entries[0]);
        assert_eq!(decoded.entries[1], entries[1]);
        assert_eq!(decoded.entries[2], entries[2]);
        assert_eq!(decoded.entries[3], entries[3]);
        if let PacketEntry::Bunch(b) = &decoded.entries[4] {
            assert_eq!(b.ch_index, 2050);
            assert!(b.b_close && b.b_dormant && b.b_partial && b.b_partial_initial && !b.b_partial_final);
            assert_eq!(b.ch_sequence, 42);
            assert_eq!(b.num_bits, 13);
            assert_eq!(b.data[0], 0xAB);
            assert_eq!(b.data[1] & 0x1F, 0x15);
        } else {
            panic!("expected bunch at index 4");
        }

        // Server -> Client framing (ACK % 16 == 0 has NO hash bit on server->client).
        let s2c_entries = vec![
            PacketEntry::Ack {
                packet_id: 0,
                has_hash: false,
                hash: None,
            },
            PacketEntry::Ack {
                packet_id: 16,
                has_hash: false,
                hash: None,
            },
            PacketEntry::Bunch(WireBunch::control(1, true, hello_bytes)),
        ];
        let s2c_wire = encode_packet(0, &s2c_entries, false, DEFAULT_MAX_PACKET);
        let s2c_dec = decode_packet(&s2c_wire, false, DEFAULT_MAX_PACKET).expect("decode s2c");
        assert_eq!(s2c_dec.entries, s2c_entries);
    }

    #[test]
    fn control_messages_roundtrip_all_variants() {
        let msgs = vec![
            ControlMessage::Hello {
                is_little_endian: 1,
                client_given_ip: String::new(),
                min_net_version: ARK_MIN_NET_VERSION,
                net_version: ARK_NET_VERSION,
                project_id: ARK_PROJECT_ID,
                build_id: ARK_DEFAULT_BUILD_ID,
            },
            ControlMessage::Challenge {
                negotiated_ver: 3077,
                challenge: "DEADBEEF".into(),
            },
            ControlMessage::Login {
                client_response: String::new(),
                request_url: "/Game/Maps/TheIslandSubMaps/TheIsland?Name=Bot01?Password=secret".into(),
                unique_id: "76561199000000001".into(),
                flags: 0,
            },
            ControlMessage::Netspeed { netspeed: 60_000 },
            ControlMessage::Welcome {
                level_name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                game_name: "/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C".into(),
            },
            ControlMessage::Join { user_token: 0 },
            ControlMessage::Failure {
                reason: "Invalid server password".into(),
            },
            ControlMessage::Upgrade {
                min_net_version: 7038,
                net_version: 7039,
            },
            ControlMessage::BuildIdMismatch { server_build_id: 362 },
            ControlMessage::ModInfo {
                msg_type: 20,
                name: "TestMod".into(),
                mod_id: 1404697612,
                guid: [1, 2, 3, 4],
            },
            ControlMessage::NetGuidAssign {
                net_guid: 99,
                path: "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP".into(),
            },
            ControlMessage::ActiveEvent {
                event: "None".into(),
            },
            ControlMessage::WorldModifier {
                modifier: String::new(),
            },
        ];

        for msg in msgs {
            let bytes = msg.encode();
            let decoded = ControlMessage::decode_all(&bytes, bytes.len() * 8);
            assert_eq!(decoded.len(), 1);
            assert_eq!(decoded[0].as_ref().unwrap(), &msg);
        }
    }

    #[test]
    fn init_packet_matches_tick_dispatch_layout() {
        let pkt = build_init_packet(ARK_DEFAULT_BUILD_ID);
        assert_eq!(pkt.len(), ARK_INIT_PACKET_LEN);
        assert_eq!(&pkt[0x40..0x50], &ARK_INIT_MAGIC);
        assert_eq!(u32::from_le_bytes(pkt[0x50..0x54].try_into().unwrap()), 361);
        assert!(pkt[0x54..0x6C].iter().all(|&b| b == 0));
        assert!(!pkt.windows(8).any(|w| w == b"HTTP/1.1"));
    }

    #[test]
    fn sequence_unwrapping_handles_wraparound() {
        assert_eq!(unwrap_sequence(0, -1, MAX_PACKET_ID), 0);
        assert_eq!(unwrap_sequence(1, 0, MAX_PACKET_ID), 1);
        assert_eq!(unwrap_sequence(0, 16383, MAX_PACKET_ID), 16384);
        assert_eq!(unwrap_sequence(5, 16382, MAX_PACKET_ID), 16389);
        assert_eq!(unwrap_sequence(0, 8191, MAX_CH_SEQUENCE), 8192);
    }

    #[tokio::test]
    async fn loopback_full_handshake_and_swarm_metrics_report() {
        // Real UDP loopback mock server enforcing ARK's exact 156B init packet + NMT_Hello ->
        // NMT_Challenge -> NMT_Login/NMT_Netspeed -> NMT_Welcome -> NMT_Join -> Actor replication.
        let srv_sock = UdpSocket::bind("127.0.0.1:0").await.expect("bind loopback");
        let srv_addr = srv_sock.local_addr().unwrap();
        let stop_srv = Arc::new(AtomicBool::new(false));
        let stop_srv_task = stop_srv.clone();

        let srv_handle = tokio::spawn(async move {
            struct Conn {
                out_pid: u32,
                ctrl_seq: u32,
                joined: bool,
            }
            let mut conns: HashMap<SocketAddr, Conn> = HashMap::new();
            let mut buf = [0u8; 2048];
            while !stop_srv_task.load(Ordering::Relaxed) {
                let recv = tokio::time::timeout(
                    std::time::Duration::from_millis(50),
                    srv_sock.recv_from(&mut buf),
                )
                .await;
                let Ok(Ok((n, peer))) = recv else { continue };
                if let Some(conn) = conns.get_mut(&peer) {
                    let Ok(pkt) = decode_packet(&buf[..n], true, DEFAULT_MAX_PACKET) else {
                        continue;
                    };
                    let mut reply_entries = vec![PacketEntry::Ack {
                        packet_id: pkt.raw_packet_id,
                        has_hash: false,
                        hash: None,
                    }];
                    for entry in pkt.entries {
                        if let PacketEntry::Bunch(b) = entry {
                            if b.ch_index == 0 && !b.b_close {
                                for msg in ControlMessage::decode_all(&b.data, b.num_bits) {
                                    match msg {
                                        Ok(ControlMessage::Hello { build_id, project_id, .. }) => {
                                            assert_eq!(build_id, ARK_DEFAULT_BUILD_ID);
                                            assert_eq!(project_id, ARK_PROJECT_ID);
                                            conn.ctrl_seq += 1;
                                            let p = ControlMessage::Challenge {
                                                negotiated_ver: 3077,
                                                challenge: "1234ABCD".into(),
                                            }
                                            .encode();
                                            reply_entries.push(PacketEntry::Bunch(WireBunch::control(
                                                conn.ctrl_seq,
                                                conn.ctrl_seq == 1,
                                                p,
                                            )));
                                        }
                                        Ok(ControlMessage::Login { client_response, request_url, unique_id, .. }) => {
                                            assert_eq!(client_response, "0102030405060708090A0B0C0D0E0F10|||testpw");
                                            assert!(request_url.contains("Password=testpw"));
                                            assert!(unique_id.starts_with("76561199"));
                                            conn.ctrl_seq += 1;
                                            let p = ControlMessage::Welcome {
                                                level_name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                                                game_name: "/Game/PrimalEarth/CoreBlueprints/TestGameMode".into(),
                                            }
                                            .encode();
                                            reply_entries.push(PacketEntry::Bunch(WireBunch::control(
                                                conn.ctrl_seq,
                                                false,
                                                p,
                                            )));
                                        }
                                        Ok(ControlMessage::Join { .. }) => {
                                            conn.joined = true;
                                            // Stream two actor channel replication bunches to bot.
                                            for ch in 1..=2u32 {
                                                reply_entries.push(PacketEntry::Bunch(WireBunch {
                                                    b_open: true,
                                                    b_close: false,
                                                    b_dormant: false,
                                                    b_reliable: true,
                                                    ch_index: ch,
                                                    b_has_package_map_exports: false,
                                                    b_has_must_be_mapped_guids: false,
                                                    b_partial: false,
                                                    ch_sequence: 1,
                                                    b_partial_initial: false,
                                                    b_partial_final: false,
                                                    ch_type: CHTYPE_ACTOR,
                                                    num_bits: 32,
                                                    data: vec![0xDE, 0xAD, 0xBE, 0xEF],
                                                }));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    let out = encode_packet(conn.out_pid, &reply_entries, false, DEFAULT_MAX_PACKET);
                    conn.out_pid += 1;
                    let _ = srv_sock.send_to(&out, peer).await;
                } else if n >= ARK_INIT_PACKET_LEN && &buf[0x40..0x50] == &ARK_INIT_MAGIC {
                    conns.insert(
                        peer,
                        Conn {
                            out_pid: 0,
                            ctrl_seq: 0,
                            joined: false,
                        },
                    );
                }
            }
        });

        // The staging gate's mode: hold until stopped, ready file once every bot is InWorld.
        let ready = std::env::temp_dir().join(format!("arkswarm-ready-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&ready);
        let mut cfg = SwarmConfig::default_for(srv_addr, 5);
        cfg.ramp_ms = 5;
        cfg.duration_s = 0;
        cfg.keepalive_ms = 100;
        cfg.password = Some("testpw".into());
        cfg.quiet = true;
        cfg.ready_file = Some(ready.clone());

        let stop = Arc::new(AtomicBool::new(false));
        let stopper = {
            let (stop, ready) = (stop.clone(), ready.clone());
            tokio::spawn(async move {
                let t0 = std::time::Instant::now();
                while !ready.is_file() && t0.elapsed() < Duration::from_secs(10) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let body = std::fs::read_to_string(&ready).unwrap_or_default();
                tokio::time::sleep(Duration::from_millis(1500)).await;
                stop.store(true, Ordering::Relaxed);
                body
            })
        };
        let t_run = std::time::Instant::now();
        let report = run_swarm(cfg, Some(stop)).await;
        let ready_body = stopper.await.unwrap();
        let _ = std::fs::remove_file(&ready);
        stop_srv.store(true, Ordering::Relaxed);
        let _ = srv_handle.await;
        assert!(ready_body.starts_with("{\"in_world\":5,"), "ready file: {ready_body:?}");
        assert!(t_run.elapsed() < Duration::from_secs(6), "a --duration 0 run must end on stop");

        assert_eq!(report.stats.target_bots, 5);
        assert_eq!(
            report.stats.connected_in_world, 5,
            "unexpected stats: {:#?}",
            report.stats
        );
        assert_eq!(report.stats.sustained_in_world, 5);
        assert_eq!(report.stats.failed_bots, 0);
        assert_eq!(report.stats.peak_open_actor_channels, 2);
        assert!(report.stats.total_replication_bunches >= 10);
        assert!(report.stats.ack_rtt_ms.count >= 5);
        assert_eq!(
            report.benchmark_run.metrics.get(&MetricId::CapacityOnlinePlayers),
            Some(&5.0)
        );
        // Verify JSON serialization round-trip for BenchmarkRun & ScalingPoint.
        let json = serde_json::to_string(&report).expect("serialize report");
        let parsed: super::runner::SwarmReport = serde_json::from_str(&json).expect("deserialize report");
        assert_eq!(parsed.scaling_point.player_count, 5);
        assert_eq!(parsed.benchmark_run.player_count, 5);
    }
}
