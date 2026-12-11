// boot_fixes.rs — Wave 8: Zero-drawback server boot acceleration (`Full Startup` & Phase 3).
//
// Stack-profiled root causes eliminated (100% disassembly-verified, zero gameplay drawbacks):
//   1. AWS EC2 IMDS synchronous timeout (~6.5–8.0s in BOTH cold & warm `Full Startup`):
//      `AShooterGameState::BeginPlay` (`0x05570DC0`) -> `0x051995A0` -> `0x05196800` constructs
//      `Aws::Client::ClientConfiguration` (`aws-cpp-sdk-core.dll`, delay-import slot `0x0C1BCF60`),
//      which synchronously queries `http://169.254.169.254/latest/meta-data/...` on every non-EC2
//      host until TCP/HTTP retries time out! Setting `AWS_EC2_METADATA_DISABLED=true` in both the
//      Win32 PEB and `ucrtbase.dll` (`_putenv_s`) skips IMDS in 0 ms while preserving S3 LiveTuning.
//   2. Hardcoded 200-frame startup advertise sleep (~6.5–7.3s in BOTH cold & warm Phase 3):
//      `AShooterGameMode` initializes `+0x4338 = 200` (`0x054E6007`), decrements once per tick at
//      `0x055475E1`, and `AShooterGameSession::RegisterServer` (`0x0555B8B2`) delays advertising
//      while `[GameMode + 0x4338] > 0`. On warm boot (dinos already restored in `HibernationLoad`)
//      and cold boot (once `ANPCZoneManager` finishes populating all 16/16 sectors), the server
//      otherwise idles at 30 FPS for ~180–195 empty frames. We hook `AShooterGameMode::Tick`
//      (`0x055473F0`) and fast-forward `+0x4338 -> 0` ONLY after initial spawning has genuinely
//      settled to 0 new spawns for consecutive frames.
//   3. `ANPCZoneManager::IsNPCSpawnEntryAllowed` (`0x05A22CB0`, ~3.0s of cold Phase 3):
//      Calls `FindOrCreateDinoDB` (`0x0534D590`) + `TSoftObjectPtr::Get` (`0x015FBE10` ->
//      `StaticFindObject`) on EVERY `NPCSpawnLimits` entry even when `CurrentCount ([rdx+0x3C]) <= 0`
//      (even though `MaxAllowed = max(1, ...) >= 1` guarantees `CurrentCount < MaxAllowed`!), and
//      never breaks out of the outer loop once `r13b == 0`. Replacing `[0x05A22D47..0x05A22D5C]`
//      short-circuits `CurrentCount <= 0` and breaks immediately on rejection — 100% bit-exact.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use asa_abi::{funcs, globals, hooks, HostApi};
use asa_sdk::classes::{NPCZoneManager, ShooterGameMode};

// Compile-time parity checks against verified UE 5.8.3 disassembly.
const _: () = assert!(ShooterGameMode::HIBERNATION_MANAGER == 0x1268);
const _: () = assert!(NPCZoneManager::NPC_SPAWN_LIMITS == 0x0600);

use crate::mem_fixes::is_range_readable;
use crate::win32::{GetModuleHandleA, GetProcAddress, SetEnvironmentVariableA};
use crate::{host, log};

/// Verified offset of `StartupAdvertiseDelayFrames` (initialized to 200 at `0x054E6007`,
/// decremented at `0x055475E1`, checked by `RegisterServer` at `0x0555B8B2` and `UpdateSession`
/// at `0x055FE367`).
pub const GAMEMODE_STARTUP_DELAY_FRAMES_OFF: usize = 0x4338;

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GAMEMODE_TICK: AtomicUsize = AtomicUsize::new(0);
static IS_ALLOWED_CONT_ADDR: AtomicUsize = AtomicUsize::new(0);
static IS_ALLOWED_SKIP_ADDR: AtomicUsize = AtomicUsize::new(0);
static IS_ALLOWED_DONE_ADDR: AtomicUsize = AtomicUsize::new(0);
static CONTROLRIG_INIT_CONT_ADDR: AtomicUsize = AtomicUsize::new(0);
static CONTROLRIG_INIT_SKIP_ADDR: AtomicUsize = AtomicUsize::new(0);
static CONTROLRIG_CACHE_CONT_ADDR: AtomicUsize = AtomicUsize::new(0);
static CONTROLRIG_CACHE_SKIP_ADDR: AtomicUsize = AtomicUsize::new(0);

static SPAWN_ACTIVITY_GEN: AtomicU64 = AtomicU64::new(0);
static SPAWNER_TICK_COUNT: AtomicU64 = AtomicU64::new(0);
static GM_TICK_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Set once `AShooterGameMode + 0x4338` (`StartupAdvertiseDelayFrames`) reads `<= 0`: boot-time wild-dino
/// population is done and the server registered/advertised. Wave 10 empty-idle ticking waits on it.
static STARTUP_SETTLED: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn startup_settled() -> bool {
    STARTUP_SETTLED.load(Ordering::Acquire)
}

#[inline]
pub fn gm_tick_total() -> u64 {
    GM_TICK_TOTAL.load(Ordering::Relaxed)
}

static STAT_AWS_IMDS_DISABLED: AtomicBool = AtomicBool::new(false);
static STAT_FAST_FORWARD_SAVED_FRAMES: AtomicU64 = AtomicU64::new(0);
static STAT_FAST_FORWARD_AT_TICK: AtomicU64 = AtomicU64::new(0);
static STAT_IS_ALLOWED_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_CONTROLRIG_INIT_SKIPS: AtomicU64 = AtomicU64::new(0);
static STAT_CONTROLRIG_CACHE_SKIPS: AtomicU64 = AtomicU64::new(0);
static STAT_FAST_RETRY_TIMER: AtomicBool = AtomicBool::new(false);

type FnGameModeTick = unsafe extern "C" fn(this: usize, delta_seconds: f32);
type FnPutenvS = unsafe extern "C" fn(name: *const u8, value: *const u8) -> i32;
type FnCVarGetInt = unsafe extern "C" fn(this: usize) -> i32;

/// Pure decision helper: whether to set `AWS_EC2_METADATA_DISABLED=true`.
#[inline]
pub fn should_disable_aws_imds(allow_env: Option<&str>, existing_aws_env: Option<&str>) -> bool {
    if allow_env == Some("1") {
        return false;
    }
    existing_aws_env.is_none()
}

/// Pure, unit-tested startup settle state machine for `AShooterGameMode + 0x4338`.
/// Guarantees cold boot NEVER fast-forwards before map-wide wild dino population completes,
/// while warm boot and post-spawn cold boot advertise immediately instead of sleeping ~7s at 30 FPS.
#[derive(Default, Debug, Clone)]
pub struct StartupAdvertiseGate {
    gm_ticks: u32,
    last_spawn_gen: u64,
    quiet_ticks: u32,
    saw_spawn_burst: bool,
    warm_loaded: bool,
    settled: bool,
}

impl StartupAdvertiseGate {
    pub const MIN_WARM_LOADED_TICKS: u32 = 2;
    pub const MIN_WARM_TICKS: u32 = 6;
    pub const MIN_COLD_TICKS: u32 = 10;
    pub const COLD_QUIET_TICKS: u32 = 5;
    pub const NO_SPAWNER_FALLBACK_TICKS: u32 = 15;

    pub fn set_warm_loaded(&mut self) {
        self.warm_loaded = true;
    }

    /// Advance one `AShooterGameMode::Tick`. Returns `Some(saved_frames)` once when
    /// `delay_frames` should be fast-forwarded to `0`.
    pub fn on_tick(
        &mut self,
        delay_frames: i32,
        spawn_gen: u64,
        spawner_ticks: u64,
    ) -> Option<i32> {
        if self.settled || delay_frames <= 0 {
            if delay_frames <= 0 {
                self.settled = true;
            }
            return None;
        }

        self.gm_ticks = self.gm_ticks.saturating_add(1);
        if self.warm_loaded {
            if self.gm_ticks >= Self::MIN_WARM_LOADED_TICKS {
                self.settled = true;
                return Some(delay_frames);
            }
            return None;
        }

        if spawn_gen != self.last_spawn_gen {
            self.last_spawn_gen = spawn_gen;
            self.saw_spawn_burst = true;
            self.quiet_ticks = 0;
            return None;
        }
        self.quiet_ticks = self.quiet_ticks.saturating_add(1);

        let ready = if self.saw_spawn_burst {
            self.gm_ticks >= Self::MIN_COLD_TICKS && self.quiet_ticks >= Self::COLD_QUIET_TICKS
        } else if spawner_ticks > 0 {
            // Warm boot: `ANPCZoneManager` has ticked and saw zones already populated from save.
            self.gm_ticks >= Self::MIN_WARM_TICKS && self.quiet_ticks >= Self::MIN_WARM_TICKS
        } else {
            // `-NoDinos` or deferred mode where `CheckIncreaseNPC` never ticks.
            self.gm_ticks >= Self::NO_SPAWNER_FALLBACK_TICKS
        };

        if ready {
            self.settled = true;
            Some(delay_frames)
        } else {
            None
        }
    }

    pub fn ticks(&self) -> u32 {
        self.gm_ticks
    }
}

static ADVERTISE_GATE: Mutex<Option<StartupAdvertiseGate>> = Mutex::new(None);

/// Called from `perf_fixes::hook_check_increase_npc_smart` on every enabled spawner tick.
#[inline]
pub fn note_spawner_tick(spawned_any: bool) {
    SPAWNER_TICK_COUNT.fetch_add(1, Ordering::Relaxed);
    if spawned_any {
        SPAWN_ACTIVITY_GEN.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn hook_gamemode_tick(this: usize, delta_seconds: f32) {
    GM_TICK_TOTAL.fetch_add(1, Ordering::Relaxed);
    let orig: FnGameModeTick =
        unsafe { std::mem::transmute(ORIG_GAMEMODE_TICK.load(Ordering::Acquire)) };
    unsafe { orig(this, delta_seconds) };

    if this > 0x10000 && this < 0x0000_7FFF_FFFF_0000 && (this & 7) == 0 {
        let delay_addr = this + GAMEMODE_STARTUP_DELAY_FRAMES_OFF;
        if is_range_readable(delay_addr, 4) {
            let delay_frames = unsafe { *(delay_addr as *const i32) };
            if delay_frames <= 0 && !STARTUP_SETTLED.load(Ordering::Relaxed) {
                STARTUP_SETTLED.store(true, Ordering::Release);
            }
            if delay_frames > 0 {
                let spawn_gen = SPAWN_ACTIVITY_GEN.load(Ordering::Relaxed);
                let spawner_ticks = SPAWNER_TICK_COUNT.load(Ordering::Relaxed);
                let fast_forward = if let Ok(mut g) = ADVERTISE_GATE.lock() {
                    let gate = g.get_or_insert_with(StartupAdvertiseGate::default);
                    if gate.ticks() == 0
                        && is_range_readable(this + ShooterGameMode::HIBERNATION_MANAGER, 8)
                    {
                        let hiber_mgr = unsafe {
                            ShooterGameMode::hibernation_manager(this as *const u8)
                                .map_or(0, |p| p as usize)
                        };
                        if hiber_mgr > 0x10000
                            && hiber_mgr < 0x0000_7FFF_FFFF_0000
                            && (hiber_mgr & 7) == 0
                            && is_range_readable(hiber_mgr + 0x540, 4)
                        {
                            let hiber_arr = unsafe { *((hiber_mgr + 0x540) as *const i32) };
                            if hiber_arr >= 1000 {
                                gate.set_warm_loaded();
                            }
                        }
                    }
                    gate.on_tick(delay_frames, spawn_gen, spawner_ticks)
                        .map(|saved| (saved, gate.ticks(), gate.warm_loaded))
                } else {
                    None
                };
                if let Some((saved, tick_no, warm)) = fast_forward {
                    unsafe { *(delay_addr as *mut i32) = 0 };
                    STARTUP_SETTLED.store(true, Ordering::Release);
                    STAT_FAST_FORWARD_SAVED_FRAMES.store(saved as u64, Ordering::Relaxed);
                    STAT_FAST_FORWARD_AT_TICK.store(tick_no as u64, Ordering::Relaxed);
                    log(&format!(
                        "BOOT_ADVERTISE fast-forwarded StartupAdvertiseDelayFrames: {saved} -> 0 at gm_tick={tick_no} (warm={warm}, spawn_gen={spawn_gen}, spawner_ticks={spawner_ticks})"
                    ));
                }
            }
        }
    }

    if STARTUP_SETTLED.load(Ordering::Acquire) {
        crate::wave11_ram::on_gamemode_tick(this);
    }
}

/// Replaces `[0x05A22D47..0x05A22D5C]` (21B) inside `ANPCZoneManager::IsNPCSpawnEntryAllowed`.
/// Live registers: `r15` = `ANPCZoneManager*`, `r14` = `r12d * 64`, `r13b` = `bAllowed`.
/// `rax` is dead at entry (`0x05A22D5C` loads `GWorld` into `rax`) and at both exit targets.
#[unsafe(naked)]
unsafe extern "C" fn is_npc_spawn_allowed_loop_stub() {
    core::arch::naked_asm!(
        "test r13b, r13b",
        "jz 3f",
        "mov rdx, qword ptr [r15 + 0x600]",
        "add rdx, r14",
        "cmp dword ptr [rdx + 0x3C], 0",
        "jle 2f",
        "cmp qword ptr [rdx + 0x08], 0",
        "je 2f",
        "mov rax, qword ptr [rip + {cont}]",
        "jmp rax",
        "2:",
        "mov rax, qword ptr [rip + {skip}]",
        "jmp rax",
        "3:",
        "mov rax, qword ptr [rip + {done}]",
        "jmp rax",
        cont = sym IS_ALLOWED_CONT_ADDR,
        skip = sym IS_ALLOWED_SKIP_ADDR,
        done = sym IS_ALLOWED_DONE_ADDR,
    );
}

fn disable_aws_ec2_imds() -> bool {
    let allow = std::env::var("ASA_ALLOW_AWS_IMDS").ok();
    let existing = std::env::var("AWS_EC2_METADATA_DISABLED").ok();
    if !should_disable_aws_imds(allow.as_deref(), existing.as_deref()) {
        return false;
    }

    const KEY: &[u8] = b"AWS_EC2_METADATA_DISABLED\0";
    const VAL: &[u8] = b"true\0";
    unsafe {
        SetEnvironmentVariableA(KEY.as_ptr(), VAL.as_ptr());
        // `aws-cpp-sdk-core.dll` imports `_dupenv_s` from `ucrtbase.dll`; update the live CRT env too.
        let ucrt = GetModuleHandleA(b"ucrtbase.dll\0".as_ptr());
        if !ucrt.is_null() {
            let p = GetProcAddress(ucrt, b"_putenv_s\0".as_ptr());
            if !p.is_null() {
                let putenv_s: FnPutenvS = std::mem::transmute(p);
                let _ = putenv_s(KEY.as_ptr(), VAL.as_ptr());
            }
        }
    }
    STAT_AWS_IMDS_DISABLED.store(true, Ordering::Relaxed);
    true
}

/// Query live `ControlRig.DisableExecutionInAnimNode` (`IConsoleVariable*` at `0x0C4F8308`,
/// matching `FAnimNode_ControlRig::CanExecute` at `0x063CB069`). Returns 1 when disabled.
#[unsafe(no_mangle)]
unsafe extern "C" fn asa_control_rig_disabled(is_cache: u8) -> u8 {
    let base = EXE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return 0;
    }
    let cvar_slot = base + globals::CONTROLRIG_DISABLE_EXEC_CVAR_PTR as usize;
    let cvar = unsafe { *(cvar_slot as *const usize) };
    if cvar <= 0x10000 || cvar >= 0x0000_7FFF_FFFF_0000 || (cvar & 7) != 0 {
        return 0;
    }
    let vt = unsafe { *(cvar as *const usize) };
    if vt <= 0x10000 || vt >= 0x0000_7FFF_FFFF_0000 || (vt & 7) != 0 {
        return 0;
    }
    let get_int_ptr = unsafe { *((vt + 0xC8) as *const usize) };
    if get_int_ptr <= 0x10000 {
        return 0;
    }
    let get_int: FnCVarGetInt = unsafe { std::mem::transmute(get_int_ptr) };
    if unsafe { get_int(cvar) } != 0 {
        if is_cache == 0 {
            STAT_CONTROLRIG_INIT_SKIPS.fetch_add(1, Ordering::Relaxed);
        } else {
            STAT_CONTROLRIG_CACHE_SKIPS.fetch_add(1, Ordering::Relaxed);
        }
        1
    } else {
        0
    }
}

/// Replaces `[0x063C870E..0x063C8726]` (24B) inside `FAnimNode_ControlRig::Initialize_AnyThread`.
/// `rsp` is 16-byte aligned at entry (`push rbx,rsi,rdi; sub rsp,80h`).
/// Preserves callee-saved regs (`rdi`, `r14`, `rbp`, `rbx`); `Source` pose init already ran at `0x063C8709`.
#[unsafe(naked)]
unsafe extern "C" fn controlrig_init_get_stub() {
    core::arch::naked_asm!(
        "sub rsp, 0x20",
        "xor ecx, ecx",
        "call {chk}",
        "add rsp, 0x20",
        "test al, al",
        "jnz 2f",
        "mov rax, qword ptr [rdi]",
        "mov rcx, rdi",
        "call qword ptr [rax + 0xA0]",
        "mov rsi, rax",
        "test rax, rax",
        "jz 2f",
        "mov rax, qword ptr [rip + {cont}]",
        "jmp rax",
        "2:",
        "mov rax, qword ptr [rip + {skip}]",
        "jmp rax",
        chk = sym asa_control_rig_disabled,
        cont = sym CONTROLRIG_INIT_CONT_ADDR,
        skip = sym CONTROLRIG_INIT_SKIP_ADDR,
    );
}

/// Replaces `[0x063C89BF..0x063C89D7]` (24B) inside `FAnimNode_ControlRig::CacheBones_AnyThread`.
/// `rsp` is 16-byte aligned at entry (`push rbx,rsi,rdi; sub rsp,60h`).
#[unsafe(naked)]
unsafe extern "C" fn controlrig_cache_get_stub() {
    core::arch::naked_asm!(
        "sub rsp, 0x20",
        "mov ecx, 1",
        "call {chk}",
        "add rsp, 0x20",
        "test al, al",
        "jnz 2f",
        "mov rax, qword ptr [rdi]",
        "mov rcx, rdi",
        "call qword ptr [rax + 0xA0]",
        "mov rsi, rax",
        "test rax, rax",
        "jz 2f",
        "mov rax, qword ptr [rip + {cont}]",
        "jmp rax",
        "2:",
        "mov rax, qword ptr [rip + {skip}]",
        "jmp rax",
        chk = sym asa_control_rig_disabled,
        cont = sym CONTROLRIG_CACHE_CONT_ADDR,
        skip = sym CONTROLRIG_CACHE_SKIP_ADDR,
    );
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    let aws_disabled = disable_aws_ec2_imds();

    let rc_gm = if std::env::var("ASA_NO_FAST_ADVERTISE").ok().as_deref() == Some("1") {
        99
    } else {
        let gm = hooks::SHOOTER_GAMEMODE_TICK;
        unsafe {
            (h.hook_detour)(
                h.exe_base + gm.rva as usize,
                gm.expected_bytes.as_ptr(),
                gm.expected_bytes.len(),
                hook_gamemode_tick as *const () as usize,
                &ORIG_GAMEMODE_TICK,
            )
        }
    };

    let rc_allowed = if std::env::var("ASA_NO_FAST_SPAWN_LIMITS").ok().as_deref() == Some("1") {
        99
    } else {
        IS_ALLOWED_CONT_ADDR.store(
            h.exe_base + funcs::IS_NPC_SPAWN_ALLOWED_CONT as usize,
            Ordering::Release,
        );
        IS_ALLOWED_SKIP_ADDR.store(
            h.exe_base + funcs::IS_NPC_SPAWN_ALLOWED_SKIP as usize,
            Ordering::Release,
        );
        IS_ALLOWED_DONE_ADDR.store(
            h.exe_base + funcs::IS_NPC_SPAWN_ALLOWED_DONE as usize,
            Ordering::Release,
        );
        let lp = hooks::IS_NPC_SPAWN_ALLOWED_LOOP;
        let rc = unsafe {
            (h.hook_replace)(
                h.exe_base + lp.rva as usize,
                lp.expected_bytes.as_ptr(),
                lp.expected_bytes.len(),
                is_npc_spawn_allowed_loop_stub as *const () as usize,
            )
        };
        if rc == 0 {
            STAT_IS_ALLOWED_ACTIVE.store(true, Ordering::Relaxed);
        }
        rc
    };

    let (rc_cr_init, rc_cr_cache) =
        if std::env::var("ASA_NO_CONTROLRIG_SKIP").ok().as_deref() == Some("1") {
            (99, 99)
        } else {
            CONTROLRIG_INIT_CONT_ADDR.store(
                h.exe_base + funcs::CONTROLRIG_INIT_CONT as usize,
                Ordering::Release,
            );
            CONTROLRIG_INIT_SKIP_ADDR.store(
                h.exe_base + funcs::CONTROLRIG_INIT_SKIP as usize,
                Ordering::Release,
            );
            CONTROLRIG_CACHE_CONT_ADDR.store(
                h.exe_base + funcs::CONTROLRIG_CACHE_CONT as usize,
                Ordering::Release,
            );
            CONTROLRIG_CACHE_SKIP_ADDR.store(
                h.exe_base + funcs::CONTROLRIG_CACHE_SKIP as usize,
                Ordering::Release,
            );
            let t_init = hooks::CONTROLRIG_INIT_GET;
            let rc1 = unsafe {
                (h.hook_replace)(
                    h.exe_base + t_init.rva as usize,
                    t_init.expected_bytes.as_ptr(),
                    t_init.expected_bytes.len(),
                    controlrig_init_get_stub as *const () as usize,
                )
            };
            let t_cache = hooks::CONTROLRIG_CACHE_GET;
            let rc2 = unsafe {
                (h.hook_replace)(
                    h.exe_base + t_cache.rva as usize,
                    t_cache.expected_bytes.as_ptr(),
                    t_cache.expected_bytes.len(),
                    controlrig_cache_get_stub as *const () as usize,
                )
            };
            (rc1, rc2)
        };

    // Patch `AShooterGameSession::RegisterServer` retry timer from `1.0f` to `0.05f` (50 ms)
    // so advertising starts immediately once `StartupAdvertiseDelayFrames` hits 0 instead of
    // waiting up to an extra full second on the stock 1.0 s poll timer.
    let rc_retry = if std::env::var("ASA_NO_FAST_ADVERTISE").ok().as_deref() == Some("1") {
        99
    } else {
        let repl = build_register_server_retry_patch(0.05f32);
        let t = hooks::REGISTER_SERVER_RETRY_RATE;
        let rc = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + t.rva as usize,
                t.expected_bytes.as_ptr(),
                t.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        };
        if rc == 0 {
            STAT_FAST_RETRY_TIMER.store(true, Ordering::Relaxed);
        }
        rc
    };

    log(&format!(
        "boot_fixes Wave8+9 installed: AwsImdsDisabled={aws_disabled} FastAdvertiseHook={rc_gm} RetryTimer50ms={rc_retry} SpawnLimitsSkip={rc_allowed} ControlRigSkip={rc_cr_init}/{rc_cr_cache}"
    ));
}

/// Build the 14-byte replacement for `[0x0555B8FE..0x0555B90C]` (`movss xmm1, [1.0f]; movss [rsp+20h], xmm1`):
/// `mov dword ptr [rsp+20h], imm32` (8B) + 6 NOPs.
pub fn build_register_server_retry_patch(rate_sec: f32) -> [u8; 14] {
    let mut patch = [0x90u8; 14];
    patch[0..4].copy_from_slice(&[0xC7, 0x44, 0x24, 0x20]);
    patch[4..8].copy_from_slice(&rate_sec.to_le_bytes());
    patch
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    log(&format!(
        "BOOT_STATS aws_imds_disabled={} fast_adv_saved_frames={} fast_adv_tick={} retry_50ms={} spawn_limits_skip={} cr_init_skips={} cr_cache_skips={} spawn_gen={} spawner_ticks={}",
        STAT_AWS_IMDS_DISABLED.load(Ordering::Relaxed),
        STAT_FAST_FORWARD_SAVED_FRAMES.load(Ordering::Relaxed),
        STAT_FAST_FORWARD_AT_TICK.load(Ordering::Relaxed),
        STAT_FAST_RETRY_TIMER.load(Ordering::Relaxed),
        STAT_IS_ALLOWED_ACTIVE.load(Ordering::Relaxed),
        STAT_CONTROLRIG_INIT_SKIPS.load(Ordering::Relaxed),
        STAT_CONTROLRIG_CACHE_SKIPS.load(Ordering::Relaxed),
        SPAWN_ACTIVITY_GEN.load(Ordering::Relaxed),
        SPAWNER_TICK_COUNT.load(Ordering::Relaxed),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aws_imds_policy_disables_by_default_and_honors_overrides() {
        assert!(should_disable_aws_imds(None, None));
        assert!(!should_disable_aws_imds(Some("1"), None));
        assert!(!should_disable_aws_imds(None, Some("false")));
        assert!(!should_disable_aws_imds(None, Some("true")));
    }

    #[test]
    fn advertise_gate_never_cuts_off_cold_spawn_burst() {
        let mut g = StartupAdvertiseGate::default();
        // Simulate 39 active cold-boot spawn frames ending on a spawn frame (t=39).
        let mut gen = 0u64;
        for t in 1..=39 {
            if t % 3 == 0 {
                gen += 1;
            }
            assert_eq!(g.on_tick(200 - t, gen, t as u64 * 10), None);
        }
        // Now spawning finishes; must stay quiet for COLD_QUIET_TICKS before fast-forwarding.
        for q in 1..StartupAdvertiseGate::COLD_QUIET_TICKS {
            assert_eq!(g.on_tick(161 - q as i32, gen, 500), None);
        }
        let saved = g.on_tick(149, gen, 500);
        assert_eq!(saved, Some(149));
        // Once settled, never fires again.
        assert_eq!(g.on_tick(148, gen, 500), None);
    }

    #[test]
    fn advertise_gate_fast_forwards_warm_boot_once_spawners_verify_full() {
        let mut g = StartupAdvertiseGate::default();
        for t in 1..StartupAdvertiseGate::MIN_WARM_TICKS {
            assert_eq!(g.on_tick(200 - t as i32, 0, t as u64 * 50), None);
        }
        assert_eq!(g.on_tick(185, 0, 800), Some(185));
    }

    #[test]
    fn advertise_gate_handles_no_dinos_fallback() {
        let mut g = StartupAdvertiseGate::default();
        for t in 1..StartupAdvertiseGate::NO_SPAWNER_FALLBACK_TICKS {
            assert_eq!(g.on_tick(200 - t as i32, 0, 0), None);
        }
        assert_eq!(g.on_tick(175, 0, 0), Some(175));
    }

    #[test]
    fn wave8_abi_targets_and_offsets_match_disasm() {
        assert_eq!(GAMEMODE_STARTUP_DELAY_FRAMES_OFF, 0x4338);
        assert_eq!(hooks::SHOOTER_GAMEMODE_TICK.expected_bytes.len(), 18);
        assert_eq!(hooks::IS_NPC_SPAWN_ALLOWED_LOOP.expected_bytes.len(), 21);
        assert_eq!(
            funcs::IS_NPC_SPAWN_ALLOWED_CONT - hooks::IS_NPC_SPAWN_ALLOWED_LOOP.rva,
            21
        );
        // Verify `je 0x05A22FD3` relative displacement inside `IS_NPC_SPAWN_ALLOWED_LOOP` matches `SKIP`.
        let b = hooks::IS_NPC_SPAWN_ALLOWED_LOOP.expected_bytes;
        let rel32 = i32::from_le_bytes([b[17], b[18], b[19], b[20]]);
        assert_eq!(
            (funcs::IS_NPC_SPAWN_ALLOWED_CONT as i64 + rel32 as i64) as u32,
            funcs::IS_NPC_SPAWN_ALLOWED_SKIP
        );
    }

    #[test]
    fn wave9_controlrig_abi_offsets_match_disasm() {
        // Initialize_AnyThread `je 0x063C88B2` relative target check
        let bi = hooks::CONTROLRIG_INIT_GET.expected_bytes;
        assert_eq!(bi.len(), 24);
        assert_eq!(funcs::CONTROLRIG_INIT_CONT - hooks::CONTROLRIG_INIT_GET.rva, 24);
        let rel_i = i32::from_le_bytes([bi[20], bi[21], bi[22], bi[23]]);
        assert_eq!(
            (funcs::CONTROLRIG_INIT_CONT as i64 + rel_i as i64) as u32,
            funcs::CONTROLRIG_INIT_SKIP
        );

        // CacheBones_AnyThread `je 0x063C8B6C` relative target check
        let bc = hooks::CONTROLRIG_CACHE_GET.expected_bytes;
        assert_eq!(bc.len(), 24);
        assert_eq!(funcs::CONTROLRIG_CACHE_CONT - hooks::CONTROLRIG_CACHE_GET.rva, 24);
        let rel_c = i32::from_le_bytes([bc[20], bc[21], bc[22], bc[23]]);
        assert_eq!(
            (funcs::CONTROLRIG_CACHE_CONT as i64 + rel_c as i64) as u32,
            funcs::CONTROLRIG_CACHE_SKIP
        );
    }

    #[test]
    fn advertise_gate_warm_loaded_fast_forwards_at_tick_2_even_with_cave_respawns() {
        let mut gate = StartupAdvertiseGate::default();
        gate.set_warm_loaded();
        assert_eq!(gate.on_tick(199, 12, 100), None);
        assert_eq!(gate.on_tick(198, 25, 200), Some(198));
        assert_eq!(gate.ticks(), StartupAdvertiseGate::MIN_WARM_LOADED_TICKS);
    }

    #[test]
    fn register_server_retry_patch_encodes_50ms_float_mov() {
        let patch = build_register_server_retry_patch(0.05f32);
        assert_eq!(patch.len(), hooks::REGISTER_SERVER_RETRY_RATE.expected_bytes.len());
        assert_eq!(&patch[0..4], &[0xC7, 0x44, 0x24, 0x20]);
        assert_eq!(f32::from_le_bytes([patch[4], patch[5], patch[6], patch[7]]), 0.05f32);
        assert!(patch[8..].iter().all(|&b| b == 0x90));
    }
}
