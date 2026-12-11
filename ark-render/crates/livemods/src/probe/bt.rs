//! BehaviorTree dumper listing each wild species' AI trees and Blueprint targeting nodes (`dino-bt.req`).
use super::bpscan::{script_refs, targeting_needles};
use super::{collect_specimens, controller, unstasis};
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{DINO_BT_REQ, DINO_BT_TXT};
use ark_server_abi::offsets::{BT_ROOT, BTCHILD_SIZE, BTCOMP_CHILDREN, BTCOMP_SERVICES, BTNODE_NAME};
use ark_server_abi::reflect;
use ark_server_abi::ue::{read_fstring_max, read_tarray};
use ark_server_abi::world::game_world;
use std::collections::HashMap;
use std::path::Path;

fn bt_label(node: usize) -> String {
    let name = unsafe { read_fstring_max(node + BTNODE_NAME, 512) };
    let cls = reflect::class_name(node);
    let mut label = if name.is_empty() { cls } else { format!("{cls} \"{name}\"") };
    if reflect::is_a(node, "BTTask_RunBehavior") {
        let asset = reflect::get::<usize>(node, "BehaviorAsset").unwrap_or(0);
        let prop = reflect::get_fstring(node, "ControllerProperty").unwrap_or_default();
        label.push_str(&format!(
            " -> {}{}",
            if asset != 0 { reflect::obj_name(asset) } else { "-".into() },
            if prop.is_empty() { String::new() } else { format!(" (controller.{prop})") }
        ));
    }
    label
}

fn note_class(classes: &mut Vec<usize>, node: usize) {
    let c = reflect::obj_class(node);
    if !classes.contains(&c) {
        classes.push(c);
    }
}

fn bt_dump(node: usize, depth: usize, out: &mut Vec<String>, classes: &mut Vec<usize>) {
    if node == 0 || depth > 24 {
        return;
    }
    note_class(classes, node);
    let pad = "  ".repeat(depth);
    out.push(format!("{pad}{}", bt_label(node)));
    let (sdata, snum) = unsafe { read_tarray(node + BTCOMP_SERVICES) };
    for i in 0..snum.min(32) {
        let sv = unsafe { *(sdata as *const usize).add(i) };
        note_class(classes, sv);
        out.push(format!("{pad}  [service] {}", bt_label(sv)));
    }
    let (cdata, cnum) = unsafe { read_tarray(node + BTCOMP_CHILDREN) };
    for i in 0..cnum.min(64) {
        let child = cdata as usize + i * BTCHILD_SIZE;
        let (ddata, dnum) = unsafe { read_tarray(child + 0x10) };
        for d in 0..dnum.min(32) {
            let dec = unsafe { *(ddata as *const usize).add(d) };
            note_class(classes, dec);
            out.push(format!("{pad}  [if] {}", bt_label(dec)));
        }
        let comp = unsafe { *(child as *const usize) };
        let task = unsafe { *((child + 8) as *const usize) };
        if comp != 0 {
            bt_dump(comp, depth + 1, out, classes);
        } else if task != 0 {
            note_class(classes, task);
            out.push(format!("{pad}  {}", bt_label(task)));
        }
    }
}

pub fn bt_scan(dir: &Path) {
    let req = dir.join(DINO_BT_REQ);
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    let world = game_world();
    if world == 0 {
        return;
    }
    let mut users: HashMap<usize, Vec<String>> = HashMap::new();
    let mut order = vec![];
    let mut needles = HashMap::new();
    for entry in collect_specimens(world) {
        let dino = entry.specimens[0].ptr;
        unstasis(dino);
        let ctrl = controller(dino);
        if ctrl == 0 {
            continue;
        }
        if needles.is_empty() {
            needles = targeting_needles(dino, ctrl);
        }
        for field in ["BehaviourTree", "HasEnemyTree", "NoEnemyTree", "FleeFromAttackTree"] {
            let tree = reflect::get::<usize>(ctrl, field).unwrap_or(0);
            if tree == 0 {
                continue;
            }
            if !users.contains_key(&tree) {
                order.push(tree);
            }
            users.entry(tree).or_default().push(format!("{}.{field}", entry.species));
        }
    }
    let mut out = vec![];
    let mut classes = vec![];
    for tree in order {
        out.push(format!("== {} <- {}", reflect::obj_name(tree), users[&tree].join(", ")));
        bt_dump(unsafe { *((tree + BT_ROOT) as *const usize) }, 1, &mut out, &mut classes);
    }
    out.push("== Blueprint tree nodes that reference targeting".into());
    for hit in script_refs(&classes, &needles) {
        out.push(format!("  {hit}"));
    }
    let body = out.join("\n") + "\n";
    atomic_write_logged("probe", &dir.join(DINO_BT_TXT), &body);
    eprintln!("probe: bt scan done");
}
