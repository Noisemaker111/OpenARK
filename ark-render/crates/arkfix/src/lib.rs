//! Entry point, hook registration table, and hot-swap activation for Linux ARK server performance fixes.
#![cfg(target_os = "linux")]

mod bootprof;
mod buff_name;
mod census;
mod class_defaults;
mod cpu_matinee;
mod cpu_wave10;
mod cpu_wave12;
mod cpu_wave14;
mod cpu_wave17;
mod cpu_wave19;
mod cpu_wave21;
mod cpu_wave23;
mod crashlog;
mod find_func;
mod fname;
mod friends_gate;
mod gt_cell;
mod handover;
use arkhook as hook;
use game_toolkit::call::fn_addr;
mod hotswap;
mod load_fiber;
mod loadfix;
mod netfast;
mod difftest;
mod netrec;
mod physx;
mod physx_bitmaps;
mod platform;
mod prefetch;
mod ram;
mod rejoin;
mod save;
mod stasis;
mod stasis_timers;
mod stock_cadence;
mod taps;
mod tick_diag;
mod tick_exec;
mod tick_lists;
mod timer_index;
mod unstasis;

use ark_server_abi::abi::{ArkfixHostV1, HOST_ABI_V1};
use hook::Prologue;
use hotswap::{attach_hook, attach_hook_rel32, attach_hook_replace};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Global toggle for A/B benches (`fixes 0|1` in the bench control file).
#[unsafe(no_mangle)]
pub static arkfix_enabled: AtomicBool = AtomicBool::new(true);

/// Per-fix bitmask (`mask <hex>` in the bench control file or `ARKFIX_MASK=<hex>`).
#[unsafe(no_mangle)]
pub static arkfix_mask: AtomicU64 = AtomicU64::new(u64::MAX & !BEHAVIOR_SHORTCUTS & !MEASURING);

/// Same-work speedups under measurement: off by default until their parity case against the
/// defaults passes with a CPU number (tools/parity/cases.ts `<bit>-vs-defaults`), then moved out.
pub(crate) const MEASURING: u64 = BIT_PHYSX_BITMAPS | BIT_TIMER_INDEX | BIT_BUFF_NAME_FAST;

/// Fixes that skip, park or slow game behavior instead of doing the same work faster (Jon 12/13:
/// "even supply drops are frozen"). Off from now on; their code is being deleted (Stage 42.1).
pub(crate) const BEHAVIOR_SHORTCUTS: u64 = BIT_STASIS_TIMERS
    | BIT_STASIS_THROTTLE
    | BIT_SKIP_SUBLEVEL_WS
    | BIT_ACTIVE_LEVELS_ONLY
    | BIT_HEADLESS_VISUAL_SKIP
    | BIT_FAR_BUFFS
    | BIT_FAST_REPOP
    | BIT_ADAPTIVE_MATINEE
    | BIT_PHYSX_30HZ
    | BIT_THROTTLE_WORLD_LOOPS
    // DEAD-END: the Wave-19 game-mode-tick decimation only (not the movie-scene guard in
    // cpu_wave19.rs, which is behavior-identical). Live parity 2026-12-13: that bit alone vs stock
    // on TheIsland: route awake 24.2 -> 12.8
    // dinos, structures_end 397 -> 383, and empty-phase world_rate unstable (A 0.917 vs B 1.167).
    // It decimates AShooterGameMode::Tick to 30 Hz with dt capped at 60 ms: at the 3 Hz empty
    // cadence the cap discards most accumulated time (world clock runs slow/variable), and engine
    // code that keys behavior off call rate, not dt, changes with it. Off by default.
    | BIT_WAVE19_OPT
    // DEAD-END: Wave-25 rewrites looping Blueprint timer rates (< 1/30 s -> 1/30 s near players,
    // 0.5 s beyond 150 m) and parks timers whose owner/instigator is stasised (stasis_timers.rs):
    // different work by design, not the same work faster. Its one parity run (bit alone, TheIsland,
    // 10 s empty + 120 s route, 2026-12-13) passed, but the probe does not sample far-actor timer
    // cadence, so a pass cannot show it identical. Off by default (Stage 55.2, 2026-12-14).
    | BIT_WAVE25_OPT
    // The Wave-9 save-compat patches (ram/hibernation.rs) take the `-dedihibernation` branch in
    // InitGame, which runs the hibernation-manager game path on a dedicated server. Live parity
    // 2026-12-14 (TheIsland, one world time): RAM_OPT core alone -170 wild dinos at route end and
    // -15 at start; RAM_OPT with every memory part but this one: dinos match stock (RSS 567 MB kept).
    // Every live map booted 2026-12-14 04:24 with it on and woke 0 parked dinos, so no live save
    // needs it. Turn it on (ARKFIX_MASK) only to drain a save that still holds Wave-9 parked dinos.
    | BIT_RAM_HIBERNATION_COMPAT
    // Lazy ISM PhysX takes ~161k QueryOnly foliage bodies out of the PhysX scene and answers
    // queries for them itself. It cannot answer like stock: PhysX resolves a sweep that starts
    // inside several shapes by its scene tree order, a different set of actors builds a different
    // tree, so even ties between native shapes change (a capsule in the landscape and a spawn volume
    // at 262749,-285445: stock returns the landscape, the bridge map the volume), and bridged hits
    // always lose ties to native ones. Stage 87, TheIsland live save, 2026-12-14: `sim run
    // query-parity` 82 of 796 single-hit probes differ; `sim run wild-removal` wild
    // ResolvePenetrationImpl entries 44-48k per fight vs stock 1.6-7k (palms and banana trees
    // 25-35x, landscape 16-29x), stuck-in-floor destroys (BadFloorPenetrationCount > 10) in 3 of 7
    // fights. It saves ~285 MB RSS+swap per map. CAS, off with it until 2026-12-14, answers like
    // stock: 0 of 1990 probes differ, 0 stuck-in-floor destroys in 18 fights, ~750 MB saved.
    | BIT_RAM_LAZY_ISM_PHYSX
    // DEAD-END: cold reclaim MADV_PAGEOUTs untouched game pages into swap/zswap: RSS 270-580 MB per
    // live map but 2.1-5.9 GB of each map's memory sat on the NVMe swap (2026-12-14), and paging it
    // back cost 4-7 s reload freezes and 84 s of boot CPU. Moving game memory to disk is not a RAM
    // saving (Jon 12/14). Off; its code (ram/cold*, reload_prefault.rs) is being deleted.
    | BIT_RAM_COLD;

pub(crate) const BIT_CORES: u64 = 1 << 0;
pub(crate) const BIT_FNAME: u64 = 1 << 1;
pub(crate) const BIT_HEARTBEAT: u64 = 1 << 2;
pub(crate) const BIT_INLINE_UNSTASIS: u64 = 1 << 3;
pub(crate) const BIT_FIND_FUNC: u64 = 1 << 4;
pub(crate) const BIT_DIRECT_TICK: u64 = 1 << 5;
pub(crate) const BIT_FAST_STARTFRAME: u64 = 1 << 6;
pub(crate) const BIT_STASIS_TIMERS: u64 = 1 << 7;
pub(crate) const BIT_FAST_GETTID: u64 = 1 << 8;
pub(crate) const BIT_CACHED_PREREQS: u64 = 1 << 9;
pub(crate) const BIT_POSTPHYSICS_DIRECT: u64 = 1 << 10;
pub(crate) const BIT_PERSISTENT_TICKS: u64 = 1 << 11;
pub(crate) const BIT_STASIS_THROTTLE: u64 = 1 << 12;
pub(crate) const BIT_SKIP_SUBLEVEL_WS: u64 = 1 << 13;
pub(crate) const BIT_INCREMENTAL_TICKS: u64 = 1 << 14;
pub(crate) const BIT_FAST_RUNTICKGROUP: u64 = 1 << 15;
pub(crate) const BIT_ACTIVE_LEVELS_ONLY: u64 = 1 << 16;
pub(crate) const BIT_DIRECT_CHAINS: u64 = 1 << 17;
pub(crate) const BIT_HEADLESS_VISUAL_SKIP: u64 = 1 << 18;
pub(crate) const BIT_SKIP_EMPTY_ASYNC_PHYSX: u64 = 1 << 19;
pub(crate) const BIT_FORK_SAVE: u64 = 1 << 20;
pub(crate) const BIT_FAR_BUFFS: u64 = 1 << 21;
// DEAD-END: bit 22 BIT_ADAPTIVE_TICK, 29 BIT_STATIONARY_MOVE, 30 BIT_STATIONARY_DINO_ACTOR, 33 BIT_ADAPTIVE_LEVEL_BP, 41 BIT_WAVE20_OPT strode ticks by distance/motion (Jon 12/13); numbers in census.rs. Bits stay retired.
pub(crate) const BIT_FAST_REPOP: u64 = 1 << 23;
pub(crate) const BIT_LOADFIX: u64 = 1 << 24;
pub(crate) const BIT_PHYSX_INLINE: u64 = 1 << 25;
pub(crate) const BIT_NO_RENDER_SYNC: u64 = 1 << 26;
pub(crate) const BIT_FAST_LATENT: u64 = 1 << 27;
pub(crate) const BIT_ADAPTIVE_MATINEE: u64 = 1 << 28;
pub(crate) const BIT_PHYSX_30HZ: u64 = 1 << 31;
pub(crate) const BIT_IDLE_EVENT_POLL: u64 = 1 << 32;
pub(crate) const BIT_THROTTLE_RCON: u64 = 1 << 34;
pub(crate) const BIT_THROTTLE_WORLD_LOOPS: u64 = 1 << 35;
pub(crate) const BIT_RAM_OPT: u64 = 1 << 36;
pub(crate) const BIT_GT_FAST_PATH: u64 = 1 << 37;
pub(crate) const BIT_WORLD_TICK_OPT: u64 = 1 << 38;
pub(crate) const BIT_WAVE18_OPT: u64 = 1 << 39;
pub(crate) const BIT_WAVE19_OPT: u64 = 1 << 40;
pub(crate) const BIT_WAVE21_OPT: u64 = 1 << 42;
pub(crate) const BIT_WAVE22_OPT: u64 = 1 << 43;
pub(crate) const BIT_WAVE23_OPT: u64 = 1 << 44;
pub(crate) const BIT_WAVE25_OPT: u64 = 1 << 45;
// BIT_RAM_OPT's parts that change what the engine holds, each A/B'd on its own (each also needs
// BIT_RAM_OPT). Parity 2026-12-14: RAM_OPT alone ends a 120 s route ~100 wild dinos short of stock.
pub(crate) const BIT_RAM_LAZY_FOLIAGE: u64 = 1 << 46;
pub(crate) const BIT_RAM_LAZY_ISM_PHYSX: u64 = 1 << 47;
pub(crate) const BIT_RAM_CAS: u64 = 1 << 48;
pub(crate) const BIT_RAM_COLD: u64 = 1 << 49;
/// Off by default (in BEHAVIOR_SHORTCUTS): only for draining a save with Wave-9 parked dinos.
pub(crate) const BIT_RAM_HIBERNATION_COMPAT: u64 = 1 << 50;
/// Software prefetch of tick targets and due timers (prefetch.rs): same work, same order, only
/// earlier memory. Stage 88.
pub(crate) const BIT_PREFETCH: u64 = 1 << 51;
/// Frame-counted stock rules (zone spawn refill, structure destroy queue, friendly-structure tags,
/// harvest regrowth checks, stuck-in-floor count) step at stock-30 pace per world second while the
/// server ticks faster (stock_cadence.rs). Stage 96.
pub(crate) const BIT_STOCK_CADENCE: u64 = 1 << 52;
/// PhysX's AABB manager reads its handle bitmaps 64 bytes at a time (physx_bitmaps.rs): the same
/// words, the same answer. Stage 107; in MEASURING.
pub(crate) const BIT_PHYSX_BITMAPS: u64 = 1 << 53;
/// O(log N) timer heap start_hint index + O(1) ActiveTimerDelegateMap removal (timer_index.rs):
/// identical sorted list, tie order, and delegate map. Stage 107.1; in MEASURING.
pub(crate) const BIT_TIMER_INDEX: u64 = 1 << 54;
/// Zero-allocation FNameEntry substring check in APrimalBuff::Tick (buff_name.rs): identical bool
/// result to stock GetName().Find(L"Buff_Mission_Modular_FinalBattle"). Stage 107.1; in MEASURING.
pub(crate) const BIT_BUFF_NAME_FAST: u64 = 1 << 55;

/// Per-frame snapshot of `if enabled { mask } else { 0 }` refreshed once per tick in `start_frame`.
/// Stored in a plain static `AtomicU64` (single RIP-relative `mov`, zero `__tls_get_addr@PLT`
/// overhead in `-fPIC` cdylib) for hot game-thread hooks.
pub(crate) static GT_FRAME_MASK: AtomicU64 = AtomicU64::new(u64::MAX);

#[inline]
pub(crate) fn refresh_gt_frame_mask() -> u64 {
    let h = hotswap::host();
    let m = unsafe {
        if (*h.enabled).load(Ordering::Relaxed) {
            (*h.mask).load(Ordering::Relaxed)
        } else {
            0
        }
    };
    GT_FRAME_MASK.store(m, Ordering::Relaxed);
    m
}

#[inline(always)]
pub(crate) fn active_gt_fast(bit: u64) -> bool {
    (GT_FRAME_MASK.load(Ordering::Relaxed) & bit) != 0
}

#[inline]
pub(crate) fn active(bit: u64) -> bool {
    let h = hotswap::host();
    unsafe { (*h.enabled).load(Ordering::Relaxed) && ((*h.mask).load(Ordering::Relaxed) & bit) != 0 }
}

static GAME_MODE_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static LOAD_WORLD_ORIG: AtomicUsize = AtomicUsize::new(0);
static LOAD_FROM_FILE_ORIG: AtomicUsize = AtomicUsize::new(0);
static ROUTE_ACTOR_INIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BEGIN_PLAY_ORIG: AtomicUsize = AtomicUsize::new(0);
static SERVER_GLOBAL_COMMAND_ORIG: AtomicUsize = AtomicUsize::new(0);
static SERVER_CHEAT_ORIG: AtomicUsize = AtomicUsize::new(0);
static FIRST_TICK_LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) fn load_from_file_orig() -> usize {
    LOAD_FROM_FILE_ORIG.load(Ordering::Relaxed)
}

pub(crate) fn route_actor_init_orig() -> usize {
    ROUTE_ACTOR_INIT_ORIG.load(Ordering::Relaxed)
}

pub(crate) fn invalidate_tick_caches() {
    tick_lists::TICKS_DIRTY.store(true, Ordering::Release);
    tick_lists::PREREQS_DIRTY.store(true, Ordering::Release);
    tick_lists::NEWLY_SPAWNED_DIRTY.store(true, Ordering::Release);
}

extern "C" fn world_load_from_file(world: usize, map_file: usize) -> bool {
    let orig: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(LOAD_FROM_FILE_ORIG.load(Ordering::Relaxed)) };
    handover::on_load_from_file(world, map_file, orig)
}

extern "C" fn game_mode_load_world(gm: usize) -> bool {
    bootprof::set_phase(bootprof::PHASE_LOAD_WORLD);
    ark_server_abi::coverage::mark_load_world();
    let timing = handover::boot_timing();
    if timing {
        eprintln!("arkfix: boot +{:.0} ms: LoadWorld enter", handover::since_boot_ms());
    }
    handover::wait_at_load_world();
    let t0 = std::time::Instant::now();
    let original: extern "C" fn(usize) -> bool = unsafe { std::mem::transmute(LOAD_WORLD_ORIG.load(Ordering::Relaxed)) };
    let ok = original(gm);
    bootprof::set_phase(bootprof::PHASE_POST_LOAD);
    if timing {
        eprintln!(
            "arkfix: boot +{:.0} ms: LoadWorld exit ({:.1} ms, ok={ok})",
            handover::since_boot_ms(),
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    ok
}

extern "C" fn level_route_actor_init(level: usize) {
    let timing = handover::boot_timing();
    let t0 = std::time::Instant::now();
    loadfix::enter_route_actor_init();
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(ROUTE_ACTOR_INIT_ORIG.load(Ordering::Relaxed)) };
    original(level);
    loadfix::exit_route_actor_init();
    if timing {
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if ms >= 50.0 {
            eprintln!("arkfix: boot +{:.0} ms: RouteActorInitialize ({ms:.1} ms)", handover::since_boot_ms());
        }
    }
}

extern "C" fn game_mode_begin_play(gm: usize) {
    let timing = handover::boot_timing();
    let t0 = std::time::Instant::now();
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(BEGIN_PLAY_ORIG.load(Ordering::Relaxed)) };
    original(gm);
    if timing {
        eprintln!(
            "arkfix: boot +{:.0} ms: GameMode::BeginPlay ({:.1} ms)",
            handover::since_boot_ms(),
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
}

extern "C" fn game_mode_tick(gm: usize, delta: f32) {
    if !FIRST_TICK_LOGGED.swap(true, Ordering::Relaxed) {
        loadfix::on_boot_complete();
        ram::on_boot_complete(gm);
        bootprof::finish_and_dump();
        ark_server_abi::coverage::mark_first_tick();
        handover::wait_at_first_tick(gm);
        if handover::boot_timing() {
            eprintln!("arkfix: boot +{:.0} ms: first GameMode::Tick (live)", handover::since_boot_ms());
        }
    }
    let original: extern "C" fn(usize, f32) = unsafe { std::mem::transmute(GAME_MODE_TICK_ORIG.load(Ordering::Relaxed)) };
    stock_cadence::begin_frame(delta);
    let gm_eff = cpu_wave17::step_game_mode_tick(gm, delta, active_gt_fast(BIT_WAVE19_OPT));
    if let Some(eff_dt) = gm_eff {
        cpu_wave14::enter_game_mode_tick(eff_dt);
        original(gm, eff_dt);
        cpu_wave14::exit_game_mode_tick();
    }
    if gm != 0 {
        let frame = ark_server_abi::ue::gframe_counter();
        if !active_gt_fast(BIT_WAVE23_OPT) || (frame & 15) == 0 {
            save::tick(gm);
        }
        if !active_gt_fast(BIT_WAVE21_OPT) || (frame & 31) == 0 {
            ram::on_tick(gm);
        }
        class_defaults::on_tick();
        netrec::on_tick();
        unsafe { (hotswap::host().tick_livemods_fn)(gm) };
    }
}

extern "C" fn server_cheat(pc: usize, text: usize) {
    to_livemods_or(&SERVER_CHEAT_ORIG, pc, text)
}

extern "C" fn server_global_command(pc: usize, text: usize) {
    to_livemods_or(&SERVER_GLOBAL_COMMAND_ORIG, pc, text)
}

fn to_livemods_or(orig: &AtomicUsize, pc: usize, text: usize) {
    let cmd = unsafe { (*hotswap::host().livemods_command).load(Ordering::Acquire) };
    if cmd != 0 {
        let f: unsafe extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(cmd) };
        if unsafe { f(pc, text) } {
            return;
        }
    }
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(orig.load(Ordering::Relaxed)) };
    original(pc, text);
}

pub(crate) fn livemods_path() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("ARKFIX_LIVEMODS").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(livemods_path as *const libc::c_void, &mut info) } == 0 || info.dli_fname.is_null() {
        return None;
    }
    let me = std::path::PathBuf::from(unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_str().ok()?);
    Some(me.with_file_name("liblivemods.so"))
}

pub(crate) fn is_server() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.ends_with("ShooterGameServer"))
}

struct Fix {
    name: &'static str,
    addr: usize,
    prologue: Prologue,
    replacement: usize,
    original: &'static AtomicUsize,
}

fn fixes() -> Vec<Fix> {
    vec![
        Fix {
            name: "FActorTickFunction::ExecuteTick tick census (measures only; tick-census.req)",
            addr: 0x2516980,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: tick_exec::census_actor_exec_tick as *const () as usize,
            original: &tick_exec::ACTOR_EXEC_TICK_ORIG,
        },
        Fix {
            name: "FActorComponentTickFunction::ExecuteTickHelper tick census (measures only; tick-census.req)",
            addr: 0x252abd0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: tick_exec::census_comp_exec_tick as *const () as usize,
            original: &tick_exec::COMP_EXEC_TICK_ORIG,
        },
        Fix {
            name: "AShooterGameMode::CheckForRepopulation runs at 10 Hz (500 nodes/s) instead of 120 Hz",
            addr: 0xe7adb0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: platform::fast_check_repopulation as *const () as usize,
            original: &platform::CHECK_REPOP_ORIG,
        },
        Fix {
            name: "AShooterGameMode::PreLogin closes a rejoining account's dead connection instead of refusing it",
            addr: 0xe6b350,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: rejoin::pre_login as *const () as usize,
            original: &rejoin::PRE_LOGIN_ORIG,
        },
        Fix {
            name: "NumberOfCores reads the CPU topology once instead of every tick",
            addr: 0x1b7c5a0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: platform::number_of_cores as *const () as usize,
            original: &platform::CORES_ORIGINAL,
        },
        Fix {
            name: "FCString::Stristr uses inline ASCII case folding",
            addr: 0x1b35940,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fn_addr(loadfix::fast_stristr as extern "C" fn(*const u32, *const u32) -> *const u32),
            original: &loadfix::STRISTR_ORIG,
        },
        Fix {
            name: "ULinkerLoad::CreateImport yields cooperatively during async mod mount",
            addr: 0x1cc1d10,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fn_addr(load_fiber::hook_create_import as extern "C" fn(usize, i32) -> usize),
            original: &load_fiber::CREATE_IMPORT_ORIG,
        },
        Fix {
            name: "ULinkerLoad::CreateExport yields cooperatively during async mod mount",
            addr: 0x1cc20d0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fn_addr(load_fiber::hook_create_export as extern "C" fn(usize, i32) -> usize),
            original: &load_fiber::CREATE_EXPORT_ORIG,
        },
        Fix {
            name: "ProcessAsyncLoading pauses during cooperative mod-mount yield",
            addr: 0x1cc46c0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fn_addr(load_fiber::hook_process_async_loading as extern "C" fn(u8, u8, f32, i32, u64) -> i32),
            original: &load_fiber::PROCESS_ASYNC_LOADING_ORIG,
        },
        Fix {
            name: "FName ANSI lookup uses 1M-slot open-addressing index",
            addr: 0x1c995f0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fname::fname_init_ansi as *const () as usize,
            original: &fname::FNAME_ANSI_ORIG,
        },
        Fix {
            name: "FName Wide lookup uses 64K-slot open-addressing index",
            addr: 0x1c990d0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: fname::fname_init_wide as *const () as usize,
            original: &fname::FNAME_WIDE_ORIG,
        },
        Fix {
            name: "DuringPhysxTick uses built-in inline FUnstasisRangeCheck (no futex barrier)",
            addr: 0x299c080,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x53]),
            replacement: platform::during_physx_execute_tick as *const () as usize,
            original: &platform::DURING_PHYSX_ORIG,
        },
        Fix {
            name: "FTickTaskManager::StartFrame reuses Vec instead of cloning FastPath TSets",
            addr: 0x296ea40,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: tick_exec::start_frame as *const () as usize,
            original: &tick_exec::START_FRAME_ORIG,
        },
        Fix {
            name: "FTickTaskLevel::QueueAllTicks direct-dispatches zero-prereq game-thread ticks",
            addr: 0x29718e0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: tick_exec::queue_all_ticks as *const () as usize,
            original: &tick_exec::QUEUE_ALL_TICKS_ORIG,
        },
        Fix {
            name: "FTickTaskManager::RunTickGroup executes direct game-thread ticks",
            addr: 0x296f190,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: tick_exec::run_tick_group as *const () as usize,
            original: &tick_exec::RUN_TICK_GROUP_ORIG,
        },
        Fix {
            name: "FTickTaskManager::EndFrame clears direct tick lists",
            addr: 0x296f410,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: tick_exec::end_frame as *const () as usize,
            original: &tick_exec::END_FRAME_ORIG,
        },
        Fix {
            name: "FTickTaskLevel::RemoveTickFunction guards direct tick list against removals",
            addr: 0x2960c10,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: tick_exec::remove_tick_function as *const () as usize,
            original: &tick_exec::REMOVE_TICK_FN_ORIG,
        },
        Fix {
            name: "FTickTaskLevel::AddTickFunction marks prerequisite index dirty only when needed",
            addr: 0x2960c80,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50]),
            replacement: tick_exec::add_tick_function as *const () as usize,
            original: &tick_exec::ADD_TICK_FN_ORIG,
        },
        Fix {
            name: "FTickFunction::AddPrerequisite marks prerequisite index dirty",
            addr: 0x2919df0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: tick_exec::add_prerequisite as *const () as usize,
            original: &tick_exec::ADD_PREREQ_ORIG,
        },
        Fix {
            name: "FTickFunction::SetTickFunctionEnable invalidates persistent tick lists",
            addr: 0x2919d80,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56]),
            replacement: tick_exec::set_tick_function_enable as *const () as usize,
            original: &tick_exec::SET_TICK_ENABLE_ORIG,
        },
        Fix {
            name: "AShooterPlayerController::TickStasisForCharacter skips redundant octree sphere queries",
            addr: 0xf4e8c0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: stasis::tick_stasis_for_character as *const () as usize,
            original: &stasis::TICK_STASIS_ORIG,
        },
        Fix {
            name: "APrimalBuff::Tick skips buffs that belong to no one while no player is within 1 km",
            addr: stasis::BUFF_TICK_ADDR,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: stasis::primal_buff_tick as *const () as usize,
            original: &stasis::BUFF_TICK_ORIG,
        },
        Fix {
            name: "FTimerManager::InternalSetTimerForNextTick parks stasised actors' next-tick busy loops",
            addr: 0x29200f0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: stasis_timers::set_timer_for_next_tick as *const () as usize,
            original: &stasis_timers::SET_NEXT_TICK_ORIG,
        },
        Fix {
            name: "FTimerManager::Tick resumes parked next-tick timers on exact unstasis tick",
            addr: 0x2921310,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]),
            replacement: stasis_timers::timer_manager_tick as *const () as usize,
            original: &stasis_timers::TIMER_TICK_ORIG,
        },
        Fix {
            name: "PhysX NpPhysics::createScene tunes dynamic AABB rebuildHint=100",
            addr: 0x3ad8520,
            prologue: Prologue(&[0x55, 0x41, 0x57, 0x41, 0x56, 0x53]),
            replacement: physx::px_create_scene as *const () as usize,
            original: &physx::PX_CREATE_SCENE_ORIG,
        },
        Fix {
            name: "FPhysScene::StartAsync skips simulating and synchronizing empty PST_Async PxScene",
            addr: 0x2c76c20,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: physx::phys_scene_start_async as *const () as usize,
            original: &physx::PHYS_START_ASYNC_ORIG,
        },
        Fix {
            name: "AShooterGameMode::Tick drives background saves and livemods",
            addr: 0xe7e1e0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
            replacement: game_mode_tick as *const () as usize,
            original: &GAME_MODE_TICK_ORIG,
        },
        Fix {
            name: "AShooterPlayerController::ServerGlobalCommand hands live mod answers to livemods",
            addr: 0xf7d1b0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57]),
            replacement: server_global_command as *const () as usize,
            original: &SERVER_GLOBAL_COMMAND_ORIG,
        },
        Fix {
            name: "ABasePlayerController::ServerCheat hands live mod answers to livemods",
            addr: 0x84bc10,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: server_cheat as *const () as usize,
            original: &SERVER_CHEAT_ORIG,
        },
        Fix {
            name: "AShooterGameMode::LoadWorld supports background standby handover gate",
            addr: 0xe688a0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
            replacement: game_mode_load_world as *const () as usize,
            original: &LOAD_WORLD_ORIG,
        },
        Fix {
            name: "ULevel::RouteActorInitialize reports handover boot timing",
            addr: 0x26f2070,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
            replacement: level_route_actor_init as *const () as usize,
            original: &ROUTE_ACTOR_INIT_ORIG,
        },
        Fix {
            name: "AShooterGameMode::BeginPlay reports handover boot timing",
            addr: 0xe85280,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53]),
            replacement: game_mode_begin_play as *const () as usize,
            original: &BEGIN_PLAY_ORIG,
        },
        Fix {
            name: "UWorld::LoadFromFile supports split-save warm/delta handover",
            addr: 0x2992ee0,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56]),
            replacement: world_load_from_file as *const () as usize,
            original: &LOAD_FROM_FILE_ORIG,
        },
        Fix {
            name: "ANPCZoneManager::BeginPlay uses cached tagged-actor list during RouteActorInitialize",
            addr: loadfix::NPC_ZONE_BEGIN_PLAY_ADDR,
            prologue: Prologue(loadfix::NPC_ZONE_BEGIN_PLAY_PROLOGUE),
            replacement: loadfix::npc_zone_begin_play as *const () as usize,
            original: &loadfix::NPC_ZONE_BEGIN_PLAY_ORIG,
        },
        Fix {
            name: "GetObjectsOfClass returns cached tagged actors for ANPCZoneManager::BeginPlay",
            addr: loadfix::GET_OBJECTS_OF_CLASS_ADDR,
            prologue: Prologue(loadfix::GET_OBJECTS_OF_CLASS_PROLOGUE),
            replacement: loadfix::get_objects_of_class as *const () as usize,
            original: &loadfix::GET_OBJECTS_OF_CLASS_ORIG,
        },
        Fix {
            name: "PhysX DefaultCpuDispatcher::submitTask runs inline to eliminate worker futex storms",
            addr: ark_server_abi::offsets::PX_DISPATCHER_SUBMIT_TASK,
            prologue: Prologue(ark_server_abi::offsets::PX_DISPATCHER_SUBMIT_TASK_PROLOGUE),
            replacement: cpu_wave10::px_submit_task_inline as *const () as usize,
            original: &cpu_wave10::PX_SUBMIT_TASK_ORIG,
        },
        Fix {
            name: "FFrameEndSync::Sync skipped on headless server (stops waking dead RenderThread 0)",
            addr: ark_server_abi::offsets::FRAME_END_SYNC,
            prologue: Prologue(ark_server_abi::offsets::FRAME_END_SYNC_PROLOGUE),
            replacement: cpu_wave10::frame_end_sync as *const () as usize,
            original: &cpu_wave10::FRAME_END_SYNC_ORIG,
        },
        Fix {
            name: "FLatentActionManager::ProcessLatentActions exact O(1) probe skips FWeakObjectPtr churn",
            addr: ark_server_abi::offsets::PROCESS_LATENT_ACTIONS,
            prologue: Prologue(ark_server_abi::offsets::PROCESS_LATENT_ACTIONS_PROLOGUE),
            replacement: cpu_wave10::fast_process_latent_actions as *const () as usize,
            original: &cpu_wave10::PROCESS_LATENT_ORIG,
        },
        Fix {
            name: "AMatineeActorManager::Tick steps managed Matinees at 15 Hz with exact accumulated dt",
            addr: ark_server_abi::offsets::MATINEE_MANAGER_TICK,
            prologue: Prologue(ark_server_abi::offsets::MATINEE_MANAGER_TICK_PROLOGUE),
            replacement: cpu_matinee::matinee_manager_tick as *const () as usize,
            original: &cpu_matinee::MATINEE_MANAGER_TICK_ORIG,
        },
        Fix {
            name: "FPhysScene::TickPhysScene runs rigid-body PST_Sync at 30 Hz with exact accumulated dt",
            addr: ark_server_abi::offsets::PHYS_TICK_SCENE,
            prologue: Prologue(ark_server_abi::offsets::PHYS_TICK_SCENE_PROLOGUE),
            replacement: cpu_wave12::phys_tick_scene as *const () as usize,
            original: &cpu_wave12::PHYS_TICK_SCENE_ORIG,
        },
        Fix {
            name: "FPhysScene::EndFrame skips ProcessPhysScene on skipped PST_Sync frames",
            addr: ark_server_abi::offsets::PHYS_END_FRAME,
            prologue: Prologue(ark_server_abi::offsets::PHYS_END_FRAME_PROLOGUE),
            replacement: cpu_wave12::phys_end_frame as *const () as usize,
            original: &cpu_wave12::PHYS_END_FRAME_ORIG,
        },
        Fix {
            name: "FEventPThread::Wait widens idle OnlineAsyncTaskManager/FMessageBus 1ms polls to 25ms",
            addr: ark_server_abi::offsets::FEVENT_WAIT,
            prologue: Prologue(ark_server_abi::offsets::FEVENT_WAIT_PROLOGUE),
            replacement: cpu_wave12::fevent_wait as *const () as usize,
            original: &cpu_wave12::FEVENT_WAIT_ORIG,
        },
        Fix {
            name: "URCONServer::Tick polls idle listen socket at 10 Hz instead of 120 Hz (active clients full rate)",
            addr: ark_server_abi::offsets::RCON_SERVER_TICK,
            prologue: Prologue(ark_server_abi::offsets::RCON_SERVER_TICK_PROLOGUE),
            replacement: cpu_wave14::fast_rcon_tick as *const () as usize,
            original: &cpu_wave14::RCON_TICK_ORIG,
        },
        Fix {
            name: "ANPCZoneManager::UpdateZone normalizes GameMode::Tick zone cadence to stock 30 Hz",
            addr: ark_server_abi::offsets::UPDATE_ZONE,
            prologue: Prologue(ark_server_abi::offsets::UPDATE_ZONE_PROLOGUE),
            replacement: cpu_wave14::fast_update_zone as *const () as usize,
            original: &cpu_wave14::UPDATE_ZONE_ORIG,
        },
        Fix {
            name: "APrimalCharacter::TagFriendlyStructures normalizes GameMode::Tick cadence to stock 30 Hz",
            addr: ark_server_abi::offsets::TAG_FRIENDLY_STRUCTURES,
            prologue: Prologue(ark_server_abi::offsets::TAG_FRIENDLY_STRUCTURES_PROLOGUE),
            replacement: cpu_wave14::fast_tag_friendly_structures as *const () as usize,
            original: &cpu_wave14::TAG_FRIENDLY_ORIG,
        },
        Fix {
            name: "AActor::ThrottledTick normalizes GameState::Tick cadence to stock 30 Hz",
            addr: ark_server_abi::offsets::ACTOR_THROTTLED_TICK,
            prologue: Prologue(ark_server_abi::offsets::ACTOR_THROTTLED_TICK_PROLOGUE),
            replacement: cpu_wave14::fast_throttled_tick as *const () as usize,
            original: &cpu_wave14::THROTTLED_TICK_ORIG,
        },
        Fix {
            name: "AActor::PerformanceThrottledTick skips empty stubs and fixes quadratic 10/dt 120 Hz inflation",
            addr: ark_server_abi::offsets::ACTOR_PERF_THROTTLED_TICK,
            prologue: Prologue(ark_server_abi::offsets::ACTOR_PERF_THROTTLED_TICK_PROLOGUE),
            replacement: cpu_wave14::fast_perf_throttled_tick as *const () as usize,
            original: &cpu_wave14::PERF_THROTTLED_TICK_ORIG,
        },
        Fix {
            name: "AWorldSettings::Tick normalizes stasis timeout sweeps to stock 30 Hz with exact accumulated dt",
            addr: ark_server_abi::offsets::WORLD_SETTINGS_TICK,
            prologue: Prologue(ark_server_abi::offsets::WORLD_SETTINGS_TICK_PROLOGUE),
            replacement: cpu_wave17::fast_world_settings_tick as *const () as usize,
            original: &cpu_wave17::WORLD_SETTINGS_TICK_ORIG,
        },
        Fix {
            name: "AShooterGameState::Tick runs at stock 30 Hz with exact dt (16x fewer PerformanceThrottledActors DRAM misses)",
            addr: ark_server_abi::offsets::SHOOTER_GAME_STATE_TICK,
            prologue: Prologue(ark_server_abi::offsets::SHOOTER_GAME_STATE_TICK_PROLOGUE),
            replacement: cpu_wave17::fast_game_state_tick as *const () as usize,
            original: &cpu_wave17::GAME_STATE_TICK_ORIG,
        },
        Fix {
            name: "AShooterGameSession::Tick polls idle session queues at 10 Hz (instant 120 Hz when non-empty)",
            addr: ark_server_abi::offsets::SESSION_TICK_ADDR,
            prologue: Prologue(ark_server_abi::offsets::SESSION_TICK_PROLOGUE),
            replacement: cpu_wave17::fast_game_session_tick as *const () as usize,
            original: &cpu_wave17::GAME_SESSION_TICK_ORIG,
        },
        Fix {
            name: "UWorld::ProcessLevelStreamingVolumes runs per-tick streaming volume checks at 15 Hz",
            addr: ark_server_abi::offsets::PROCESS_LEVEL_STREAMING_VOLUMES,
            prologue: Prologue(ark_server_abi::offsets::PROCESS_LEVEL_STREAMING_VOLUMES_PROLOGUE),
            replacement: cpu_wave17::fast_process_streaming_volumes as *const () as usize,
            original: &cpu_wave17::STREAMING_VOLUMES_ORIG,
        },
        Fix {
            name: "ADayCycleManager::Tick runs at stock 30 Hz with exact accumulated dt",
            addr: ark_server_abi::offsets::DAY_CYCLE_MANAGER_TICK,
            prologue: Prologue(ark_server_abi::offsets::DAY_CYCLE_MANAGER_TICK_PROLOGUE),
            replacement: cpu_wave17::fast_day_cycle_tick as *const () as usize,
            original: &cpu_wave17::DAY_CYCLE_TICK_ORIG,
        },
        Fix {
            name: "UWorld::RemoveActor uses reverse scan on Level->Actors and NetworkActors",
            addr: ark_server_abi::offsets::WORLD_REMOVE_ACTOR,
            prologue: Prologue(ark_server_abi::offsets::WORLD_REMOVE_ACTOR_PROLOGUE),
            replacement: cpu_wave21::fast_world_remove_actor as *const () as usize,
            original: &cpu_wave21::WORLD_REMOVE_ACTOR_ORIG,
        },
        Fix {
            name: "USceneComponent::UpdatePhysicsVolume uses L1 AABB pre-index over non-default PhysicsVolumes",
            addr: ark_server_abi::offsets::UPDATE_PHYSICS_VOLUME,
            prologue: Prologue(ark_server_abi::offsets::UPDATE_PHYSICS_VOLUME_PROLOGUE),
            replacement: cpu_wave23::fast_update_physics_volume as *const () as usize,
            original: &cpu_wave23::UPDATE_PHYSICS_VOLUME_ORIG,
        },
        Fix {
            name: "APrimalCharacter::CheckIsInUnderwaterBase uses L1 Tek Vacuum Compartment AABB pre-index",
            addr: ark_server_abi::offsets::PRIMAL_CHAR_CHECK_UNDERWATER_BASE,
            prologue: Prologue(ark_server_abi::offsets::PRIMAL_CHAR_CHECK_UNDERWATER_BASE_PROLOGUE),
            replacement: cpu_wave23::fast_check_underwater_base as *const () as usize,
            original: &cpu_wave23::CHECK_UNDERWATER_BASE_ORIG,
        },
        Fix {
            name: "IsPointInsidePrimalShip uses L1 APrimalShip AABB pre-index instead of per-tick PhysX sphere overlap",
            addr: ark_server_abi::offsets::CHECK_POINT_IN_PRIMAL_SHIP,
            prologue: Prologue(ark_server_abi::offsets::CHECK_POINT_IN_PRIMAL_SHIP_PROLOGUE),
            replacement: cpu_wave23::fast_check_point_in_primal_ship as *const () as usize,
            original: &cpu_wave23::CHECK_PRIMAL_SHIP_ORIG,
        },
        Fix {
            name: "FUnixPlatformTime::UpdateCPUTime samples clock_gettime/getrusage at 2 Hz instead of 120 Hz",
            addr: ark_server_abi::offsets::UNIX_UPDATE_CPU_TIME,
            prologue: Prologue(ark_server_abi::offsets::UNIX_UPDATE_CPU_TIME_PROLOGUE),
            replacement: cpu_wave23::fast_update_cpu_time as *const () as usize,
            original: &cpu_wave23::UPDATE_CPU_TIME_ORIG,
        },
        Fix {
            name: "FUnixPlatformMisc::NumberOfCoresIncludingHyperthreads caches CPU affinity count",
            addr: ark_server_abi::offsets::UNIX_NUM_CORES_HT,
            prologue: Prologue(ark_server_abi::offsets::UNIX_NUM_CORES_HT_PROLOGUE),
            replacement: cpu_wave23::fast_num_cores_ht as *const () as usize,
            original: &cpu_wave23::NUM_CORES_HT_ORIG,
        },
    ]
}

pub(crate) fn activate_with_host(host_ptr: *const ArkfixHostV1) -> (u32, u32) {
    hotswap::set_current_host(host_ptr);
    refresh_gt_frame_mask();
    let mut hooks_ok = 0u32;
    for f in fixes() {
        match unsafe { attach_hook(f.addr, &f.prologue, f.replacement, f.original) } {
            Ok(()) => {
                hooks_ok += 1;
                if f.addr == 0xf4e8c0 {
                    stasis::mark_stasis_hook_active();
                }
                eprintln!("arkfix: {}", f.name);
            }
            Err(e) => eprintln!("arkfix: skipped \"{}\": {e}", f.name),
        }
    }
    match unsafe {
        attach_hook_rel32(
            0x1cd57b0,
            &Prologue(&[0x41, 0x56, 0x53, 0x85, 0xd2, 0x0f, 0x84, 0x68, 0x01, 0x00, 0x00]),
            7,
            find_func::find_function_by_name as *const () as usize,
            &find_func::FIND_FUNC_ORIG,
        )
    } {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: UClass::FindFunctionByName uses wait-free flattened dispatch table");
        }
        Err(e) => eprintln!("arkfix: skipped FindFunctionByName: {e}"),
    }
    match unsafe { attach_hook_replace(0x22b63c0, &[0x55, 0x48, 0x89, 0xe5, 0xeb, 0x2b], platform::rt_heartbeat_run as *const () as usize) } {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: RTHeartBeat sleeps 250 ms instead of spinning on headless server");
        }
        Err(e) => eprintln!("arkfix: skipped RTHeartBeat: {e}"),
    }
    match unsafe { platform::install_fast_gettid((*host_ptr).real_syscall) } {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: syscall(SYS_gettid) cached in TLS across all 53 engine call sites");
        }
        Err(e) => eprintln!("arkfix: skipped fast gettid: {e}"),
    }
    match unstasis::install() {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: AWorldSettings::Tick unstasis sweep skips dead entries instead of crashing");
        }
        Err(e) => eprintln!("arkfix: skipped unstasis sweep guard: {e}"),
    }
    match cpu_wave19::install_movie_scene_guard() {
        Ok(()) => {
            hooks_ok += 1;
            eprintln!("arkfix: UWorld::Tick ActiveRuntimeMovieScenePlayers 272-level scan probes at 4 Hz when idle");
        }
        Err(e) => eprintln!("arkfix: skipped movie scene level-scan guard: {e}"),
    }
    let taps_ok = taps::install();
    hooks_ok += stock_cadence::install();
    hooks_ok += save::install();
    hooks_ok += loadfix::install();
    hooks_ok += ram::activate();
    hooks_ok += netfast::install();
    hooks_ok += physx_bitmaps::install();
    hooks_ok += timer_index::install();
    hooks_ok += buff_name::install();
    hooks_ok += friends_gate::install();
    match unsafe { platform::install_ansi_threadsafe() } {
        Ok(()) => eprintln!("arkfix: FMallocAnsi marked thread-safe (skips global FMallocThreadSafeProxy mutex)"),
        Err(e) => eprintln!("arkfix: skipped FMallocAnsi thread-safe patch: {e}"),
    }
    (hooks_ok, taps_ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_activate_v1(host_ptr: *const ArkfixHostV1, out_hooks: *mut u32, out_taps: *mut u32) -> i32 {
    if host_ptr.is_null() || unsafe { (*host_ptr).abi_version } != HOST_ABI_V1 {
        return -1;
    }
    let (h, t) = activate_with_host(host_ptr);
    if !out_hooks.is_null() {
        unsafe { *out_hooks = h };
    }
    if !out_taps.is_null() {
        unsafe { *out_taps = t };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_deactivate_v1() {
    // First: the exe's recvfrom/sendto GOT slots must stop pointing into this generation.
    netrec::deactivate();
    netfast::deactivate();
    difftest::deactivate();
    bootprof::deactivate_runtime();
    stasis_timers::flush_parked_timers();
    timer_index::deactivate();
    save::deactivate();
    loadfix::deactivate();
    ram::deactivate();
    friends_gate::deactivate();
}

extern "C" fn install() {
    if !is_server() {
        return;
    }
    // If gen 1 is already the LD_PRELOAD host, its arkfix_host_v1() returns non-null; stay inert
    // and wait for arkfix_activate_v1.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_host_v1".as_ptr()) };
    if !sym.is_null() {
        let get_host: extern "C" fn() -> *const ArkfixHostV1 = unsafe { std::mem::transmute(sym) };
        if !get_host().is_null() {
            return;
        }
    }
    if let Some(m) = std::env::var("ARKFIX_MASK")
        .ok()
        .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
    {
        arkfix_mask.store(m, Ordering::Relaxed);
        eprintln!("arkfix: ARKFIX_MASK={m:x}");
    }
    crashlog::install();
    ram::init_gen1();
    bootprof::start_if_enabled();
    handover::init();
    hotswap::init_host_and_activate();
    // Last: every hook is in, so a function arkfix patched is never given an INT3 (testmaps only).
    ark_server_abi::coverage::arm_if_requested(crashlog::real_sigaction());
}

#[used]
#[unsafe(link_section = ".init_array")]
static INSTALL: extern "C" fn() = install;
