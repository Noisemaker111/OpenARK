//! Blueprint targeting bytecode scanner (`dino-bpscan.req` -> `dino-bpscan.tsv`).
use super::{collect_specimens, controller, unstasis};
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{DINO_BPSCAN_REQ, DINO_BPSCAN_TSV};
use ark_server_abi::offsets::{PROP_LINK_NEXT, STRUCT_PROPERTY_LINK, STRUCT_SCRIPT, WORLD_AUTH_GAME_MODE};
use ark_server_abi::reflect;
use ark_server_abi::ue::read_tarray;
use ark_server_abi::world::game_world;
use std::collections::HashMap;
use std::path::Path;

/// Every native function or property on the dino and its AI controller that can give a wild
/// dino a target or change how it finds one.
pub fn targeting_needles(dino: usize, ctrl: usize) -> HashMap<usize, String> {
    let mut needles = HashMap::new();
    let fn_words = ["Aggro", "Target"];
    let prop_names = [
        "bUseOverlapTargetCheck",
        "bOnlyOverlapTargetCorpsesUnlessHasTarget",
        "bNotAllowedToFindTargets",
        "NaturalTargetingRange",
        "ForceTargetActor",
        "Target",
    ];
    for (obj, native) in [(dino, "PrimalDinoCharacter"), (ctrl, "PrimalDinoAIController")] {
        let cls = reflect::obj_class(obj);
        for c in reflect::class_chain(cls) {
            let cname = reflect::obj_name(c);
            if cname != native {
                continue;
            }
            for f in reflect::own_functions(c) {
                let n = reflect::obj_name(f);
                if fn_words.iter().any(|w| n.contains(w)) && !n.starts_with("Get") && !n.starts_with("Is") {
                    needles.insert(f, format!("{cname}.{n}()"));
                }
            }
        }
        let mut p = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p == 0 {
                break;
            }
            let n = reflect::obj_name(p);
            if prop_names.contains(&n.as_str()) {
                needles.insert(p, format!("{native}.{n}"));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
    }
    needles
}

pub fn script_refs(classes: &[usize], needles: &HashMap<usize, String>) -> Vec<String> {
    let mut hits = vec![];
    for &cls in classes {
        for c in reflect::class_chain(cls) {
            let cname = reflect::obj_name(c);
            for f in reflect::own_functions(c) {
                let (data, num) = unsafe { read_tarray(f + STRUCT_SCRIPT) };
                if data.is_null() || num < 8 {
                    continue;
                }
                let bytes = unsafe { std::slice::from_raw_parts(data, num) };
                let mut seen = vec![];
                for w in bytes.windows(8) {
                    let v = usize::from_le_bytes(w.try_into().unwrap());
                    if let Some(n) = needles.get(&v)
                        && !seen.contains(n)
                    {
                        seen.push(n.clone());
                    }
                }
                for n in seen {
                    hits.push(format!("{cname}.{} -> {n}", reflect::obj_name(f)));
                }
            }
        }
    }
    hits
}

pub fn bp_scan(dir: &Path) {
    let req = dir.join(DINO_BPSCAN_REQ);
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    let world = game_world();
    if world == 0 {
        return;
    }
    let gm = unsafe { *((world + WORLD_AUTH_GAME_MODE) as *const usize) };
    eprintln!(
        "probe: game mode {} AIForceOverlapCheck={:?} AIForceTargetPlayers={:?}",
        reflect::class_name(gm),
        reflect::get_bool(gm, "AIForceOverlapCheck"),
        reflect::get_bool(gm, "AIForceTargetPlayers"),
    );
    let mut lines = vec!["species\tclass\tbp_refs".to_string()];
    for entry in collect_specimens(world) {
        let dino = entry.specimens[0].ptr;
        unstasis(dino);
        let ctrl = controller(dino);
        if ctrl == 0 {
            lines.push(format!("{}\t{}\tno controller", entry.species, entry.class_name));
            continue;
        }
        let needles = targeting_needles(dino, ctrl);
        let hits = script_refs(&[reflect::obj_class(dino), reflect::obj_class(ctrl)], &needles);
        lines.push(format!(
            "{}\t{}\t{}",
            entry.species,
            entry.class_name,
            if hits.is_empty() { "-".to_string() } else { hits.join("; ") }
        ));
    }
    let body = lines.join("\n") + "\n";
    atomic_write_logged("probe", &dir.join(DINO_BPSCAN_TSV), &body);
    eprintln!("probe: bp scan done ({} classes)", lines.len() - 1);
}
