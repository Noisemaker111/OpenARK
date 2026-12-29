//! A payload that arrives mid-game carries new built-in mod files; this shows them while the
//! player stays in the world (`game_toolkit::mod_reload` says how, and why loading the mod again
//! would do nothing).
//!
//! A worker thread writes the files and stages them, then one game tick copies what changed onto
//! the loaded classes and items. Windows cannot replace a file the game has open, so the staged
//! copy has a folder of its own, and `Content/Mods/<id>` is finished as soon as ARK lets go
//! (`builtin_mods::ensure_installed` replaces file by file). The game's merged data is built
//! again only when the mod's own lists changed.
use super::builtin_mods::{self, DINO_BOOKS_MOD_ID, Installed};
use crate::ue::{FString, read_fstring, sym};
use game_toolkit::call::GameFn;
use game_toolkit::mod_reload::{self, Engine, Report, Staged, Step};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

const SYM_LOAD_PACKAGE: &str = "?LoadPackage@@YAPEAVUPackage@@PEAV1@PEB_WI@Z";
const SYM_FIND_OBJECT: &str = "?StaticFindObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W_N@Z";
const SYM_OBJECTS_WITH_OUTER: &str =
    "?GetObjectsWithOuter@@YAXPEBVUObjectBase@@AEAV?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@_NW4EObjectFlags@@@Z";
const SYM_OBJECTS_OF_CLASS: &str =
    "?GetObjectsOfClass@@YAXPEAVUClass@@AEAV?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@_NW4EObjectFlags@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_OBJECT_CLASS: &str = "?StaticClass@UObject@@SAPEAVUClass@@XZ";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";

/// How long a file ARK has open is left alone before it is tried again.
const DISK_RETRY: Duration = Duration::from_secs(10);

/// The content of the mod this process shows. Each payload is a new DLL with its own statics, so
/// it lives in the process environment, the one place the next one can see.
const SHOWN_ENV: &str = "OPENARK_DINO_BOOKS_SHOWN";

fn shown() -> Option<String> {
    std::env::var(SHOWN_ENV).ok().filter(|h| !h.is_empty())
}

pub(super) fn set_shown(hash: &str) {
    // SAFETY: Windows-only payload; SetEnvironmentVariableW is process-wide and thread-safe.
    unsafe { std::env::set_var(SHOWN_ENV, hash) };
}

fn game_fn<F: Copy>(name: &str) -> Result<F, String> {
    sym(name).and_then(GameFn::<F>::from_addr).map(GameFn::as_fn).ok_or_else(|| format!("missing {name}"))
}

fn name_text(at: usize) -> String {
    type ToString = extern "C" fn(usize, *mut FString);
    let (Ok(to_string), Ok(free)) = (game_fn::<ToString>(SYM_NAME_TO_STRING), game_fn::<extern "C" fn(usize)>(SYM_FREE)) else {
        return String::new();
    };
    let mut out = FString::empty();
    to_string(at, &raw mut out);
    let text = read_fstring(&raw const out);
    if !out.data.is_null() {
        free(out.data as usize);
    }
    text
}

fn engine() -> Result<Engine, String> {
    Ok(Engine {
        load_package: game_fn(SYM_LOAD_PACKAGE)?,
        find_object: game_fn(SYM_FIND_OBJECT)?,
        objects_with_outer: game_fn(SYM_OBJECTS_WITH_OUTER)?,
        objects_of_class: game_fn(SYM_OBJECTS_OF_CLASS)?,
        free: game_fn(SYM_FREE)?,
        object_class: game_fn::<extern "C" fn() -> usize>(SYM_OBJECT_CLASS)?(),
        name_text: game_fn::<usize>(SYM_NAME_TO_STRING).map(|_| name_text as fn(usize) -> String)?,
    })
}

/// What the worker thread hands the game thread.
type Prepared = Result<Staged, String>;

#[derive(Default)]
struct Reload {
    started: bool,
    /// This payload's files are not what the game shows, as far as anyone knows.
    due: bool,
    staging: Option<Receiver<Prepared>>,
    /// The game's lists did not rebuild: the next try does so even though no value differs.
    owed: bool,
}

impl Reload {
    /// One tick. `prepare` starts the worker; `apply` runs on this thread and may rebuild.
    /// Returns what to tell the server.
    fn tick(
        &mut self,
        loaded: bool,
        shown: Option<&str>,
        hash: &str,
        prepare: impl FnOnce() -> Receiver<Prepared>,
        apply: impl FnOnce(&Staged, bool) -> Result<(Report, f64), (String, bool)>,
    ) -> Option<Result<(Report, f64), String>> {
        if let Some(rx) = &self.staging {
            let ready = match rx.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err("the staging thread died".to_string()),
                Ok(r) => r,
            };
            self.staging = None;
            self.due = false;
            let done = ready.map_err(|why| (why, self.owed)).and_then(|staged| {
                // Left the server meanwhile: the next join loads the new files itself.
                if loaded { apply(&staged, self.owed) } else { Err(("the mod was unloaded meanwhile".into(), false)) }
            });
            self.owed = matches!(done, Err((_, true)));
            return Some(done.map_err(|(why, _)| why));
        }
        if self.due {
            match mod_reload::step(loaded, shown, hash) {
                Step::NotLoaded => {}
                Step::Current => self.due = false,
                Step::Reload => self.staging = Some(prepare()),
            }
        }
        None
    }
}

static RELOAD: Mutex<Reload> = Mutex::new(Reload { started: false, due: false, staging: None, owed: false });
static DISK_TRIED: Mutex<Option<Instant>> = Mutex::new(None);

fn start_staging() -> Receiver<Prepared> {
    let (tx, rx) = channel();
    let work = move || {
        let staged = (|| {
            let mods_dir = super::anon::mods_dir_for(&crate::exe_dir()).ok_or("no Content/Mods folder")?;
            // New assets the lists name load from here; files ARK has open are finished later.
            if let Installed::InUse(names) = builtin_mods::ensure_installed(&mods_dir)? {
                crate::log(&format!("modsync: ARK has {} open; the new files go live from their own folder", names.join(", ")));
            }
            let files = builtin_mods::bundle()?;
            let folder = mod_reload::cooked_folder(&files).ok_or("mod.info has no folder name")?;
            mod_reload::stage(&mods_dir, DINO_BOOKS_MOD_ID, &folder, &builtin_mods::bundle_hash()?, &files)
        })();
        let _ = tx.send(staged);
    };
    // A thread that cannot start drops `tx`, which the next tick reports.
    let _ = std::thread::Builder::new().name("ark-mod-reload".into()).spawn(work);
    rx
}

/// The error's flag says the values are in but the game's lists still need their rebuild.
fn apply(staged: &Staged, owed: bool, loaded: &[u64]) -> Result<(Report, f64), (String, bool)> {
    let t = Instant::now();
    crate::loadfix::invalidate_file_index();
    let report = engine().and_then(|e| mod_reload::reload(&e, staged)).map_err(|why| (why, owed))?;
    if report.rebuild || owed {
        crate::livemods::mount(loaded).map_err(|why| (format!("mount: {why}"), true))?;
    }
    set_shown(&builtin_mods::bundle_hash().map_err(|why| (why, false))?);
    Ok((report, t.elapsed().as_secs_f64() * 1000.0))
}

/// Game thread, every tick, in a world or not. Returns a line for the server.
pub fn tick(loaded_mods: impl FnOnce() -> Vec<u64>) -> Option<String> {
    if !crate::spell_book::dino_books_enabled() {
        return None;
    }
    finish_on_disk();
    let mut r = RELOAD.lock().ok()?;
    if !r.started {
        r.started = true;
        // A game that started with this payload loads its files the normal way.
        r.due = crate::host::is_hotswap();
    }
    if !r.due && r.staging.is_none() {
        return None;
    }
    let mods = loaded_mods();
    // A damaged pack was logged when its files were first written.
    let hash = builtin_mods::bundle_hash().ok()?;
    let done = r.tick(mods.contains(&DINO_BOOKS_MOD_ID), shown().as_deref(), &hash, start_staging, |s, owed| apply(s, owed, &mods))?;
    let short = &hash[..12];
    Some(match done {
        Ok((report, ms)) => {
            crate::log(&format!(
                "modsync: Dino Books {short} live in {ms:.1} ms: {} default(s) [{}], {} live object(s), new classes [{}], lists rebuilt: {}",
                report.changed.len(), report.changed.join(", "), report.objects, report.new_classes.join(", "), report.rebuild
            ));
            crate::diag::event("mod_reloaded", short, &format!("\"ms\":{ms:.1}"));
            format!("modreloaded {DINO_BOOKS_MOD_ID} {short} {ms:.1}")
        }
        Err(why) => {
            crate::log(&format!("modsync: Dino Books {short} not shown yet: {why}"));
            crate::diag::event("mod_reload_failed", &why, "");
            format!("modreload_failed {DINO_BOOKS_MOD_ID} {short} {why}")
        }
    })
}

/// `modshown <id> <sha256>`: the server shows this content now, or did before we joined.
pub fn on_shown(arg: &str) {
    if !crate::spell_book::dino_books_enabled() {
        return;
    }
    let Some((id, hash)) = arg.trim().split_once(' ') else { return };
    if id.parse() != Ok(DINO_BOOKS_MOD_ID) {
        return;
    }
    if builtin_mods::bundle_hash().as_deref() != Ok(hash) {
        // The server also asks for its payload version (`payload v<N>`), which carries these files.
        crate::log(&format!("modsync: the server shows other Dino Books files ({:.12}); they come with its payload", hash));
        return;
    }
    if let Ok(mut r) = RELOAD.lock() {
        r.due = true;
    }
}

/// Replaces the files ARK had open once it has closed them.
fn finish_on_disk() {
    if !builtin_mods::files_in_use() {
        return;
    }
    let Ok(mut tried) = DISK_TRIED.lock() else { return };
    if tried.is_some_and(|t| t.elapsed() < DISK_RETRY) {
        return;
    }
    *tried = Some(Instant::now());
    let _ = std::thread::Builder::new().name("ark-builtin-mods".into()).spawn(|| {
        if let Some(dir) = super::anon::mods_dir_for(&crate::exe_dir())
            && matches!(builtin_mods::ensure_installed(&dir), Ok(Installed::Wrote))
        {
            crate::log("modsync: Dino Books files on disk are finished");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged() -> Staged {
        Staged { folder: "r0".into(), live_folders: vec![], classes: vec![] }
    }
    fn ready(p: Prepared) -> Receiver<Prepared> {
        let (tx, rx) = channel();
        tx.send(p).unwrap();
        rx
    }
    fn due() -> Reload {
        Reload { started: true, due: true, ..Reload::default() }
    }

    #[test]
    fn a_new_payload_shows_its_files_once_while_the_mod_stays_loaded() {
        let mut r = due();
        assert!(r.tick(false, Some("a"), "b", || panic!("not loaded"), |_, _| panic!()).is_none());
        assert!(r.due, "joining a server with the mod later still shows it");
        assert!(r.tick(true, Some("a"), "b", || ready(Ok(staged())), |_, _| panic!("not staged yet")).is_none());
        let done = r.tick(true, Some("a"), "b", || panic!(), |_, owed| { assert!(!owed); Ok((Report::default(), 1.0)) });
        assert!(done.unwrap().is_ok());
        assert!(r.tick(true, Some("b"), "b", || panic!("once"), |_, _| panic!()).is_none());
    }

    #[test]
    fn the_same_files_and_a_player_who_left_change_nothing() {
        let mut r = due();
        assert!(r.tick(true, Some("b"), "b", || panic!("same content"), |_, _| panic!()).is_none());
        assert!(!r.due);
        let mut r = due();
        r.tick(true, None, "b", || ready(Ok(staged())), |_, _| panic!());
        assert!(r.tick(false, None, "b", || panic!(), |_, _| panic!("the mod is gone")).unwrap().is_err());
    }

    #[test]
    fn a_failed_rebuild_is_owed_to_the_next_try() {
        let mut r = due();
        r.tick(true, None, "b", || ready(Ok(staged())), |_, _| panic!());
        assert!(r.tick(true, None, "b", || panic!(), |_, _| Err(("mount: x".into(), true))).unwrap().is_err());
        r.due = true;
        r.tick(true, None, "b", || ready(Ok(staged())), |_, _| panic!());
        r.tick(true, None, "b", || panic!(), |_, owed| { assert!(owed); Ok((Report::default(), 1.0)) });
        assert!(!r.owed);
    }
}
