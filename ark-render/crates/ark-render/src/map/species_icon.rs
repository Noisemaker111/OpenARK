//! ARK's own species icon for a tamed dino class, as drawn in the game's tame lists.
//!
//! `APrimalDinoCharacter::GetDinoEntryIcon()` (`ShooterGame.pdb`) resolves the class's
//! `MyDinoEntry` (falling back to `UPrimalGameData::GetDinoEntry(Class)`), asks that dossier
//! entry for its list icon material and returns the material's `IconTexture` parameter. It only
//! reads `MyDinoEntry` / the object's class and caches the entry in `MyDinoEntry`, so calling it on
//! the species' class default object is safe and needs no live dino nearby. The class comes from
//! the server's `maptames` species table (blueprint class path), loaded under
//! `APrimalDinoCharacter` when it is not resident yet.

use crate::hud::ark_ui::resolve_class_icon;
use crate::hud::draw_cmd::TextureRef;
use crate::ue::sym;
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SYM_DINO_STATIC_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_GET_DINO_ENTRY_ICON: &str = "?GetDinoEntryIcon@APrimalDinoCharacter@@QEAAPEAVUTexture@@XZ";

/// A species seen for the first time may need its class loaded from disk; at most one such
/// first lookup runs per this interval so opening a map with 40 species never stalls a frame.
const FIRST_LOOKUP_SPACING: Duration = Duration::from_millis(120);

type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type GetDinoEntryIconFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;

struct Fns {
    dino_class: GameFn<StaticClassFn>,
    entry_icon: GameFn<GetDinoEntryIconFn>,
}

fn fns() -> Option<&'static Fns> {
    static FNS: OnceLock<Option<Fns>> = OnceLock::new();
    FNS.get_or_init(|| {
        Some(Fns {
            dino_class: GameFn::from_addr(sym(SYM_DINO_STATIC_CLASS)?)?,
            entry_icon: GameFn::from_addr(sym(SYM_GET_DINO_ENTRY_ICON)?)?,
        })
    })
    .as_ref()
}

/// Paths already asked for once, and when the last first lookup ran.
fn first_lookups() -> &'static Mutex<(HashSet<String>, Option<Instant>)> {
    static SEEN: OnceLock<Mutex<(HashSet<String>, Option<Instant>)>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new((HashSet::new(), None)))
}

/// True when `path` may be resolved now: either it was looked up before (cached or retrying in
/// `ark_ui`), or the first-lookup spacing allows one more new species this frame.
fn may_resolve(path: &str, now: Instant) -> bool {
    let Ok(mut g) = first_lookups().lock() else { return false };
    let (seen, last) = &mut *g;
    if seen.contains(path) {
        return true;
    }
    if last.is_some_and(|t| now.duration_since(t) < FIRST_LOOKUP_SPACING) {
        return false;
    }
    *last = Some(now);
    seen.insert(path.to_string());
    true
}

/// The species icon for a blueprint class path, or a texture with no resource (which draws
/// nothing) while it is unknown, still loading, offline, or the species has no dossier entry.
pub fn texture(species_path: &str) -> TextureRef {
    TextureRef::ItemIcon { key: "dino_species", native_res: resolve(species_path) }
}

/// How a dino class lives, from its flags; `None` until the class is loaded.
pub fn life(species_path: &str) -> Option<::ark_ui::spell_book::motes::Life> {
    use crate::game::field::*;
    use ::ark_ui::spell_book::motes::Life;
    static KNOWN: Mutex<Vec<(String, Life)>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().ok()?;
    if let Some((_, life)) = known.iter().find(|(path, _)| path == species_path) {
        return Some(*life);
    }
    let class = game_toolkit::ptr::GamePtr::<u8>::new(default_object(species_path)? as usize)?;
    let flag = |at: usize, mask: u32| class.read_at::<u32>(at).map(|word| word & mask != 0);
    let life = if flag(APrimalCharacter_bIsFlyerDino, APrimalCharacter_bIsFlyerDino_MASK)? {
        Life::Flies
    } else if flag(APrimalCharacter_bIsWaterDino, APrimalCharacter_bIsWaterDino_MASK)? {
        Life::Swims
    } else if flag(APrimalDinoCharacter_bIsCarnivore, APrimalDinoCharacter_bIsCarnivore_MASK)? {
        Life::Hunts
    } else {
        Life::Grazes
    };
    known.push((species_path.to_string(), life));
    Some(life)
}

/// The default object of a dino class, loaded by its path when nothing has loaded it.
pub fn default_object(species_path: &str) -> Option<*mut c_void> {
    let f = fns()?;
    if species_path.is_empty() || !may_resolve(species_path, Instant::now()) {
        return None;
    }
    let base = unsafe { (f.dino_class.as_fn())() };
    crate::hud::ark_ui::class_default(species_path, base)
}

fn resolve(species_path: &str) -> usize {
    let Some(f) = fns() else { return 0 };
    if species_path.is_empty() || !may_resolve(species_path, Instant::now()) {
        return 0;
    }
    let base = unsafe { (f.dino_class.as_fn())() };
    resolve_class_icon(species_path, base, |cdo| unsafe { (f.entry_icon.as_fn())(cdo) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_lookups_are_spaced_but_known_species_always_resolve() {
        // Only this test touches the lookup set (offline `resolve` stops before it), and the
        // payload's statics start empty after every swap, so nothing ever needs to reset it.
        let t0 = Instant::now();
        assert!(may_resolve("/Game/A.A_C", t0));
        assert!(!may_resolve("/Game/B.B_C", t0 + Duration::from_millis(10)), "second new species waits");
        assert!(may_resolve("/Game/A.A_C", t0 + Duration::from_millis(10)), "known species never waits");
        assert!(may_resolve("/Game/B.B_C", t0 + FIRST_LOOKUP_SPACING));
        // Offline there are no game symbols: no texture, never a crash.
        assert_eq!(crate::hud::canvas::texture_ptr(texture("/Game/A.A_C")), None);
    }
}
