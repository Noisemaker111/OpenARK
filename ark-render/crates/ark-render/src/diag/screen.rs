//! What outside ARK's own work held its frames back, for the ten-second heartbeat: how much of the graphics card ARK and
//! everything else used, the screen's refresh rate, whether ARK was in front, and how busy the whole PC was.
//!
//! ARK's own "gpu" time can't tell a busy card from a wait for the screen: with V-Sync forced on, the hidden rig ran at
//! 3.7 FPS with a "gpu" time of 268 ms and an idle card, and `Present` still returned in 0.17 ms. The card's real use can:
//! about all of it by ARK is the card's limit, a card with room left is a wait, and a card full of others is theirs.
//!
//! Runs on the diagnostics thread only and hooks nothing.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

/// Idle and total processor time at the last heartbeat.
static LAST_IDLE: AtomicU64 = AtomicU64::new(0);
static LAST_TOTAL: AtomicU64 = AtomicU64::new(0);

/// The start of Windows' `DEVMODEW`, up to the refresh rate.
#[repr(C)]
struct DisplayMode {
    device: [u16; 32],
    spec_version: u16,
    driver_version: u16,
    size: u16,
    driver_extra: u16,
    fields: [u32; 25],
    width: u32,
    height: u32,
    flags: u32,
    hz: u32,
    rest: [u32; 8],
}
const _: () = assert!(size_of::<DisplayMode>() == 220 && core::mem::offset_of!(DisplayMode, hz) == 184);

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumDisplaySettingsW(device: *const u16, mode: u32, out: *mut DisplayMode) -> i32;
}

/// The main screen's width, height and refresh rate; zeros when Windows doesn't say.
fn screen() -> (u32, u32, u32) {
    const CURRENT: u32 = u32::MAX;
    let mut mode: DisplayMode = unsafe { std::mem::zeroed() };
    mode.size = 220;
    if unsafe { EnumDisplaySettingsW(std::ptr::null(), CURRENT, &mut mode) } == 0 { (0, 0, 0) } else { (mode.width, mode.height, mode.hz) }
}

/// Share of all processor threads in use since the last call, 0 to 100; `None` the first time.
fn pc_busy() -> Option<f64> {
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 3];
    let [idle, kernel, user] = &mut times;
    if unsafe { GetSystemTimes(idle, kernel, user) } == 0 {
        return None;
    }
    let [idle, kernel, user] = times.map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime));
    // Windows counts idle time as kernel time.
    let total = kernel + user;
    busy_share((LAST_IDLE.swap(idle, Relaxed), LAST_TOTAL.swap(total, Relaxed)), (idle, total))
}

fn busy_share(before: (u64, u64), now: (u64, u64)) -> Option<f64> {
    let (idle, total) = (now.0.checked_sub(before.0)?, now.1.checked_sub(before.1)?);
    (before.1 != 0 && total != 0).then(|| 100.0 * (1.0 - idle as f64 / total as f64).clamp(0.0, 1.0))
}

/// Windows' own count of what each program does on the card's 3D engine, as Task Manager shows it.
struct Card {
    query: isize,
    counter: isize,
}

impl Drop for Card {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

impl Card {
    fn open() -> Option<Self> {
        let path: Vec<u16> = "\\GPU Engine(*engtype_3D)\\Utilization Percentage\0".encode_utf16().collect();
        let mut card = Self { query: 0, counter: 0 };
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut card.query) } != 0 {
            return None;
        }
        if unsafe { PdhAddEnglishCounterW(card.query, path.as_ptr(), 0, &mut card.counter) } != 0 {
            return None;
        }
        // The first reading only starts the clock.
        unsafe { PdhCollectQueryData(card.query) };
        Some(card)
    }

    /// Percent of the card used since the last call, by this program and by all others.
    fn used(&self) -> Option<(f64, f64)> {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let (mut bytes, mut items) = (0u32, 0u32);
        if unsafe { PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut items, std::ptr::null_mut()) } != PDH_MORE_DATA {
            return None;
        }
        // The names stand behind the items in the same block, so it is counted in items, rounded up.
        let mut block: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = Vec::with_capacity((bytes as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>()));
        if unsafe { PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut items, block.as_mut_ptr()) } != 0 {
            return None;
        }
        unsafe { block.set_len(items as usize) };
        Some(shares(
            std::process::id(),
            block.iter().filter(|i| i.FmtValue.CStatus <= 1).map(|i| (unsafe { wide(i.szName) }, unsafe { i.FmtValue.Anonymous.doubleValue })),
        ))
    }
}

unsafe fn wide(text: *const u16) -> String {
    let len = (0..512).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
}

/// Instances are named `pid_1234_luid_…_engtype_3D`, one or more per program.
fn shares(own: u32, rows: impl Iterator<Item = (String, f64)>) -> (f64, f64) {
    let own = format!("pid_{own}_");
    rows.fold((0.0, 0.0), |(ours, others), (name, used)| if name.starts_with(&own) { (ours + used, others) } else { (ours, others + used) })
}

static CARD: Mutex<Option<Card>> = Mutex::new(None);

/// `None` on the first call, and on PCs whose Windows doesn't count it.
fn card_used() -> Option<(f64, f64)> {
    let mut card = CARD.lock().ok()?;
    if let Some(card) = card.as_ref() {
        return card.used();
    }
    *card = Card::open();
    None
}

/// A replaced client must not leave its counters open.
pub fn close() {
    if let Ok(mut card) = CARD.lock() {
        *card = None;
    }
}

/// The heartbeat's fields, starting with a comma. Starts a new stretch.
pub fn heartbeat_json() -> String {
    let whole = |v: Option<f64>| v.map_or("null".into(), |v| format!("{v:.0}"));
    let (width, height, hz) = screen();
    let card = card_used();
    format!(
        ",\"card_ark_pct\":{},\"card_others_pct\":{},\"screen_hz\":{hz},\"screen\":\"{width}x{height}\",\"in_front\":{},\"pc_busy_pct\":{}",
        whole(card.map(|c| c.0)),
        whole(card.map(|c| c.1)),
        crate::ue::win::ark_has_focus(),
        whole(pc_busy()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_is_what_was_not_idle_since_last_time() {
        assert_eq!(busy_share((0, 0), (5, 10)), None, "nothing to compare with yet");
        assert_eq!(busy_share((10, 100), (35, 200)), Some(75.0));
        assert_eq!(busy_share((10, 100), (10, 100)), None, "no time passed");
        assert_eq!(busy_share((50, 100), (40, 200)), None, "a counter that went back");
    }

    #[test]
    fn the_card_is_split_between_this_program_and_the_rest() {
        let rows = [("pid_12_luid_a_eng_0_engtype_3D", 60.0), ("pid_123_luid_a_eng_0_engtype_3D", 5.0), ("pid_12_luid_a_eng_4_engtype_3D", 2.0)];
        assert_eq!(shares(12, rows.into_iter().map(|(n, v)| (n.to_owned(), v))), (62.0, 5.0));
    }

    #[test]
    fn the_heartbeat_stays_valid_json_and_costs_little() {
        for round in 0..3 {
            let began = std::time::Instant::now();
            let line = format!("{{\"a\":1{}}}", heartbeat_json());
            println!("round {round}: {:?} {line}", began.elapsed());
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert!(v["screen_hz"].is_u64() && v["in_front"].is_boolean());
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        close();
    }
}
