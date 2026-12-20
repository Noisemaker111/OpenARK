use super::*;

#[derive(Default, Debug, Clone)]
pub struct SmapsRollup {
    pub rss_kb: u64,
    pub pss_kb: u64,
    pub shared_clean_kb: u64,
    pub shared_dirty_kb: u64,
    pub private_clean_kb: u64,
    pub private_dirty_kb: u64,
    pub referenced_kb: u64,
    pub anonymous_kb: u64,
    pub swap_kb: u64,
    pub swap_pss_kb: u64,
}

pub fn parse_smaps_rollup(text: &str) -> SmapsRollup {
    let mut out = SmapsRollup::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok()) else { continue };
        match key {
            "Rss:" => out.rss_kb = val,
            "Pss:" => out.pss_kb = val,
            "Shared_Clean:" => out.shared_clean_kb = val,
            "Shared_Dirty:" => out.shared_dirty_kb = val,
            "Private_Clean:" => out.private_clean_kb = val,
            "Private_Dirty:" => out.private_dirty_kb = val,
            "Referenced:" => out.referenced_kb = val,
            "Anonymous:" => out.anonymous_kb = val,
            "Swap:" => out.swap_kb = val,
            "SwapPss:" => out.swap_pss_kb = val,
            _ => {}
        }
    }
    out
}

#[derive(Default, Debug, Clone)]
pub(super) struct JemallocStats {
    available: bool,
    allocated: u64,
    active: u64,
    metadata: u64,
    resident: u64,
    mapped: u64,
    retained: u64,
    narenas: u32,
    prof_enabled: bool,
    prof_dumped: bool,
}

pub(super) type MallctlFn = unsafe extern "C" fn(*const c_char, *mut c_void, *mut usize, *mut c_void, usize) -> c_int;

pub(super) fn read_jemalloc_stats(jeprof_path: Option<&PathBuf>) -> JemallocStats {
    let mut st = JemallocStats::default();
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallctl".as_ptr()) };
    if sym.is_null() {
        return st;
    }
    st.available = true;
    let mallctl: MallctlFn = unsafe { std::mem::transmute(sym) };

    let mut epoch: u64 = 1;
    let mut esz = std::mem::size_of::<u64>();
    let _ = unsafe {
        mallctl(
            c"epoch".as_ptr(),
            &mut epoch as *mut u64 as *mut c_void,
            &mut esz,
            &mut epoch as *mut u64 as *mut c_void,
            std::mem::size_of::<u64>(),
        )
    };

    let read_usize = |name: &CStr| -> u64 {
        let mut val: usize = 0;
        let mut sz = std::mem::size_of::<usize>();
        let rc = unsafe { mallctl(name.as_ptr(), &mut val as *mut usize as *mut c_void, &mut sz, std::ptr::null_mut(), 0) };
        if rc == 0 { val as u64 } else { 0 }
    };
    let read_u32 = |name: &CStr| -> u32 {
        let mut val: u32 = 0;
        let mut sz = std::mem::size_of::<u32>();
        let rc = unsafe { mallctl(name.as_ptr(), &mut val as *mut u32 as *mut c_void, &mut sz, std::ptr::null_mut(), 0) };
        if rc == 0 { val } else { 0 }
    };
    let read_bool = |name: &CStr| -> bool {
        let mut val: bool = false;
        let mut sz = std::mem::size_of::<bool>();
        let rc = unsafe { mallctl(name.as_ptr(), &mut val as *mut bool as *mut c_void, &mut sz, std::ptr::null_mut(), 0) };
        rc == 0 && val
    };

    st.allocated = read_usize(c"stats.allocated");
    st.active = read_usize(c"stats.active");
    st.metadata = read_usize(c"stats.metadata");
    st.resident = read_usize(c"stats.resident");
    st.mapped = read_usize(c"stats.mapped");
    st.retained = read_usize(c"stats.retained");
    st.narenas = read_u32(c"arenas.narenas");
    st.prof_enabled = read_bool(c"opt.prof");

    if st.prof_enabled
        && let Some(p) = jeprof_path
        && let Ok(cpath) = CString::new(p.as_os_str().as_encoded_bytes())
    {
        let mut ptr = cpath.as_ptr();
        let rc = unsafe {
            mallctl(
                c"prof.dump".as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ptr as *mut *const c_char as *mut c_void,
                std::mem::size_of::<*const c_char>(),
            )
        };
        st.prof_dumped = rc == 0;
    }
    st
}

#[derive(Default)]
pub(super) struct ClassMem {
    name: String,
    count: u64,
    prop_size: u32,
    shallow_bytes: u64,
}

#[derive(Default)]
pub(super) struct SubsystemSummary {
    total_slots: i32,
    live_objects: u64,
    pending_kill_objects: u64,
    total_shallow_bytes: u64,
    anim_count: u64,
    anim_compressed_bytes: u64,
    anim_compressed_cap_bytes: u64,
    anim_track_offsets_bytes: u64,
    body_setup_count: u64,
    body_setup_with_trimesh: u64,
    body_setup_with_trimesh_negx: u64,
    body_setup_has_cooked: u64,
    linker_count: u64,
    linker_export_bytes: u64,
    linker_import_bytes: u64,
    linker_depends_bytes: u64,
    script_owner_count: u64,
    script_bytecode_bytes: u64,
    fname_chunks: u64,
    fname_entries: u64,
    fname_bytes_est: u64,
    ism_comps: u64,
    ism_instances: u64,
    ism_bodies: u64,
    ism_bodies_nocoll: u64,
    ism_bodies_resp_bytes: u64,
    ism_attached: u64,
    linker_arr_num: i32,
    linker_arr_max: i32,
    psc_total: u64,
    psc_unregistered: u64,
    psc_replicated: u64,
    psc_cdo_arch: u64,
    psc_shallow_bytes: u64,
    audio_total: u64,
    audio_unregistered: u64,
    audio_shallow_bytes: u64,
}

unsafe fn walk_fname_pool() -> (u64, u64, u64) {
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    if table.is_null() {
        return (0, 0, 0);
    }
    let mut chunks = 0u64;
    let mut entries = 0u64;
    let mut bytes = 0u64;
    for ci in 0..256usize {
        let chunk = unsafe { *table.add(ci) };
        if chunk.is_null() {
            continue;
        }
        chunks += 1;
        bytes += 16_384 * 8;
        for ei in 0..16_384usize {
            let entry = unsafe { *chunk.add(ei) };
            if entry == 0 {
                continue;
            }
            entries += 1;
            let wide = (unsafe { *(entry as *const i32) } & 1) != 0;
            let mut len = 0usize;
            if wide {
                let p = (entry + 0x10) as *const u32;
                while len < 1024 && unsafe { *p.add(len) } != 0 {
                    len += 1;
                }
                bytes += 0x10 + (len as u64 + 1) * 4;
            } else {
                let p = (entry + 0x10) as *const u8;
                while len < 1024 && unsafe { *p.add(len) } != 0 {
                    len += 1;
                }
                bytes += 0x10 + (len as u64 + 1);
            }
        }
    }
    (chunks, entries, bytes)
}

#[inline]
unsafe fn read_tarray_len_cap(addr: usize) -> (u64, u64) {
    let data = unsafe { *(addr as *const usize) };
    let num = unsafe { *((addr + 8) as *const i32) };
    let max = unsafe { *((addr + 12) as *const i32) };
    if data < 0x10000 || num < 0 || max < 0 || num > 100_000_000 || max > 100_000_000 {
        return (0, 0);
    }
    (num as u64, max as u64)
}

unsafe fn walk_uobjects() -> (SubsystemSummary, Vec<ClassMem>) {
    let mut sum = SubsystemSummary::default();
    let (fc, fe, fb) = unsafe { walk_fname_pool() };
    sum.fname_chunks = fc;
    sum.fname_entries = fe;
    sum.fname_bytes_est = fb;
    sum.linker_arr_num = unsafe { *((GOBJ_LINKER_ARRAY + 8) as *const i32) };
    sum.linker_arr_max = unsafe { *((GOBJ_LINKER_ARRAY + 12) as *const i32) };

    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    sum.total_slots = total_num;
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (sum, Vec::new());
    }

    let mut by_class: HashMap<usize, ClassMem> = HashMap::with_capacity(4096);
    let mut class_kind: HashMap<usize, u8> = HashMap::with_capacity(4096);

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                sum.live_objects += 1;
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & RF_PENDING_KILL) != 0 {
                    sum.pending_kill_objects += 1;
                }
                let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                if cls >= 0x10000 {
                    let entry = by_class.entry(cls).or_insert_with(|| {
                        let name_idx = unsafe { *((cls + OBJ_NAME) as *const i32) };
                        let cname = fname_name(name_idx).unwrap_or_else(|| format!("cls_{cls:#x}"));
                        let psize = unsafe { *((cls + STRUCT_PROPERTIES_SIZE) as *const i32) }.clamp(0, 1_000_000) as u32;
                        let kind = match cname.as_str() {
                            "AnimSequence" => 1,
                            "BodySetup" => 2,
                            "LinkerLoad" => 3,
                            "Class" | "BlueprintGeneratedClass" | "Function" | "ScriptStruct" | "Struct" => 4,
                            "InstancedStaticMeshComponent" | "HierarchicalInstancedStaticMeshComponent"
                            | "FoliageInstancedStaticMeshComponent" => 5,
                            "ParticleSystemComponent" => 6,
                            "AudioComponent" => 7,
                            _ => 0,
                        };
                        class_kind.insert(cls, kind);
                        ClassMem { name: cname, count: 0, prop_size: psize, shallow_bytes: 0 }
                    });
                    entry.count += 1;
                    let sz = entry.prop_size as u64;
                    entry.shallow_bytes += sz;
                    sum.total_shallow_bytes += sz;

                    match class_kind.get(&cls).copied().unwrap_or(0) {
                        1 => {
                            sum.anim_count += 1;
                            let (n, m) = unsafe { read_tarray_len_cap(obj + ANIM_COMPRESSED_BYTES) };
                            sum.anim_compressed_bytes += n;
                            sum.anim_compressed_cap_bytes += m;
                            let (tn, _) = unsafe { read_tarray_len_cap(obj + ANIM_COMPRESSED_TRACK_OFFSETS) };
                            sum.anim_track_offsets_bytes += tn * 4;
                        }
                        2 => {
                            sum.body_setup_count += 1;
                            if unsafe { *((obj + BODY_SETUP_TRIMESH) as *const usize) } >= 0x10000 {
                                sum.body_setup_with_trimesh += 1;
                            }
                            if unsafe { *((obj + BODY_SETUP_TRIMESH_NEGX) as *const usize) } >= 0x10000 {
                                sum.body_setup_with_trimesh_negx += 1;
                            }
                            if unsafe { *((obj + BODY_SETUP_HAS_COOKED) as *const u8) } != 0 {
                                sum.body_setup_has_cooked += 1;
                            }
                        }
                        3 => {
                            sum.linker_count += 1;
                            let (_, em) = unsafe { read_tarray_len_cap(obj + LINKER_EXPORT_MAP) };
                            let (_, im) = unsafe { read_tarray_len_cap(obj + LINKER_IMPORT_MAP) };
                            let (_, dm) = unsafe { read_tarray_len_cap(obj + LINKER_DEPENDS_MAP) };
                            sum.linker_export_bytes += em * 0x60;
                            sum.linker_import_bytes += im * 0x38;
                            sum.linker_depends_bytes += dm * 0x10;
                        }
                        4 => {
                            let (sn, _) = unsafe { read_tarray_len_cap(obj + STRUCT_SCRIPT) };
                            if sn > 0 {
                                sum.script_owner_count += 1;
                                sum.script_bytecode_bytes += sn;
                            }
                        }
                        5 => {
                            sum.ism_comps += 1;
                            let (in_n, _) = unsafe { read_tarray_len_cap(obj + ISM_PER_INSTANCE_DATA) };
                            sum.ism_instances += in_n;
                            let (att_n, _) = unsafe { read_tarray_len_cap(obj + ISM_INSTANCE_ATTACHED) };
                            sum.ism_attached += att_n;
                            let b_data = unsafe { *((obj + ISM_INSTANCE_BODIES) as *const usize) };
                            let b_num = unsafe { *((obj + ISM_INSTANCE_BODIES + 8) as *const i32) };
                            if b_data >= 0x10000 && b_num > 0 && b_num <= 10_000_000 {
                                sum.ism_bodies += b_num as u64;
                                for bi in 0..(b_num as usize) {
                                    let body = unsafe { *((b_data + bi * 8) as *const usize) };
                                    if body >= 0x10000 {
                                        if unsafe { *((body + BODY_INST_COLLISION_ENABLED) as *const u8) } == 0 {
                                            sum.ism_bodies_nocoll += 1;
                                        }
                                        let (_, rmax) = unsafe { read_tarray_len_cap(body + BODY_INST_RESPONSE_ARRAY) };
                                        if rmax > 0 && rmax <= 64 {
                                            sum.ism_bodies_resp_bytes += rmax * FRESPONSE_CHANNEL_SIZE as u64;
                                        }
                                    }
                                }
                            }
                        }
                        6 => {
                            sum.psc_total += 1;
                            sum.psc_shallow_bytes += sz;
                            if (flags & 0x30) != 0 {
                                sum.psc_cdo_arch += 1;
                            } else {
                                if (unsafe { *((obj + 0xa0) as *const u8) } & 1) == 0 {
                                    sum.psc_unregistered += 1;
                                }
                                if (unsafe { *((obj + 0xc0) as *const u8) } & 4) != 0 {
                                    sum.psc_replicated += 1;
                                }
                            }
                        }
                        7 => {
                            sum.audio_total += 1;
                            sum.audio_shallow_bytes += sz;
                            if (flags & 0x30) == 0 && (unsafe { *((obj + 0xa0) as *const u8) } & 1) == 0 {
                                sum.audio_unregistered += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        i += 1;
    }

    let mut classes: Vec<ClassMem> = by_class.into_values().collect();
    classes.sort_by(|a, b| b.shallow_bytes.cmp(&a.shallow_bytes));
    (sum, classes)
}

pub(super) fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

pub(super) fn kb_to_mb(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

pub(super) fn run_audit(dir: &PathBuf, args: &str) {
    let t0 = Instant::now();
    if args.trim() == "clock" {
        let world = ark_server_abi::world::game_world();
        let (wtime, day, dtime) = if world >= 0x10000 {
            let wt = unsafe { *((world + ark_server_abi::offsets::WORLD_TIME_SECONDS) as *const f64) };
            let gs = unsafe { *((world + ark_server_abi::offsets::WORLD_GAME_STATE) as *const usize) };
            if gs >= 0x10000 {
                let d = unsafe { *((gs + 0x590) as *const i32) };
                let dt = unsafe { *((gs + 0x594) as *const f32) };
                (wt, d, dt)
            } else {
                (wt, 0, 0.0)
            }
        } else {
            (0.0, 0, 0.0)
        };
        let line = format!("{wtime:.6} {day} {dtime:.6}\n");
        atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_TXT), &line);
        atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_JSON), &format!("{{\"world_time\":{wtime:.6},\"day\":{day},\"day_time\":{dtime:.6}}}\n"));
        return;
    }
    let mut action_log = String::new();
    let mut extra_sections = String::new();
    for tok in args.split_whitespace() {
        match tok {
            "shrink_overlaps" => {
                let (c, b) = unsafe { trim::shrink_all_overlapping_infos() };
                purge_jemalloc_arenas();
                let _ = write!(action_log, "shrink_overlaps={c}({:.1}M) ", mb(b));
            }
            "gc" => {
                unsafe { trim::collect_garbage_full() };
                purge_jemalloc_arenas();
                action_log.push_str("gc=ok ");
            }
            "purge" => {
                purge_jemalloc_arenas();
                cas::drop_cold_pages_global();
                action_log.push_str("purge=ok ");
            }
            "clear_refs" => {
                let ok = cold::clear_soft_dirty();
                let _ = write!(action_log, "clear_refs={ok} ");
            }
            "cold_reclaim" => {
                let st = cold::reclaim_cold_pages(false);
                let _ = write!(
                    action_log,
                    "cold_reclaim(out={:.1}M hot={:.1}M swp={:.1}M calls={} swap_stopped={} ms={:.0}) ",
                    mb(st.paged_out_bytes),
                    mb(st.hot_dirty_bytes),
                    mb(st.already_swapped_bytes),
                    st.madvise_calls,
                    st.stopped_swap_pressure,
                    st.elapsed_ms,
                );
            }
            "foliage_check" => {
                let (checked, mismatches) = unsafe { foliage::self_check_spatial_index(256) };
                let _ = write!(action_log, "foliage_check(checked={checked} mismatches={mismatches}) ");
            }
            "ism_physx_check" => {
                let rep = unsafe { ism_physx::self_check_query_parity(256) };
                let _ = write!(
                    action_log,
                    "ism_physx_check(samples={} ray={}/{}/err={} ov={}/{}/err={} sw={}/{}/err={} e2e={}/err={} grid_err={} accel_err={} mismatches={}) ",
                    rep.samples,
                    rep.raycast_hits,
                    rep.raycast_checks,
                    rep.raycast_mismatches,
                    rep.overlap_hits,
                    rep.overlap_checks,
                    rep.overlap_mismatches,
                    rep.sweep_hits,
                    rep.sweep_checks,
                    rep.sweep_mismatches,
                    rep.e2e_scene_checks,
                    rep.e2e_scene_mismatches,
                    rep.grid_mismatches,
                    rep.accel_mismatches,
                    rep.total_mismatches,
                );
                if !rep.first_error.is_empty() {
                    let _ = writeln!(extra_sections, "\n=== ism_physx_check first_error ===\n{}", rep.first_error);
                }
            }
            "wave7b_probe" => {
                let report = unsafe { run_wave7b_probe() };
                extra_sections.push_str(&report);
                action_log.push_str("wave7b_probe=ok ");
            }
            _ => {}
        }
    }
    let insp = unsafe { trim::inspect_trimmable() };
    let (cr_runs, cr_out, cr_hot, cr_swp) = cold::last_stats();
    let (cr_save_runs, cr_base_rss) = cold::save_reclaim_stats();
    let ov_freed = trim::stats();
    let smaps_raw = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let smaps = parse_smaps_rollup(&smaps_raw);
    let jeprof_path = dir.join(RAM_AUDIT_JEPROF);
    let je = read_jemalloc_stats(Some(&jeprof_path));
    let cs = cas::stats();
    let (sum, classes) = unsafe { walk_uobjects() };
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut txt = String::with_capacity(16384);
    let _ = writeln!(txt, "RAM Audit (pid={}, elapsed={elapsed_ms:.1} ms) {}", std::process::id(), action_log.trim());
    let _ = writeln!(
        txt,
        "smaps_rollup: Rss={:.1} MB  Pss={:.1} MB  PrivDirty={:.1} MB  PrivClean={:.1} MB  SharedClean={:.1} MB  Swap={:.1} MB  SwapPss={:.1} MB  Ref={:.1} MB  Total(Rss+Swap)={:.1} MB",
        kb_to_mb(smaps.rss_kb),
        kb_to_mb(smaps.pss_kb),
        kb_to_mb(smaps.private_dirty_kb),
        kb_to_mb(smaps.private_clean_kb),
        kb_to_mb(smaps.shared_clean_kb),
        kb_to_mb(smaps.swap_kb),
        kb_to_mb(smaps.swap_pss_kb),
        kb_to_mb(smaps.referenced_kb),
        kb_to_mb(smaps.rss_kb + smaps.swap_kb),
    );
    if je.available {
        let _ = writeln!(
            txt,
            "jemalloc: allocated={:.1} MB  active={:.1} MB  resident={:.1} MB  metadata={:.1} MB  mapped={:.1} MB  retained={:.1} MB  narenas={}  prof={} dumped={}",
            mb(je.allocated),
            mb(je.active),
            mb(je.resident),
            mb(je.metadata),
            mb(je.mapped),
            mb(je.retained),
            je.narenas,
            je.prof_enabled,
            je.prof_dumped,
        );
    }
    let _ = writeln!(
        txt,
        "ram_opt: zero_hdr={} telemetry_skip={} cas_active={} offloaded={:.1} MB (anim={:.1} hf={:.1} tri={:.1} rtree={:.1} cvx={:.1} hism={:.1} ism={:.1} nav={:.1}/{:0}t script={:.1}) hits={}/{} file={:.1} MB ({} entries)",
        malloc_opt::is_cas_free_safe(),
        TELEMETRY_SKIPPED.load(Ordering::Relaxed),
        cs.active,
        mb(cs.offloaded_bytes),
        mb(OFFLOAD_ANIM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_HF_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_TRIMESH_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_RTREE_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_CONVEX_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_HISM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_ISM_BYTES.load(Ordering::Relaxed)),
        mb(OFFLOAD_NAVMESH_BYTES.load(Ordering::Relaxed)),
        OFFLOAD_NAVMESH_TILES.load(Ordering::Relaxed),
        mb(OFFLOAD_SCRIPT_BYTES.load(Ordering::Relaxed)),
        cs.hits,
        cs.calls,
        mb(cs.file_bytes),
        cs.entries,
    );
    let (linker_freed, zone_freed) = trim::wave5_trim_stats();
    let (hash_freed, spawn_log_freed, spawn_log_patched) = trim::wave6_trim_stats();
    let _ = writeln!(
        txt,
        "wave2_6: ov_slack_freed={:.1}M mat_expr_freed={:.1}M ism_resp_freed={:.1}M nav_links_freed={:.1}M linker_slack={:.1}M zone_slack={:.1}M hash_slack={:.1}M spawn_log(patched={} freed={:.1}M) | live_inspect(skel={}/{} wild_stasised_anim={} wild_awake_anim={} tamed_anim={} | overlaps={} num={:.1}M max={:.1}M slack={:.1}M) | cold_reclaim(runs={} save_runs={} swap_skips={} base_rss={:.1}M out={:.1}M hot={:.1}M swp={:.1}M)",
        mb(ov_freed),
        mb(trim::mat_expr_freed_bytes()),
        mb(ism_physx::stats().resp_freed_bytes),
        mb(NAVMESH_LINKS_SLACK_FREED.load(Ordering::Relaxed)),
        mb(linker_freed),
        mb(zone_freed),
        mb(hash_freed),
        spawn_log_patched,
        mb(spawn_log_freed),
        insp.skel_with_anim,
        insp.skel_total,
        insp.wild_dino_stasised_with_anim,
        insp.wild_dino_awake_with_anim,
        insp.tamed_dino_with_anim,
        insp.overlap_comps,
        mb(insp.overlap_num_bytes),
        mb(insp.overlap_max_bytes),
        mb(insp.overlap_slack_bytes),
        cr_runs,
        cr_save_runs,
        cold::swap_pressure_skips(),
        mb(cr_base_rss),
        mb(cr_out),
        mb(cr_hot),
        mb(cr_swp),
    );
    let fs = foliage::stats();
    let ip = ism_physx::stats();
    let (px_statics, px_dynamics) = unsafe { ism_physx::game_world_px_actor_counts() };
    let (ld_calls, ld_hits, ld_uniq, ld_saved) = cas::local_dedup_stats();
    let (w7_psc_del, w7_aud_del, w7_mc_freed, w7_snap_freed, w7_cdo_freed) = trim::wave7b_trim_stats();
    let _ = writeln!(txt, "hibernation: {}", hibernation::stats_line());
    let _ = writeln!(
        txt,
        "wave8_ism_physx: isms={} (pure={} mixed={} empty={}) deferred={} empty_skipped={} solid={} detached_mat={} bvh_nodes={} grid_cells={} queries(ray={}/{} ov={}/{} sw={}/{}) prefilter_skips={} | px_scene(static={} dynamic={})",
        ip.isms_registered,
        ip.isms_pure,
        ip.isms_mixed,
        ip.isms_empty,
        ip.deferred_bodies,
        ip.empty_bodies_skipped,
        ip.solid_bodies,
        ip.detached_materialized,
        ip.bvh_nodes,
        ip.grid_cells,
        ip.raycast_hits,
        ip.raycast_queries,
        ip.overlap_hits,
        ip.overlap_queries,
        ip.sweep_hits,
        ip.sweep_queries,
        ip.prefilter_skips,
        px_statics,
        px_dynamics,
    );
    let _ = writeln!(
        txt,
        "wave6_probe: ism(comps={} inst={} bodies={} nocoll={} resp_left={:.1}M attached={}) | linker_arr={}/{} ({:.1}M) | wave7_foliage(lazy_isms={} octree_isms={} deferred={} mat={} queries={} hits={} cluster={} linear={} grid_cells={} freed={}) | wave7_dedup(zone_freed={:.1}M calls={} hits={} uniq={:.1}M saved={:.1}M) | wave7b(psc_del={} audio_del={} menu_cat={:.1}M snap={:.1}M cdo_arr={:.1}M) | wave7_visual(psc={}/unreg={}/repl={}/cdo={} {:.1}M | audio={}/unreg={} {:.1}M)",
        sum.ism_comps,
        sum.ism_instances,
        sum.ism_bodies,
        sum.ism_bodies_nocoll,
        mb(sum.ism_bodies_resp_bytes),
        sum.ism_attached,
        sum.linker_arr_num,
        sum.linker_arr_max,
        mb((sum.linker_arr_max.max(0) as u64) * 16),
        fs.lazy_isms,
        fs.octree_isms,
        fs.deferred_instances,
        fs.materialized_instances,
        fs.octree_queries,
        fs.octree_hits,
        fs.cluster_traversals,
        fs.linear_scans,
        fs.grid_cells,
        fs.cleanup_freed,
        mb(trim::zone_dedup_freed_bytes()),
        ld_calls,
        ld_hits,
        mb(ld_uniq),
        mb(ld_saved),
        w7_psc_del,
        w7_aud_del,
        mb(w7_mc_freed),
        mb(w7_snap_freed),
        mb(w7_cdo_freed),
        sum.psc_total,
        sum.psc_unregistered,
        sum.psc_replicated,
        sum.psc_cdo_arch,
        mb(sum.psc_shallow_bytes),
        sum.audio_total,
        sum.audio_unregistered,
        mb(sum.audio_shallow_bytes),
    );
    let _ = writeln!(
        txt,
        "UObjects: slots={} live={} pending_kill={} shallow={:.1} MB",
        sum.total_slots,
        sum.live_objects,
        sum.pending_kill_objects,
        mb(sum.total_shallow_bytes),
    );
    let _ = writeln!(
        txt,
        "Subsystems: AnimSeq={} ({:.1} MB data / {:.1} MB cap, {:.1} MB tracks) | BodySetup={} (tri={} negx={} cooked={}) | LinkerLoad={} (exp={:.1} MB imp={:.1} MB dep={:.1} MB) | Script={} ({:.1} MB) | FNames={} ({} chunks, ~{:.1} MB)",
        sum.anim_count,
        mb(sum.anim_compressed_bytes),
        mb(sum.anim_compressed_cap_bytes),
        mb(sum.anim_track_offsets_bytes),
        sum.body_setup_count,
        sum.body_setup_with_trimesh,
        sum.body_setup_with_trimesh_negx,
        sum.body_setup_has_cooked,
        sum.linker_count,
        mb(sum.linker_export_bytes),
        mb(sum.linker_import_bytes),
        mb(sum.linker_depends_bytes),
        sum.script_owner_count,
        mb(sum.script_bytecode_bytes),
        sum.fname_entries,
        sum.fname_chunks,
        mb(sum.fname_bytes_est),
    );
    let _ = writeln!(txt, "\nTop 40 UClasses by shallow struct bytes:");
    let _ = writeln!(txt, "{:<48} {:>9} {:>8} {:>10}", "class", "count", "size_B", "shallow_MB");
    for c in classes.iter().take(40) {
        let _ = writeln!(txt, "{:<48} {:>9} {:>8} {:>10.2}", c.name, c.count, c.prop_size, mb(c.shallow_bytes));
    }
    if !extra_sections.is_empty() {
        txt.push_str(&extra_sections);
    }

    let mut json = String::with_capacity(16384);
    let _ = write!(
        json,
        "{{\"pid\":{},\"elapsed_ms\":{:.2},\"smaps\":{{\"rss_kb\":{},\"pss_kb\":{},\"private_dirty_kb\":{},\"private_clean_kb\":{},\"shared_clean_kb\":{},\"swap_kb\":{},\"swap_pss_kb\":{},\"referenced_kb\":{}}},\"jemalloc\":{{\"available\":{},\"allocated\":{},\"active\":{},\"metadata\":{},\"resident\":{},\"mapped\":{},\"retained\":{},\"narenas\":{},\"prof_enabled\":{},\"prof_dumped\":{}}},\"ram_opt\":{{\"zero_hdr\":{},\"telemetry_skip\":{},\"cas_active\":{},\"offloaded_bytes\":{},\"anim_bytes\":{},\"hf_bytes\":{},\"trimesh_bytes\":{},\"rtree_bytes\":{},\"convex_bytes\":{},\"hism_bytes\":{},\"ism_bytes\":{},\"script_bytes\":{},\"cas_hits\":{},\"cas_calls\":{},\"cas_file_bytes\":{},\"cas_entries\":{},\"cold_reclaim_runs\":{},\"save_reclaim_runs\":{}}},\"uobjects\":{{\"slots\":{},\"live\":{},\"pending_kill\":{},\"shallow_bytes\":{}}},\"top_classes\":[",
        std::process::id(),
        elapsed_ms,
        smaps.rss_kb,
        smaps.pss_kb,
        smaps.private_dirty_kb,
        smaps.private_clean_kb,
        smaps.shared_clean_kb,
        smaps.swap_kb,
        smaps.swap_pss_kb,
        smaps.referenced_kb,
        je.available,
        je.allocated,
        je.active,
        je.metadata,
        je.resident,
        je.mapped,
        je.retained,
        je.narenas,
        je.prof_enabled,
        je.prof_dumped,
        malloc_opt::is_cas_free_safe(),
        TELEMETRY_SKIPPED.load(Ordering::Relaxed),
        cs.active,
        cs.offloaded_bytes,
        OFFLOAD_ANIM_BYTES.load(Ordering::Relaxed),
        OFFLOAD_HF_BYTES.load(Ordering::Relaxed),
        OFFLOAD_TRIMESH_BYTES.load(Ordering::Relaxed),
        OFFLOAD_RTREE_BYTES.load(Ordering::Relaxed),
        OFFLOAD_CONVEX_BYTES.load(Ordering::Relaxed),
        OFFLOAD_HISM_BYTES.load(Ordering::Relaxed),
        OFFLOAD_ISM_BYTES.load(Ordering::Relaxed),
        OFFLOAD_SCRIPT_BYTES.load(Ordering::Relaxed),
        cs.hits,
        cs.calls,
        cs.file_bytes,
        cs.entries,
        cr_runs,
        cr_save_runs,
        sum.total_slots,
        sum.live_objects,
        sum.pending_kill_objects,
        sum.total_shallow_bytes,
    );
    for (idx, c) in classes.iter().take(50).enumerate() {
        if idx > 0 {
            json.push(',');
        }
        let _ = write!(
            json,
            "{{\"name\":\"{}\",\"count\":{},\"prop_size\":{},\"shallow_bytes\":{}}}",
            json_escape(&c.name),
            c.count,
            c.prop_size,
            c.shallow_bytes,
        );
    }
    json.push_str("]}\n");

    atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_TXT), &txt);
    atomic_write_logged("arkfix", &dir.join(RAM_AUDIT_JSON), &json);
    eprintln!("arkfix: ram-audit wrote {} (jeprof={})", dir.join(RAM_AUDIT_TXT).display(), je.prof_dumped);
}

unsafe fn find_prop_by_name(cls: usize, target: &str) -> Option<(usize, usize, u8, u8)> {
    let mut cur = cls;
    let mut depth = 0;
    while cur >= 0x10000 && depth < 32 {
        let mut p = unsafe { *((cur + STRUCT_PROPERTY_LINK) as *const usize) };
        let mut steps = 0;
        while p >= 0x10000 && steps < 4096 {
            if let Some(n) = fname_name(unsafe { *((p + OBJ_NAME) as *const i32) })
                && n == target
            {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                if off >= 0 {
                    let b_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) };
                    let b_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                    return Some((p, off as usize, b_off, b_mask));
                }
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
            steps += 1;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        depth += 1;
    }
    None
}

/// Read-only Wave 7B X-ray: inspects UParticleSystemComponent & UAudioComponent ownership/safety,
/// AStaticMeshActor NoCollision static props, ISM InstanceBodies collision types, non-ISM
/// ResponseArray totals, and top 30 (UClass, UArrayProperty) heap/CDO-identical/slack bytes.
unsafe fn run_wave7b_probe() -> String {
    let t0 = Instant::now();
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return "\n=== wave7b_probe: empty GUObjectArray ===\n".to_string();
    }

    let mut out = String::with_capacity(16384);
    let mut cls_name_cache: HashMap<usize, String> = HashMap::with_capacity(4096);
    let mut is_psc_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_audio_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_sma_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_prim_cache: HashMap<usize, bool> = HashMap::new();
    let mut is_ism_cache: HashMap<usize, bool> = HashMap::new();

    let class_name = |cls: usize, cache: &mut HashMap<usize, String>| -> String {
        if let Some(s) = cache.get(&cls) {
            return s.clone();
        }
        let s = fname_name(unsafe { *((cls + OBJ_NAME) as *const i32) }).unwrap_or_else(|| format!("cls_{cls:#x}"));
        cache.insert(cls, s.clone());
        s
    };
    let class_is = |cls: usize, target: &str, cache: &mut HashMap<usize, bool>| -> bool {
        if let Some(&v) = cache.get(&cls) {
            return v;
        }
        let mut cur = cls;
        let mut hit = false;
        let mut d = 0;
        while cur >= 0x10000 && d < 32 {
            if let Some(n) = fname_name(unsafe { *((cur + OBJ_NAME) as *const i32) })
                && n == target
            {
                hit = true;
                break;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
            d += 1;
        }
        cache.insert(cls, hit);
        hit
    };

    // Dynamically resolve AttachChildren, bReplicates, BodyInstance once from the first matching classes.
    let mut attach_children_off: Option<usize> = None;
    let mut actor_replicates: Option<(usize, u8, u8)> = None;
    let mut prim_body_inst_off: Option<usize> = None;
    let mut sma_mesh_comp_off: Option<usize> = None;

    // PSC & Audio stats
    let mut psc_live = 0u64;
    let mut psc_preserve = 0u64;
    let mut psc_has_children = 0u64;
    let mut psc_is_root = 0u64;
    let mut psc_owner_replicates = 0u64;
    let mut psc_safe_destroy = 0u64;
    let mut psc_safe_bytes = 0u64;
    let mut psc_owners: HashMap<String, (u64, u64)> = HashMap::new();

    let mut audio_live = 0u64;
    let mut audio_has_children = 0u64;
    let mut audio_is_root = 0u64;
    let mut audio_safe_destroy = 0u64;
    let mut audio_owners: HashMap<String, u64> = HashMap::new();

    // StaticMeshActor stats
    let mut sma_total = 0u64;
    let mut sma_non_repl = 0u64;
    let mut sma_nocoll = 0u64;
    let mut sma_nocoll_nochild = 0u64;
    let mut sma_nocoll_bytes = 0u64;

    // ISM body collision breakdown
    let mut ism_body_coll = [0u64; 4];
    let mut ism_body_harv_coll = [0u64; 4];
    let mut qo_isms = 0u64;
    let mut qo_mob2 = 0u64;
    let mut qo_tick_reg = 0u64;
    let mut qo_cur_att_gt0 = 0u64;
    let mut qo_has_actor = 0u64;
    let mut qo_null_actor = 0u64;
    let mut qo_agg_isms = 0u64;
    let mut qo_falling = 0u64;
    let mut qo_comp_coll = [0u64; 4];

    // Non-ISM PrimitiveComponent ResponseArray
    let mut non_ism_resp_comps = 0u64;
    let mut non_ism_resp_bytes = 0u64;

    // UArrayProperty descriptors per UClass: (prop_name, arr_off, elem_size, inner_is_simple)
    struct ArrPropDesc {
        name: String,
        off: usize,
        elem_size: usize,
    }
    let mut arr_props_by_cls: HashMap<usize, Vec<ArrPropDesc>> = HashMap::with_capacity(4096);
    // (cls_name, prop_name) -> (count_nonempty, total_max_bytes, total_num_bytes, cdo_identical_bytes, slack_bytes)
    let mut arr_totals: HashMap<(String, String), (u64, u64, u64, u64, u64)> = HashMap::with_capacity(4096);

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & (INVALID_OBJ_FLAGS | 0x20)) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 {
                        let prop_sz = unsafe { *((cls + STRUCT_PROPERTIES_SIZE) as *const i32) }.max(0) as u64;

                        // 1. ParticleSystemComponent
                        if class_is(cls, "ParticleSystemComponent", &mut is_psc_cache) {
                            if attach_children_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "AttachChildren") }
                            {
                                attach_children_off = Some(off);
                            }
                            psc_live += 1;
                            let preserve = (unsafe { *((obj + 0x679) as *const u8) } & 0x04) != 0;
                            if preserve {
                                psc_preserve += 1;
                            }
                            let n_children = attach_children_off
                                .map(|off| unsafe { *((obj + off + 8) as *const i32) })
                                .unwrap_or(0);
                            if n_children > 0 {
                                psc_has_children += 1;
                            }
                            let outer = unsafe { *((obj + OBJ_OUTER) as *const usize) };
                            let mut is_root = false;
                            let mut owner_repl = false;
                            let outer_cls_name = if outer >= 0x10000 {
                                let ocls = unsafe { *((outer + OBJ_CLASS) as *const usize) };
                                if ocls >= 0x10000 {
                                    if actor_replicates.is_none()
                                        && let Some((_, off, bo, bm)) = unsafe { find_prop_by_name(ocls, "bReplicates") }
                                    {
                                        actor_replicates = Some((off, bo, bm));
                                    }
                                    if unsafe { *((outer + ACTOR_ROOT_COMPONENT) as *const usize) } == obj {
                                        is_root = true;
                                    }
                                    if let Some((off, bo, bm)) = actor_replicates {
                                        owner_repl = (unsafe { *((outer + off + bo as usize) as *const u8) } & bm) != 0;
                                    }
                                    class_name(ocls, &mut cls_name_cache)
                                } else {
                                    "<no-cls>".to_string()
                                }
                            } else {
                                "<null>".to_string()
                            };
                            if is_root {
                                psc_is_root += 1;
                            }
                            if owner_repl {
                                psc_owner_replicates += 1;
                            }
                            let comp_repl = (unsafe { *((obj + 0xa0) as *const u8) } & 0x08) != 0;
                            if !preserve && !comp_repl && n_children == 0 {
                                psc_safe_destroy += 1;
                                psc_safe_bytes += prop_sz;
                            }
                            let e = psc_owners.entry(outer_cls_name).or_insert((0, 0));
                            e.0 += 1;
                            e.1 += prop_sz;
                        } else if class_is(cls, "AudioComponent", &mut is_audio_cache) {
                            if attach_children_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "AttachChildren") }
                            {
                                attach_children_off = Some(off);
                            }
                            audio_live += 1;
                            let n_children = attach_children_off
                                .map(|off| unsafe { *((obj + off + 8) as *const i32) })
                                .unwrap_or(0);
                            if n_children > 0 {
                                audio_has_children += 1;
                            }
                            let outer = unsafe { *((obj + OBJ_OUTER) as *const usize) };
                            let mut is_root = false;
                            let outer_cls_name = if outer >= 0x10000 {
                                let ocls = unsafe { *((outer + OBJ_CLASS) as *const usize) };
                                if ocls >= 0x10000 {
                                    if unsafe { *((outer + ACTOR_ROOT_COMPONENT) as *const usize) } == obj {
                                        is_root = true;
                                    }
                                    class_name(ocls, &mut cls_name_cache)
                                } else {
                                    "<no-cls>".to_string()
                                }
                            } else {
                                "<null>".to_string()
                            };
                            if is_root {
                                audio_is_root += 1;
                            }
                            if n_children == 0 {
                                audio_safe_destroy += 1;
                            }
                            *audio_owners.entry(outer_cls_name).or_insert(0) += 1;
                        }

                        // 2. StaticMeshActor
                        if class_is(cls, "StaticMeshActor", &mut is_sma_cache) {
                            sma_total += 1;
                            if actor_replicates.is_none()
                                && let Some((_, off, bo, bm)) = unsafe { find_prop_by_name(cls, "bReplicates") }
                            {
                                actor_replicates = Some((off, bo, bm));
                            }
                            if sma_mesh_comp_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "StaticMeshComponent") }
                            {
                                sma_mesh_comp_off = Some(off);
                            }
                            let repl = actor_replicates
                                .map(|(off, bo, bm)| (unsafe { *((obj + off + bo as usize) as *const u8) } & bm) != 0)
                                .unwrap_or(true);
                            if !repl {
                                sma_non_repl += 1;
                                let smc = sma_mesh_comp_off
                                    .map(|off| unsafe { *((obj + off) as *const usize) })
                                    .unwrap_or(0);
                                if smc >= 0x10000 {
                                    let smc_cls = unsafe { *((smc + OBJ_CLASS) as *const usize) };
                                    if prim_body_inst_off.is_none()
                                        && smc_cls >= 0x10000
                                        && let Some((_, off, _, _)) = unsafe { find_prop_by_name(smc_cls, "BodyInstance") }
                                    {
                                        prim_body_inst_off = Some(off);
                                    }
                                    if let Some(bi_off) = prim_body_inst_off {
                                        let coll = unsafe { *((smc + bi_off + BODY_INST_COLLISION_ENABLED) as *const u8) };
                                        if coll == 0 {
                                            sma_nocoll += 1;
                                            let n_ch = attach_children_off
                                                .map(|off| unsafe { *((smc + off + 8) as *const i32) })
                                                .unwrap_or(0);
                                            if n_ch == 0 {
                                                sma_nocoll_nochild += 1;
                                                let smc_sz = if smc_cls >= 0x10000 {
                                                    unsafe { *((smc_cls + STRUCT_PROPERTIES_SIZE) as *const i32) }.max(0) as u64
                                                } else {
                                                    0
                                                };
                                                sma_nocoll_bytes += prop_sz + smc_sz;
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // 3. ISM InstanceBodies breakdown & non-ISM PrimitiveComponent ResponseArray
                        if class_is(cls, "InstancedStaticMeshComponent", &mut is_ism_cache) {
                            let bd_data = unsafe { *((obj + ISM_INSTANCE_BODIES) as *const usize) };
                            let bd_num = unsafe { *((obj + ISM_INSTANCE_BODIES + 8) as *const i32) };
                            let has_harv = unsafe { *((obj + 0x740) as *const usize) } >= 0x10000
                                || foliage::stats().lazy_isms > 0 && unsafe { *((obj + ISM_PER_INSTANCE_DATA + 8) as *const i32) } > 0 && unsafe { *((obj + ISM_INSTANCE_ATTACHED + 8) as *const i32) } == 0;
                            if bd_data >= 0x10000 && bd_num > 0 && bd_num <= 2_000_000 {
                                let mob = unsafe { *((obj + 0x102) as *const u8) };
                                let tick_reg = (unsafe { *((obj + 0x39) as *const u8) } & 0x80) != 0;
                                let cur_att = unsafe { *((obj + 0x7e8) as *const i32) };
                                let agg_num = unsafe { *((obj + 0x7b0) as *const i32) };
                                let falling = (unsafe { *((obj + 0x760) as *const u8) } & 0x02) != 0;
                                let comp_ce = unsafe { *((obj + ark_server_abi::offsets::PRIM_COMP_BODY_INSTANCE + BODY_INST_COLLISION_ENABLED) as *const u8) }.min(3) as usize;
                                let mut had_qo = false;
                                for k in 0..(bd_num as usize) {
                                    let bi = unsafe { *((bd_data + k * 8) as *const usize) };
                                    if bi >= 0x10000 {
                                        let ce = unsafe { *((bi + BODY_INST_COLLISION_ENABLED) as *const u8) }.min(3) as usize;
                                        ism_body_coll[ce] += 1;
                                        if has_harv {
                                            ism_body_harv_coll[ce] += 1;
                                        }
                                        if ce == 1 {
                                            had_qo = true;
                                            if mob == 2 { qo_mob2 += 1; }
                                            if tick_reg { qo_tick_reg += 1; }
                                            if cur_att > 0 { qo_cur_att_gt0 += 1; }
                                            if falling { qo_falling += 1; }
                                            qo_comp_coll[comp_ce] += 1;
                                            let ra = unsafe { *((bi + ark_server_abi::offsets::FBODY_INSTANCE_RIGID_ACTOR_SYNC) as *const usize) };
                                            if ra >= 0x10000 { qo_has_actor += 1; } else { qo_null_actor += 1; }
                                        }
                                    }
                                }
                                if had_qo {
                                    qo_isms += 1;
                                    if agg_num > 0 { qo_agg_isms += 1; }
                                }
                            }
                        } else if class_is(cls, "PrimitiveComponent", &mut is_prim_cache) {
                            if prim_body_inst_off.is_none()
                                && let Some((_, off, _, _)) = unsafe { find_prop_by_name(cls, "BodyInstance") }
                            {
                                prim_body_inst_off = Some(off);
                            }
                            if let Some(bi_off) = prim_body_inst_off {
                                let r_data = unsafe { *((obj + bi_off + BODY_INST_RESPONSE_ARRAY) as *const usize) };
                                let r_max = unsafe { *((obj + bi_off + BODY_INST_RESPONSE_ARRAY + 12) as *const i32) };
                                if r_data >= 0x10000 && !cas::is_cas_ptr(r_data) && r_max > 0 && r_max <= 1024 {
                                    non_ism_resp_comps += 1;
                                    non_ism_resp_bytes += (r_max as u64) * (FRESPONSE_CHANNEL_SIZE as u64);
                                }
                            }
                        }

                        // 4. UArrayProperty heap & CDO-identical census
                        let descs = arr_props_by_cls.entry(cls).or_insert_with(|| {
                            let mut v = Vec::new();
                            let mut p = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
                            let mut steps = 0;
                            while p >= 0x10000 && steps < 4096 {
                                let pcls = unsafe { *((p + OBJ_CLASS) as *const usize) };
                                if pcls >= 0x10000
                                    && let Some(pn) = fname_name(unsafe { *((pcls + OBJ_NAME) as *const i32) })
                                    && pn == "ArrayProperty"
                                {
                                    let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                                    let inner = unsafe { *((p + ARRAY_INNER) as *const usize) };
                                    let esz = if inner >= 0x10000 {
                                        unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }
                                    } else {
                                        0
                                    };
                                    if off >= 0 && esz > 0 && esz <= 4096 {
                                        let name = fname_name(unsafe { *((p + OBJ_NAME) as *const i32) })
                                            .unwrap_or_else(|| format!("arr_{off:#x}"));
                                        v.push(ArrPropDesc {
                                            name,
                                            off: off as usize,
                                            elem_size: esz as usize,
                                        });
                                    }
                                }
                                p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
                                steps += 1;
                            }
                            v
                        });

                        if !descs.is_empty() {
                            let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                            let cname = class_name(cls, &mut cls_name_cache);
                            for d in descs.iter() {
                                let data = unsafe { *((obj + d.off) as *const usize) };
                                let num = unsafe { *((obj + d.off + 8) as *const i32) };
                                let max = unsafe { *((obj + d.off + 12) as *const i32) };
                                if data < 0x10000 || cas::is_cas_ptr(data) || num < 0 || max <= 0 || max < num {
                                    continue;
                                }
                                let max_bytes = (max as u64) * (d.elem_size as u64);
                                let num_bytes = (num as u64) * (d.elem_size as u64);
                                if max_bytes > 64 * 1024 * 1024 {
                                    continue;
                                }
                                let slack = max_bytes - num_bytes;
                                let mut cdo_same = 0u64;
                                if cdo >= 0x10000 && cdo != obj && num > 0 {
                                    let cdo_data = unsafe { *((cdo + d.off) as *const usize) };
                                    let cdo_num = unsafe { *((cdo + d.off + 8) as *const i32) };
                                    if cdo_data >= 0x10000 && cdo_num == num {
                                        let a = unsafe { std::slice::from_raw_parts(data as *const u8, num_bytes as usize) };
                                        let b = unsafe { std::slice::from_raw_parts(cdo_data as *const u8, num_bytes as usize) };
                                        if a == b {
                                            cdo_same = max_bytes;
                                        }
                                    }
                                }
                                let ent = arr_totals
                                    .entry((cname.clone(), d.name.clone()))
                                    .or_insert((0, 0, 0, 0, 0));
                                ent.0 += 1;
                                ent.1 += max_bytes;
                                ent.2 += num_bytes;
                                ent.3 += cdo_same;
                                ent.4 += slack;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    let _ = writeln!(out, "\n=== wave7b_probe ({:.1} ms) ===", t0.elapsed().as_secs_f64() * 1000.0);
    let _ = writeln!(
        out,
        "PSC: live={} preserve={} has_children={} is_root={} owner_repl={} safe_destroy={} ({:.1}M shallow) | attach_off={:?} repl={:?}",
        psc_live,
        psc_preserve,
        psc_has_children,
        psc_is_root,
        psc_owner_replicates,
        psc_safe_destroy,
        mb(psc_safe_bytes),
        attach_children_off,
        actor_replicates,
    );
    let mut psc_v: Vec<_> = psc_owners.into_iter().collect();
    psc_v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    let _ = writeln!(out, "PSC Top 15 Outer classes:");
    for (k, (cnt, bytes)) in psc_v.iter().take(15) {
        let _ = writeln!(out, "  {:<48} {:>7}  {:>7.2} MB", k, cnt, mb(*bytes));
    }
    let _ = writeln!(
        out,
        "Audio: live={} has_children={} is_root={} safe_destroy={}",
        audio_live, audio_has_children, audio_is_root, audio_safe_destroy,
    );
    let mut aud_v: Vec<_> = audio_owners.into_iter().collect();
    aud_v.sort_by(|a, b| b.1.cmp(&a.1));
    let _ = writeln!(out, "Audio Top 10 Outer classes:");
    for (k, cnt) in aud_v.iter().take(10) {
        let _ = writeln!(out, "  {:<48} {:>7}", k, cnt);
    }
    let _ = writeln!(
        out,
        "StaticMeshActor: total={} non_repl={} nocoll={} nocoll_nochild={} ({:.1}M combined shallow) | bi_off={:?} smc_off={:?}",
        sma_total,
        sma_non_repl,
        sma_nocoll,
        sma_nocoll_nochild,
        mb(sma_nocoll_bytes),
        prim_body_inst_off,
        sma_mesh_comp_off,
    );
    let _ = writeln!(
        out,
        "ISM InstanceBodies by CollisionEnabled: NoColl={} QueryOnly={} PhysOnly={} QueryAndPhys={} | harv_like: [{},{},{},{}]",
        ism_body_coll[0],
        ism_body_coll[1],
        ism_body_coll[2],
        ism_body_coll[3],
        ism_body_harv_coll[0],
        ism_body_harv_coll[1],
        ism_body_harv_coll[2],
        ism_body_harv_coll[3],
    );
    let _ = writeln!(
        out,
        "Remaining QueryOnly ISM bodies: isms={} mob2={} tick_reg={} cur_att>0={} agg_isms={} falling={} has_actor={} null_actor={} comp_ce=[{},{},{},{}]",
        qo_isms,
        qo_mob2,
        qo_tick_reg,
        qo_cur_att_gt0,
        qo_agg_isms,
        qo_falling,
        qo_has_actor,
        qo_null_actor,
        qo_comp_coll[0],
        qo_comp_coll[1],
        qo_comp_coll[2],
        qo_comp_coll[3],
    );
    let _ = writeln!(
        out,
        "Non-ISM PrimitiveComponent ResponseArray: comps={} ({:.2} MB)",
        non_ism_resp_comps,
        mb(non_ism_resp_bytes),
    );

    // Aggregate by prop_name across all classes AND top 30 (class, prop)
    let mut by_prop: HashMap<String, (u64, u64, u64, u64, u64)> = HashMap::new();
    let mut total_arr_max = 0u64;
    let mut total_arr_cdo = 0u64;
    let mut total_arr_slack = 0u64;
    for ((_, pname), &(cnt, max_b, num_b, cdo_b, sl_b)) in &arr_totals {
        total_arr_max += max_b;
        total_arr_cdo += cdo_b;
        total_arr_slack += sl_b;
        let e = by_prop.entry(pname.clone()).or_insert((0, 0, 0, 0, 0));
        e.0 += cnt;
        e.1 += max_b;
        e.2 += num_b;
        e.3 += cdo_b;
        e.4 += sl_b;
    }
    let _ = writeln!(
        out,
        "UArrayProperty Totals (non-CAS): max={:.1} MB  cdo_identical={:.1} MB  slack={:.1} MB",
        mb(total_arr_max),
        mb(total_arr_cdo),
        mb(total_arr_slack),
    );
    let mut prop_v: Vec<_> = by_prop.into_iter().collect();
    prop_v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    let _ = writeln!(out, "Top 30 UArrayProperty names (across all classes):");
    let _ = writeln!(out, "  {:<44} {:>8} {:>8} {:>8} {:>8}", "property", "count", "max_MB", "cdo_MB", "slack_MB");
    for (pname, (cnt, max_b, _, cdo_b, sl_b)) in prop_v.iter().take(30) {
        let _ = writeln!(
            out,
            "  {:<44} {:>8} {:>8.2} {:>8.2} {:>8.2}",
            pname,
            cnt,
            mb(*max_b),
            mb(*cdo_b),
            mb(*sl_b),
        );
    }
    let mut cls_prop_v: Vec<_> = arr_totals.into_iter().collect();
    cls_prop_v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    let _ = writeln!(out, "Top 20 (UClass, UArrayProperty) pairs:");
    for ((cname, pname), (cnt, max_b, _, cdo_b, sl_b)) in cls_prop_v.iter().take(20) {
        let _ = writeln!(
            out,
            "  {:<36} {:<28} {:>7} {:>7.2}M cdo={:>6.2}M sl={:>5.2}M",
            cname,
            pname,
            cnt,
            mb(*max_b),
            mb(*cdo_b),
            mb(*sl_b),
        );
    }
    out
}
