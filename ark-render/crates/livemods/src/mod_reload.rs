//! New files of a mod the map already runs go live with everyone on: no restart, no handover.
//!
//! `openark-panel put-on` (blood/panel/follow.blood) puts the files in `Content/Mods` and writes
//! `live-mod-reload.req` (`<request id> <mod id>[,<mod id>]`). A worker thread hashes and stages
//! them; then one game-thread pass copies what changed onto the loaded classes and items
//! (`game_toolkit::mod_reload` says how, and why loading the mod again would do nothing). Only a
//! change to the mod's own lists builds the game's merged data again, sliced over ticks like a
//! live mod add. `live-mod-reload.res` answers the request, `live-mods-shown.kv` records which
//! content the map shows, and each client hears `modshown <id> <sha256>`; its payload carries
//! the same files and puts them in the same way.
use ark_contracts::kv::{json_clean, kv_get, parse_kv};
use ark_contracts::paths::LIVE_MODS_SHOWN_KV;
use game_toolkit::mod_reload::{Report, Staged, Step};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError};

/// `<request id> [<mod id>,...]`.
pub fn parse_request(text: &str) -> Option<(String, Vec<u64>)> {
    let (id, mods) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
    (!id.is_empty()).then(|| (id.to_string(), crate::plan::parse(mods)))
}

/// The content this process shows for each mod it reloaded in place.
pub fn shown(kv: &str, pid: u32) -> Vec<(u64, String)> {
    if kv_get(kv, "pid") != Some(pid.to_string().as_str()) {
        return Vec::new();
    }
    parse_kv(kv).into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect()
}

/// `kv` with mod `id` showing `hash`, read from disk at `at_ms`.
pub fn with_shown(kv: &str, pid: u32, id: u64, hash: &str, at_ms: u64) -> String {
    let mut map = parse_kv(kv);
    if map.get("pid") != Some(&pid.to_string()) {
        map.clear();
    }
    map.insert("pid".into(), pid.to_string());
    map.insert(id.to_string(), hash.into());
    map.insert(format!("{id}.at_ms"), at_ms.to_string());
    map.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

/// What each client hears, on joining and when a mod changed.
pub fn notices(dir: &Path) -> Vec<String> {
    let kv = std::fs::read_to_string(dir.join(LIVE_MODS_SHOWN_KV)).unwrap_or_default();
    shown(&kv, std::process::id()).iter().map(|(id, hash)| format!("modshown {id} {hash}")).collect()
}

/// A mod's new files, hashed and staged off the game thread. `None` when they are what it shows.
struct Ready {
    id: u64,
    hash: String,
    at_ms: u64,
    staged: Option<Staged>,
}

struct Job {
    request: String,
    ready: Receiver<Result<Vec<Ready>, String>>,
}

struct Applied {
    request: String,
    mods: Vec<Ready>,
    changed: usize,
    objects: usize,
    ms: f64,
}

pub enum Next {
    Nothing,
    Done,
    /// The game's merged data must be built again (`LoadGameMods`); [`Reloads::rebuilt`] ends it.
    Rebuild(String),
}

#[derive(Default)]
pub struct Reloads {
    asked: VecDeque<(String, Vec<u64>)>,
    job: Option<Job>,
    rebuilding: Option<Applied>,
    /// Mods whose values are in but whose rebuild failed: the next try rebuilds even though no value differs.
    owed: HashSet<u64>,
}

/// `{"id":..,"ok":..}` for the request.
pub fn answer(request: &str, outcome: Result<(usize, usize, f64), &str>) -> String {
    let id = json_clean(request);
    match outcome {
        Ok((changed, objects, ms)) => format!("{{\"id\":\"{id}\",\"ok\":true,\"changed\":{changed},\"objects\":{objects},\"ms\":{ms:.1}}}\n"),
        Err(why) => format!("{{\"id\":\"{id}\",\"ok\":false,\"error\":\"{}\"}}\n", json_clean(why)),
    }
}

impl Reloads {
    pub fn ask(&mut self, request: String, mods: Vec<u64>) {
        self.asked.push_back((request, mods));
    }

    /// The finished job, or the next one started; one at a time.
    fn poll(&mut self, start: impl FnOnce(Vec<u64>) -> Receiver<Result<Vec<Ready>, String>>) -> Option<(String, Result<Vec<Ready>, String>)> {
        if self.rebuilding.is_some() {
            return None;
        }
        if let Some(job) = &self.job {
            let result = match job.ready.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err("the staging thread died".into()),
            };
            return self.job.take().map(|j| (j.request, result));
        }
        let (request, mods) = self.asked.pop_front()?;
        self.job = Some(Job { request, ready: start(mods) });
        None
    }

    /// Whether these reports need the merged data built again.
    fn needs_rebuild(&self, done: &[(u64, Report)]) -> bool {
        done.iter().any(|(id, r)| r.rebuild || self.owed.contains(id))
    }
}

fn prepare(id: u64, loaded: &[u64], shown: Option<&str>, mods_dir: &Path, blocked: impl Fn(&str) -> Option<String>) -> Result<Ready, String> {
    let at_ms = ark_contracts::kv::now_unix_ms();
    let hash = ark_contracts::sha256::hash_mod_u64(mods_dir, id)?;
    let staged = match game_toolkit::mod_reload::step(loaded.contains(&id), shown, &hash) {
        Step::NotLoaded => return Err(format!("mod {id} is not running here")),
        Step::Current => None,
        Step::Reload => {
            if let Some(why) = blocked(&hash) {
                return Err(format!("mod {id} is blocked: {why}"));
            }
            let files = game_toolkit::mod_reload::read_mod(mods_dir, id)?;
            let folder = game_toolkit::mod_reload::cooked_folder(&files).ok_or("mod.info has no folder name")?;
            let staged = game_toolkit::mod_reload::stage(mods_dir, id, &folder, &hash, &files)?;
            game_toolkit::mod_reload::remove_stages(mods_dir, std::time::Duration::from_secs(3600));
            Some(staged)
        }
    };
    Ok(Ready { id, hash, at_ms, staged })
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_contracts::kv::atomic_write_logged;
    use ark_contracts::paths::{DEFAULT_MODS_REL_DIR, LIVE_MOD_RELOAD_RES};
    use ark_server_abi::offsets::{
        FMEMORY_FREE, FMEMORY_FREE_PROLOGUE, GET_OBJECTS_OF_CLASS, GET_OBJECTS_WITH_OUTER, GET_OBJECTS_WITH_OUTER_PROLOGUE,
        LOAD_PACKAGE, LOAD_PACKAGE_PROLOGUE, STATIC_FIND_OBJECT, prologue_ok,
    };
    use game_toolkit::call::transmute_addr;
    use game_toolkit::mod_reload::Engine;
    use std::time::Instant;

    fn name_text(at: usize) -> String {
        let index = game_toolkit::ptr::GamePtr::<u8>::new(at).and_then(|p| p.read_at::<i32>(0));
        index.and_then(ark_server_abi::reflect::name).unwrap_or_default()
    }

    fn engine() -> Result<Engine, String> {
        let known = [(LOAD_PACKAGE, LOAD_PACKAGE_PROLOGUE), (GET_OBJECTS_WITH_OUTER, GET_OBJECTS_WITH_OUTER_PROLOGUE), (FMEMORY_FREE, FMEMORY_FREE_PROLOGUE)];
        // SAFETY: fixed code addresses of the non-PIE server image.
        if !known.iter().all(|&(at, bytes)| unsafe { prologue_ok(at, bytes) }) {
            return Err("another server build: LoadPackage's first bytes don't match".into());
        }
        let object_class = ark_server_abi::world::root_uobject_class();
        if object_class == 0 {
            return Err("no engine yet".into());
        }
        // SAFETY: addresses checked above; `GetObjectsOfClass` starts with arkfix's detour, and `ark gate verify` checks it in the file.
        unsafe {
            Ok(Engine {
                load_package: transmute_addr(LOAD_PACKAGE),
                find_object: transmute_addr(STATIC_FIND_OBJECT),
                objects_with_outer: transmute_addr(GET_OBJECTS_WITH_OUTER),
                objects_of_class: transmute_addr(GET_OBJECTS_OF_CLASS),
                free: transmute_addr(FMEMORY_FREE),
                object_class,
                name_text,
            })
        }
    }

    impl Reloads {
        /// One pass on the game thread.
        pub fn step(&mut self, dir: &Path, active: &[u64], capable: &HashSet<Player>) -> Next {
            let polled = self.poll(|mods| {
                let (tx, rx) = std::sync::mpsc::channel();
                let (dir, active) = (dir.to_path_buf(), active.to_vec());
                std::thread::spawn(move || {
                    let kv = std::fs::read_to_string(dir.join(LIVE_MODS_SHOWN_KV)).unwrap_or_default();
                    let now = shown(&kv, std::process::id());
                    let one = |id: u64| {
                        let have = now.iter().find(|(i, _)| *i == id).map(|(_, h)| h.as_str());
                        prepare(id, &active, have, Path::new(DEFAULT_MODS_REL_DIR), |hash| ark_contracts::gate::mod_content_blocked(&dir, hash))
                    };
                    let _ = tx.send(mods.into_iter().map(one).collect());
                });
                rx
            });
            let Some((request, ready)) = polled else { return Next::Nothing };
            let started = Instant::now();
            let applied = ready.and_then(|mods| {
                let mut done = Vec::new();
                for m in &mods {
                    let Some(staged) = &m.staged else { continue };
                    let r = game_toolkit::mod_reload::reload(&engine()?, staged).map_err(|why| format!("mod {}: {why}", m.id))?;
                    eprintln!("livemods: mod {} in place: {} default(s) changed [{}], {} live object(s), new classes [{}]", m.id, r.changed.len(), r.changed.join(", "), r.objects, r.new_classes.join(", "));
                    if r.rebuild {
                        self.owed.insert(m.id);
                    }
                    done.push((m.id, r));
                }
                Ok((mods, done))
            });
            let (mods, done) = match applied {
                Ok(a) => a,
                Err(why) => {
                    eprintln!("livemods: mod reload {request} refused: {why}");
                    atomic_write_logged("livemods", &dir.join(LIVE_MOD_RELOAD_RES), &answer(&request, Err(&why)));
                    return Next::Done;
                }
            };
            let rebuild = self.needs_rebuild(&done);
            let label = done.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>().join(",");
            self.rebuilding = Some(Applied {
                request,
                mods,
                changed: done.iter().map(|(_, r)| r.changed.len()).sum(),
                objects: done.iter().map(|(_, r)| r.objects).sum(),
                ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            if rebuild {
                return Next::Rebuild(label);
            }
            self.rebuilt(dir, capable, Ok(0.0));
            Next::Done
        }

        /// Ends the reload in flight: records what the map shows, tells the clients, answers the request.
        /// A mount that belongs to no reload finds none and changes nothing.
        pub fn rebuilt(&mut self, dir: &Path, capable: &HashSet<Player>, longest_freeze_ms: Result<f64, String>) {
            let Some(a) = self.rebuilding.take() else { return };
            let outcome = match &longest_freeze_ms {
                Err(why) => Err(why.as_str()),
                Ok(freeze) => {
                    let path = dir.join(LIVE_MODS_SHOWN_KV);
                    for m in &a.mods {
                        self.owed.remove(&m.id);
                        let kv = std::fs::read_to_string(&path).unwrap_or_default();
                        atomic_write_logged("livemods", &path, &with_shown(&kv, std::process::id(), m.id, &m.hash, m.at_ms));
                        for &p in capable {
                            let _ = players::send(p, &format!("modshown {} {}", m.id, m.hash));
                        }
                    }
                    Ok((a.changed, a.objects, a.ms.max(*freeze)))
                }
            };
            eprintln!("livemods: mod reload {}: {}", a.request, answer(&a.request, outcome).trim());
            atomic_write_logged("livemods", &dir.join(LIVE_MOD_RELOAD_RES), &answer(&a.request, outcome));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOKS: u64 = 999_000_095;

    #[test]
    fn a_request_names_its_mods_and_a_bare_id_is_a_testmaps() {
        assert_eq!(parse_request("r1 999000095,7\n"), Some(("r1".into(), vec![BOOKS, 7])));
        assert_eq!(parse_request("r1\n"), Some(("r1".into(), vec![])));
        assert_eq!(parse_request(" \n"), None);
    }

    #[test]
    fn what_a_map_shows_belongs_to_its_process() {
        let kv = with_shown("", 10, BOOKS, "aa", 5);
        let kv = with_shown(&kv, 10, 7, "bb", 6);
        assert_eq!(shown(&kv, 10), vec![(7, "bb".into()), (BOOKS, "aa".into())]);
        assert_eq!(shown(&kv, 11), vec![], "a restarted map loaded the files itself");
        assert_eq!(shown(&with_shown(&kv, 11, 7, "cc", 9), 11), vec![(7, "cc".into())]);
        assert!(kv.contains("999000095.at_ms=5\n"));
    }

    #[test]
    fn changed_files_of_a_running_mod_are_staged_and_the_rest_are_not() {
        let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/mod/spell-book/dist");
        let mods = std::env::temp_dir().join(format!("livemods-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mods);
        std::fs::create_dir_all(mods.join("999000095")).unwrap();
        std::fs::copy(dist.join("999000095.mod"), mods.join("999000095.mod")).unwrap();
        // Its big files are pictures and sounds, which say nothing here and take the time.
        for f in std::fs::read_dir(dist.join("999000095")).unwrap().flatten().filter(|f| f.metadata().unwrap().len() < 100_000) {
            std::fs::copy(f.path(), mods.join("999000095").join(f.file_name())).unwrap();
        }
        let free = |_: &str| None;
        let first = prepare(BOOKS, &[BOOKS], None, &mods, free).unwrap();
        assert_eq!(first.staged.as_ref().unwrap().classes.len(), 7);
        assert!(prepare(BOOKS, &[BOOKS], Some(&first.hash), &mods, free).unwrap().staged.is_none(), "same content: nothing to do");

        std::fs::write(mods.join("999000095/T_DinoTome_Metal.uasset"), b"new art").unwrap();
        let second = prepare(BOOKS, &[BOOKS], Some(&first.hash), &mods, free).unwrap();
        assert_ne!(second.hash, first.hash);
        assert_ne!(second.staged.unwrap().folder, first.staged.unwrap().folder);

        assert!(prepare(BOOKS, &[], None, &mods, free).err().unwrap().contains("not running"));
        assert!(prepare(BOOKS, &[BOOKS], None, &mods, |_| Some("crashed".into())).err().unwrap().contains("blocked: crashed"));
        let _ = std::fs::remove_dir_all(&mods);
    }

    #[test]
    fn requests_run_one_at_a_time_and_a_failed_rebuild_is_still_owed() {
        let mut r = Reloads::default();
        r.ask("a".into(), vec![1]);
        r.ask("b".into(), vec![2]);
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(r.poll(|m| { assert_eq!(m, vec![1]); rx }).is_none());
        assert!(r.poll(|_| panic!("one at a time")).is_none());
        tx.send(Ok(vec![])).unwrap();
        assert_eq!(r.poll(|_| panic!("the first is ready")).unwrap().0, "a");
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(r.poll(|_| rx).is_none());
        drop(tx);
        assert!(r.poll(|_| panic!("the thread died")).unwrap().1.is_err());

        let same = [(1, Report::default())];
        assert!(!r.needs_rebuild(&same));
        r.owed.insert(1);
        assert!(r.needs_rebuild(&same));
        assert_eq!(answer("a", Err("no \"room\"")).matches("\"ok\":false").count(), 1);
        assert!(answer("a", Ok((2, 3, 1.25))).contains("\"changed\":2,\"objects\":3"));
    }
}
