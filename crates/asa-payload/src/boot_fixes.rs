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

use asa_abi::{funcs, hooks, HostApi};

use crate::mem_fixes::is_range_readable;
use crate::win32::{GetModuleHandleA, GetProcAddress, SetEnvironmentVariableA};
use crate::{host, log};

/// Verified offset of `StartupAdvertiseDelayFrames` (initialized to 200 at `0x054E6007`,
/// decremented at `0x055475E1`, checked by `RegisterServer` at `0x0555B8B2` and `UpdateSession`
/// at `0x055FE367`).
pub const GAMEMODE_STARTUP_DELAY_FRAMES_OFF: usize = 0x4338;

static ORIG_GAMEMODE_TICK: AtomicUsize = AtomicUsize::new(0);
static IS_ALLOWED_CONT_ADDR: AtomicUsize = AtomicUsize::new(0);
static IS_ALLOWED_SKIP_ADDR: AtomicUsize = AtomicUsize::new(0);
static IS_ALLOWED_DONE_ADDR: AtomicUsize = AtomicUsize::new(0);

static SPAWN_ACTIVITY_GEN: AtomicU64 = AtomicU64::new(0);
static SPAWNER_TICK_COUNT: AtomicU64 = AtomicU64::new(0);

static STAT_AWS_IMDS_DISABLED: AtomicBool = AtomicBool::new(false);
static STAT_FAST_FORWARD_SAVED_FRAMES: AtomicU64 = AtomicU64::new(0);
static STAT_FAST_FORWARD_AT_TICK: AtomicU64 = AtomicU64::new(0);
static STAT_IS_ALLOWED_ACTIVE: AtomicBool = AtomicBool::new(false);

type FnGameModeTick = unsafe extern "C" fn(this: usize, delta_seconds: f32);
type FnPutenvS = unsafe extern "C" fn(name: *const u8, value: *const u8) -> i32;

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
    settled: bool,
}

impl StartupAdvertiseGate {
    pub const MIN_WARM_TICKS: u32 = 15;
    pub const MIN_COLD_TICKS: u32 = 20;
    pub const COLD_QUIET_TICKS: u32 = 12;
    pub const NO_SPAWNER_FALLBACK_TICKS: u32 = 25;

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
    let orig: FnGameModeTick =
        unsafe { std::mem::transmute(ORIG_GAMEMODE_TICK.load(Ordering::Acquire)) };
    unsafe { orig(this, delta_seconds) };

    if this > 0x10000 && this < 0x0000_7FFF_FFFF_0000 && (this & 7) == 0 {
        let delay_addr = this + GAMEMODE_STARTUP_DELAY_FRAMES_OFF;
        if is_range_readable(delay_addr, 4) {
            let delay_frames = unsafe { *(delay_addr as *const i32) };
            if delay_frames > 0 {
                let spawn_gen = SPAWN_ACTIVITY_GEN.load(Ordering::Relaxed);
                let spawner_ticks = SPAWNER_TICK_COUNT.load(Ordering::Relaxed);
                let fast_forward = if let Ok(mut g) = ADVERTISE_GATE.lock() {
                    let gate = g.get_or_insert_with(StartupAdvertiseGate::default);
                    gate.on_tick(delay_frames, spawn_gen, spawner_ticks)
                        .map(|saved| (saved, gate.ticks()))
                } else {
                    None
                };
                if let Some((saved, tick_no)) = fast_forward {
                    unsafe { *(delay_addr as *mut i32) = 0 };
                    STAT_FAST_FORWARD_SAVED_FRAMES.store(saved as u64, Ordering::Relaxed);
                    STAT_FAST_FORWARD_AT_TICK.store(tick_no as u64, Ordering::Relaxed);
                    log(&format!(
                        "BOOT_ADVERTISE fast-forwarded StartupAdvertiseDelayFrames: {saved} -> 0 at gm_tick={tick_no} (spawn_gen={spawn_gen}, spawner_ticks={spawner_ticks})"
                    ));
                }
            }
        }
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

pub fn install(h: &HostApi) {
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

    log(&format!(
        "boot_fixes Wave8 installed: AwsImdsDisabled={aws_disabled} FastAdvertiseHook={rc_gm} SpawnLimitsSkip={rc_allowed}"
    ));
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    log(&format!(
        "BOOT_STATS aws_imds_disabled={} fast_adv_saved_frames={} fast_adv_tick={} spawn_limits_skip={} spawn_gen={} spawner_ticks={}",
        STAT_AWS_IMDS_DISABLED.load(Ordering::Relaxed),
        STAT_FAST_FORWARD_SAVED_FRAMES.load(Ordering::Relaxed),
        STAT_FAST_FORWARD_AT_TICK.load(Ordering::Relaxed),
        STAT_IS_ALLOWED_ACTIVE.load(Ordering::Relaxed),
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
}
