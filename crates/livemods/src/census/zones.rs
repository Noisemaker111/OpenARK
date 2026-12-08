//! Incremental per-zone spawn and death tracker over sliding 5m/10m windows.
use super::scan::{ActorKind, CensusState, classify_actor};
use ark_contracts::kv::now_unix_s;
use ark_server_abi::offsets::{LEVEL_ACTORS, VOL_OVERLAPPED_DINOS};
use ark_server_abi::reflect;
use ark_server_abi::ue::{WeakPtr, read_tarray, weak_get};
use ark_server_abi::world::world_levels;
use std::collections::{HashSet, VecDeque};

pub const WINDOW_SECS: u64 = 600;
pub const SHORT_WINDOW_SECS: u64 = 300;
pub const ZONE_DELTA_MS: u128 = 5_000;

pub struct ZoneTrack {
    pub ptr: usize,
    inc_off: Option<usize>,
    dec_off: Option<usize>,
    vol_off: Option<usize>,
    pub last_inc: f64,
    pub last_dec: f64,
    prev_sig: (usize, u64, u64),
    pub prev_dinos: HashSet<u64>,
    pub spawns: VecDeque<u64>,
    pub deaths: VecDeque<u64>,
}

/// Order-independent `(count, xor, wrapping_sum)` fingerprint over a set of dino `WeakPtr::key()`s.
#[inline]
pub fn keys_fingerprint(keys: impl IntoIterator<Item = u64>) -> (usize, u64, u64) {
    let mut n = 0usize;
    let mut x = 0u64;
    let mut s = 0u64;
    for k in keys {
        n += 1;
        let h = k.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        x ^= h;
        s = s.wrapping_add(h);
    }
    (n, x, s)
}

impl ZoneTrack {
    pub fn new(z: usize, last_inc: f64, last_dec: f64, prev_dinos: HashSet<u64>) -> Self {
        let prev_sig = keys_fingerprint(prev_dinos.iter().copied());
        Self {
            ptr: z,
            inc_off: reflect::offset(z, "LastIncreaseNPCTime"),
            dec_off: reflect::offset(z, "LastDecreaseNPCTime"),
            vol_off: reflect::offset(z, "LinkedZoneVolumes"),
            last_inc,
            last_dec,
            prev_sig,
            prev_dinos,
            spawns: VecDeque::new(),
            deaths: VecDeque::new(),
        }
    }

    fn spawn_pass_times(&self) -> (f64, f64) {
        let read = |off: Option<usize>| off.map_or(0.0, |o| unsafe { *((self.ptr + o) as *const f64) });
        (read(self.inc_off), read(self.dec_off))
    }
}

pub fn refresh_zone_cache(st: &mut CensusState, world: usize, record_events: bool) {
    let Some((levels, lnum)) = world_levels(world) else { return };
    st.levels_sig = (levels as usize, lnum as i32);
    let mut found = Vec::with_capacity(256);
    let mut active_set = HashSet::with_capacity(256);
    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level == 0 {
            continue;
        }
        let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS) };
        if actors_raw.is_null() {
            continue;
        }
        let actors = actors_raw as *const usize;
        for ai in 0..anum {
            let actor = unsafe { *actors.add(ai) };
            if actor == 0 {
                continue;
            }
            if let ActorKind::Zone { pending_kill } = classify_actor(&mut st.class_cache, actor) {
                if pending_kill.is_some_and(|pk| unsafe { pk.read(actor) }) {
                    continue;
                }
                found.push(actor);
                active_set.insert(actor);
            }
        }
    }
    st.zones.retain(|k, _| active_set.contains(k));
    st.zone_order = found;
    let now = now_unix_s();
    for &z in &st.zone_order {
        let inc = reflect::get::<f64>(z, "LastIncreaseNPCTime").unwrap_or(0.0);
        let dec = reflect::get::<f64>(z, "LastDecreaseNPCTime").unwrap_or(0.0);
        if let Some(tr) = st.zones.get_mut(&z) {
            let dinos = zone_overlapped_keys_at(z, tr.vol_off);
            if record_events {
                apply_zone_diff(tr, &mut st.seen_wild, dinos, now);
            } else {
                for &k in &dinos {
                    st.seen_wild.insert(k);
                }
                tr.prev_sig = keys_fingerprint(dinos.iter().copied());
                tr.prev_dinos = dinos;
            }
            tr.last_inc = inc;
            tr.last_dec = dec;
        } else {
            let dinos = zone_overlapped_keys(z);
            for &k in &dinos {
                st.seen_wild.insert(k);
            }
            st.zones.insert(z, ZoneTrack::new(z, inc, dec, dinos));
        }
    }
}

pub fn zone_overlapped_keys(zone: usize) -> HashSet<u64> {
    zone_overlapped_keys_at(zone, reflect::offset(zone, "LinkedZoneVolumes"))
}

fn zone_overlapped_keys_at(zone: usize, vol_off: Option<usize>) -> HashSet<u64> {
    let mut set = HashSet::new();
    let Some(vol_off) = vol_off else { return set };
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + vol_off) };
    if vdata_raw.is_null() {
        return set;
    }
    let vdata = vdata_raw as *const usize;
    for vi in 0..vnum {
        let vol = unsafe { *vdata.add(vi) };
        if vol == 0 {
            continue;
        }
        let (odata_raw, onum) = unsafe { read_tarray(vol + VOL_OVERLAPPED_DINOS) };
        if odata_raw.is_null() {
            continue;
        }
        let odata = odata_raw as *const WeakPtr;
        for oi in 0..onum {
            let wp = unsafe { *odata.add(oi) };
            if wp.serial_number != 0 && wp.object_index >= 0 {
                set.insert(wp.key());
            }
        }
    }
    set
}

/// Zero-allocation fast fingerprint over a zone's overlapped dinos; only accurate when volumes do
/// not share duplicate WeakPtrs (when `sig == prev_sig` AND `vnum <= 1`, skips `HashSet` alloc).
fn zone_fast_sig_single_vol(zone: usize, vol_off: Option<usize>) -> Option<(usize, u64, u64)> {
    let vol_off = vol_off?;
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + vol_off) };
    if vdata_raw.is_null() || vnum == 0 {
        return Some((0, 0, 0));
    }
    if vnum > 1 {
        return None;
    }
    let vol = unsafe { *(vdata_raw as *const usize) };
    if vol == 0 {
        return Some((0, 0, 0));
    }
    let (odata_raw, onum) = unsafe { read_tarray(vol + VOL_OVERLAPPED_DINOS) };
    if odata_raw.is_null() || onum == 0 {
        return Some((0, 0, 0));
    }
    let odata = odata_raw as *const WeakPtr;
    let mut n = 0usize;
    let mut x = 0u64;
    let mut s = 0u64;
    for oi in 0..onum {
        let wp = unsafe { *odata.add(oi) };
        if wp.serial_number != 0 && wp.object_index >= 0 {
            n += 1;
            let h = wp.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
            x ^= h;
            s = s.wrapping_add(h);
        }
    }
    Some((n, x, s))
}

pub fn is_dead_or_gone(key: u64) -> bool {
    let wp = WeakPtr {
        object_index: (key & 0xffff_ffff) as u32 as i32,
        serial_number: (key >> 32) as u32 as i32,
    };
    let ptr = weak_get(&wp);
    if ptr == 0 {
        return true;
    }
    reflect::get_bool(ptr, "bPendingKillPending").unwrap_or(false)
        || reflect::get_bool(ptr, "bIsDead").unwrap_or(false)
}

pub fn apply_zone_diff(tr: &mut ZoneTrack, seen_wild: &mut HashSet<u64>, cur: HashSet<u64>, now: u64) {
    let cutoff = now.saturating_sub(WINDOW_SECS);
    while tr.spawns.front().is_some_and(|&t| t < cutoff) {
        tr.spawns.pop_front();
    }
    while tr.deaths.front().is_some_and(|&t| t < cutoff) {
        tr.deaths.pop_front();
    }
    for &k in &cur {
        if !tr.prev_dinos.contains(&k) && seen_wild.insert(k) {
            tr.spawns.push_back(now);
        }
    }
    for &k in &tr.prev_dinos {
        if !cur.contains(&k) && is_dead_or_gone(k) {
            tr.deaths.push_back(now);
            seen_wild.remove(&k);
        }
    }
    tr.prev_sig = keys_fingerprint(cur.iter().copied());
    tr.prev_dinos = cur;
}

fn trim_windows(tr: &mut ZoneTrack, now: u64) {
    let cutoff = now.saturating_sub(WINDOW_SECS);
    while tr.spawns.front().is_some_and(|&t| t < cutoff) {
        tr.spawns.pop_front();
    }
    while tr.deaths.front().is_some_and(|&t| t < cutoff) {
        tr.deaths.pop_front();
    }
}

pub fn poll_zones(st: &mut CensusState, world: usize, force_all: bool) {
    let Some((levels, lnum)) = world_levels(world) else { return };
    if st.levels_sig != (levels as usize, lnum as i32) || st.zone_order.is_empty() {
        refresh_zone_cache(st, world, st.initial_done);
        return;
    }
    let now = now_unix_s();
    for &z in &st.zone_order {
        let Some(tr) = st.zones.get_mut(&z) else { continue };
        let (inc, dec) = tr.spawn_pass_times();
        if force_all || inc != tr.last_inc || dec != tr.last_dec {
            tr.last_inc = inc;
            tr.last_dec = dec;
            if let Some(sig) = zone_fast_sig_single_vol(tr.ptr, tr.vol_off)
                && sig == tr.prev_sig
            {
                trim_windows(tr, now);
                continue;
            }
            let cur = zone_overlapped_keys_at(tr.ptr, tr.vol_off);
            apply_zone_diff(tr, &mut st.seen_wild, cur, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_fingerprint_is_order_independent_and_detects_single_key_changes() {
        let a = keys_fingerprint([10, 20, 30]);
        let b = keys_fingerprint([30, 10, 20]);
        assert_eq!(a, b);
        assert_ne!(a, keys_fingerprint([10, 20, 31]));
        assert_ne!(a, keys_fingerprint([10, 20]));
    }
}
