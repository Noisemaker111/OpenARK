    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn resolves_server_name_isolating_testmaps_from_live_maps() {
        assert_eq!(
            resolve_server_name(Path::new("/srv/ark/maps/TheIsland"), None, Some("TheIsland")),
            "TheIsland"
        );
        assert_eq!(
            resolve_server_name(Path::new("/srv/ark/testmaps/vigil-test"), Some("vigil-test"), Some("TheIsland")),
            "vigil-test"
        );
        assert_eq!(
            resolve_server_name(Path::new("/srv/ark/testmaps/vigil-test"), None, Some("TheIsland")),
            "vigil-test"
        );
        assert_eq!(vigil_instance_id("vigil-test"), "ark/vigil-test");
        assert_eq!(normalize_endpoint("http://127.0.0.1:7780/"), "127.0.0.1:7780");
        assert_eq!(
            resolve_player_id(76561198090749127, false, "Jon", 1),
            Some("76561198090749127".into())
        );
        assert_eq!(resolve_player_id(0, false, "SwarmBot0001", 42), None);
        assert_eq!(
            resolve_player_id(0, true, "SwarmBot0001", 42),
            Some("testmap:SwarmBot0001".into())
        );
        assert_eq!(resolve_player_id(0, true, "", 42), Some("testmap:42".into()));
    }

    #[test]
    fn tick_flags_handle_admin_exempt_riding_dead_spectator_and_movement_modes() {
        // Admin flying gets exempt (16), never glide (128).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            is_admin: true,
            movement_mode: MOVE_FLYING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_EXEMPT);
        assert!(!g);

        // Admin ghosting while walking gets exempt (16).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            is_admin: true,
            ghost: true,
            movement_mode: MOVE_WALKING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_EXEMPT);
        assert!(g);

        // Non-admin flying (Tek jetpack / glider) gets glide (128), NOT exempt.
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            is_admin: false,
            movement_mode: MOVE_FLYING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_GLIDE);
        assert!(!g);

        // Riding a dino sets mounted (8), crouching sets crouch (1), swimming sets swim (2).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: true,
            crouch: true,
            mounted: true,
            movement_mode: MOVE_SWIMMING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_CROUCH | FLAG_MOUNTED | FLAG_SWIM);
        assert!(!g);

        // Dead / KO sets dead (32) and on_ground=false.
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: false,
            movement_mode: MOVE_WALKING,
            ..Default::default()
        });
        assert_eq!(f, FLAG_DEAD);
        assert!(!g);

        // Admin spectator gets spectator (64) | exempt (16).
        let (f, g) = compute_tick_flags(TickFlagInputs {
            alive: false,
            spectator: true,
            is_admin: true,
            ..Default::default()
        });
        assert_eq!(f, FLAG_SPECTATOR | FLAG_EXEMPT);
        assert!(!g);
    }

    #[test]
    fn encodes_valid_json_batches_with_escaping_and_finite_sanitization() {
        let events = vec![
            VigilEvent::Join {
                p: "76561198090749127".into(),
                t: 12.3456,
                name: "Jon \"Admin\"\\\nBob".into(),
                team: "100001".into(),
            },
            VigilEvent::Tick {
                p: "76561198090749127".into(),
                t: 12.445,
                pos: [1234.56, -987.64, f32::NAN],
                dir: rot_to_dir(0.0, 90.0),
                vel: Some([100.0, 0.0, -5.5]),
                g: true,
                f: FLAG_MOUNTED,
                team: "100001".into(),
                ping: Some(42.3),
            },
            VigilEvent::Tp {
                p: "76561198090749127".into(),
                t: 13.0,
            },
            VigilEvent::Hit {
                p: "76561198090749127".into(),
                v: "76561199000000001".into(),
                t: 13.5,
                w: "melee:WeapSword_C".into(),
                dmg: 95.2,
                dist: 180.0,
                hg: Some("head".into()),
            },
            VigilEvent::Kill {
                p: "76561198090749127".into(),
                v: "76561199000000001".into(),
                t: 13.6,
                w: "WeapRifle_C".into(),
            },
        ];
        let raw = encode_batch("vigil-test", &events);
        let parsed: Value = serde_json::from_str(&raw).expect("valid Vigil batch JSON");
        assert_eq!(parsed["server"], "vigil-test");
        assert_eq!(parsed["game"], "ark");
        let arr = parsed["events"].as_array().unwrap();
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[0]["k"], "join");
        assert_eq!(arr[0]["name"], "Jon \"Admin\"\\\nBob");
        assert_eq!(arr[1]["k"], "tick");
        assert_eq!(arr[1]["pos"][2], 0.0);
        assert_eq!(arr[1]["f"], FLAG_MOUNTED);
        assert_eq!(arr[1]["g"], true);
        assert_eq!(arr[2]["k"], "tp");
        assert_eq!(arr[3]["k"], "hit");
        assert_eq!(arr[3]["w"], "melee:WeapSword_C");
        assert_eq!(arr[3]["hg"], "head");
        assert_eq!(arr[4]["k"], "kill");
    }

    #[test]
    fn weapon_classification_and_read_only_action_filter() {
        assert_eq!(
            classify_weapon_for_hit("WeapSword_C", "Melee", false).as_deref(),
            Some("melee:WeapSword_C")
        );
        assert_eq!(
            classify_weapon_for_hit("WeapOneShotRifle_C", "Bullet", false).as_deref(),
            Some("WeapOneShotRifle_C")
        );
        assert_eq!(classify_weapon_for_hit("", "Fire", false), None);
        assert_eq!(classify_weapon_for_hit("riding Rex", "DinoBite", true), None);
        assert_eq!(hit_group_from_bone("c_head"), Some("head"));
        assert_eq!(hit_group_from_bone("c_spine_02"), Some("chest"));

        let resp = r#"{"ok":true,"actions":[
            {"p":"76561199000000001","do":"notify","reason":"aim anomaly","score":0.82},
            {"p":"76561199000000002","do":"kick","reason":"speed","score":0.99},
            {"p":"76561199000000003","do":"ban","reason":"aimbot","score":0.999}
        ]}"#;
        let (notifies, ignored) = parse_ingest_actions(resp);
        assert_eq!(notifies.len(), 1);
        assert_eq!(notifies[0].player, "76561199000000001");
        assert_eq!(ignored, 2);
    }

    #[test]
    fn bounded_queue_drops_newest_when_full_without_blocking() {
        let mut q = BoundedEventQueue::with_capacity(3);
        for i in 0..5 {
            let ok = q.push(VigilEvent::Tp {
                p: format!("7656119900000000{i}"),
                t: i as f64,
            });
            assert_eq!(ok, i < 3);
        }
        assert_eq!(q.len(), 3);
        assert_eq!(q.dropped(), 2);
        let mut out = Vec::new();
        q.drain_up_to(2, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn parses_vigil_commands_and_enforces_strict_admin_gating() {
        assert!(is_vigil_command("vigil status"));
        assert!(is_vigil_command("arkmods vigil players"));
        assert!(is_vigil_command("VIGIL"));
        assert!(!is_vigil_command("vigilante"));
        assert!(!is_vigil_command("arkmods ping"));

        assert_eq!(parse_vigil_command("vigil"), Some(VigilAdminCmd::Status));
        assert_eq!(parse_vigil_command("vigil status"), Some(VigilAdminCmd::Status));
        assert_eq!(parse_vigil_command("arkmods vigil players"), Some(VigilAdminCmd::Players));
        assert_eq!(
            parse_vigil_command("vigil inspect Jon Doe"),
            Some(VigilAdminCmd::Inspect { query: "Jon Doe".into() })
        );
        assert_eq!(
            parse_vigil_command("vigil label 76561198090749127 clean trusted friend"),
            Some(VigilAdminCmd::Label {
                target: "76561198090749127".into(),
                label: VigilLabel::Clean,
                note: "trusted friend".into(),
            })
        );
        assert_eq!(
            parse_vigil_command("vigil label 76561198090749127 cheat"),
            Some(VigilAdminCmd::Label {
                target: "76561198090749127".into(),
                label: VigilLabel::Cheat,
                note: String::new(),
            })
        );
        assert_eq!(parse_vigil_command("vigil label 123 bogus"), Some(VigilAdminCmd::Help));

        assert!(authorize_admin_command(Some(true)));
        assert!(!authorize_admin_command(Some(false)));
        assert!(!authorize_admin_command(None));
    }

    #[test]
    fn parses_chunked_http_responses() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"ok\":t\r\n4\r\nrue}\r\n0\r\n\r\n";
        let resp = parse_http_response(raw).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, r#"{"ok":true}"#);
    }

    #[test]
    fn worker_flushes_batches_executes_admin_queries_and_joins_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let received = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let received2 = Arc::clone(&received);

        let srv = thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut br = BufReader::new(stream.try_clone().unwrap());
                        let mut req_line = String::new();
                        if br.read_line(&mut req_line).is_err() {
                            continue;
                        }
                        let mut content_len = 0usize;
                        loop {
                            let mut h = String::new();
                            match br.read_line(&mut h) {
                                Ok(0) | Err(_) => break,
                                Ok(_) if h == "\r\n" || h == "\n" => break,
                                Ok(_) => {
                                    if let Some((k, v)) = h.split_once(':')
                                        && k.trim().eq_ignore_ascii_case("content-length")
                                    {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                        let mut body = vec![0u8; content_len];
                        if content_len > 0 {
                            let _ = br.read_exact(&mut body);
                        }
                        let body_str = String::from_utf8_lossy(&body).into_owned();
                        received2.lock().unwrap().push((req_line.trim().to_string(), body_str));

                        let resp_body = if req_line.starts_with("POST /v1/ingest ") {
                            r#"{"ok":true}"#
                        } else if req_line.starts_with("GET /v1/status ") {
                            r#"{"uptime_sec":125,"enforce":"off","record":true,"players":1,"review":0,"flagged":0,"servers":[{"id":"ark/vigil-test","players":1,"review":0,"flagged":0}]}"#
                        } else {
                            r#"{"ok":true,"windows":3}"#
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let cfg = VigilConfig {
            endpoint: addr.to_string(),
            server: "vigil-test".into(),
            api_key: Some("test-key".into()),
            admin_token: Some("test-admin".into()),
        };
        let mut worker = VigilWorker::spawn(cfg, Duration::from_millis(25)).unwrap();

        assert!(worker.try_push(VigilEvent::Join {
            p: "76561199000000001".into(),
            t: 1.0,
            name: "Bot1".into(),
            team: "50001".into(),
        }));
        assert!(worker.try_push_admin(AdminRequest {
            pc: 0x1234,
            cmd: VigilAdminCmd::Status,
            online: vec![(76561199000000001, "Bot1".into())],
        }));

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut replies = Vec::new();
        while Instant::now() < deadline {
            worker.try_drain_replies(&mut replies);
            if !replies.is_empty() && worker.stats().batches_sent >= 1 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        assert!(worker.stats().batches_sent >= 1, "expected ingest batch flush");
        assert_eq!(worker.stats().events_sent, 1);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].pc, 0x1234);
        assert!(replies[0].lines[0].contains("enforce=off record=on"), "{:?}", replies[0].lines);

        // Hot-swap shutdown must join cleanly & quickly.
        let t0 = Instant::now();
        worker.shutdown();
        assert!(t0.elapsed() < Duration::from_secs(2));

        stop.store(true, Ordering::Relaxed);
        srv.join().unwrap();

        let reqs = received.lock().unwrap();
        assert!(reqs.iter().any(|(l, b)| l.starts_with("POST /v1/ingest ") && b.contains("\"server\":\"vigil-test\"")));
        assert!(reqs.iter().any(|(l, _)| l.starts_with("GET /v1/status ")));
    }
