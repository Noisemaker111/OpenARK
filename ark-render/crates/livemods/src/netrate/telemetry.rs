//! Opt-in 1 Hz bone-motion and replication telemetry writer (`net-rate.jsonl` when `log=1`).
use super::plan::Knobs;
use ark_contracts::paths::NET_RATE_JSONL;
use ark_server_abi::offsets::{
    BIT_KINEMATICS_SLEEPING, BIT_UPDATED_KINEMATICS, MESH_FLAGS_874, MESH_FLAGS_A10,
    MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8, read_tick_flags,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::to_local;
use ark_server_abi::world::{actor_location_yaw, bone_world};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

pub struct TelemetryInput<'a> {
    pub dir: &'a Path,
    pub knobs: Knobs,
    pub world_time: f64,
    pub players_n: usize,
    pub conns: &'a [i32],
    pub near_rates: &'a [(usize, f32)],
    pub animated_n: usize,
    pub anim_registered: usize,
    pub anim_enabled: usize,
    pub anim_has_inst: usize,
    pub raised_n: usize,
    pub reenforced_n: usize,
    pub restored_n: usize,
    pub ms: f64,
}

pub fn write_sample(inp: &TelemetryInput<'_>, last_bone_local: &mut HashMap<usize, [f32; 3]>) {
    let mut anim_kin = 0usize;
    let mut anim_kin_sleep = 0usize;
    let mut anim_moved = 0usize;
    let mut anim_sampled = 0usize;
    let mut anim_max_cm = 0.0f32;
    let mut sample_note = String::new();
    let mut next_bones: HashMap<usize, [f32; 3]> = HashMap::new();

    for &(c, _) in inp.near_rates {
        if let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0) {
            let fa10 = unsafe { *((mesh + MESH_FLAGS_A10) as *const u32) };
            if fa10 & BIT_UPDATED_KINEMATICS != 0 {
                anim_kin += 1;
            }
            if fa10 & BIT_KINEMATICS_SLEEPING != 0 {
                anim_kin_sleep += 1;
            }
            let cls = reflect::class_name(c);
            let bone_name = if cls.contains("Raptor") {
                Some("Cnt_Head_JNT_SKL")
            } else if cls.contains("Para_") {
                Some("c_head")
            } else {
                None
            };
            if let (Some(bname), Some((at, yaw))) = (bone_name, actor_location_yaw(c))
                && let Some(bw) = bone_world(c, bname)
            {
                let bl = to_local(at, yaw, bw);
                anim_sampled += 1;
                let mut delta = 0.0f32;
                if let Some(&prev) = last_bone_local.get(&c) {
                    delta = ((bl[0] - prev[0]).powi(2) + (bl[1] - prev[1]).powi(2) + (bl[2] - prev[2]).powi(2)).sqrt();
                    anim_max_cm = anim_max_cm.max(delta);
                    if delta > 0.5 {
                        anim_moved += 1;
                    }
                }
                if sample_note.is_empty() {
                    let uf = reflect::get::<u8>(mesh, "MeshComponentUpdateFlag").unwrap_or(255);
                    let f874 = unsafe { *((mesh + MESH_FLAGS_874) as *const u32) };
                    let tf = unsafe { read_tick_flags(mesh) };
                    let skip_str = match reflect::get::<usize>(mesh, "AnimScriptInstance")
                        .filter(|&a| a != 0)
                        .and_then(|a| reflect::get_bool(a, "bSkipAnimGraph"))
                    {
                        Some(true) => "true",
                        Some(false) => "false",
                        None => "null",
                    };
                    let rel_age = inp.world_time - unsafe { *((mesh + MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8) as *const f64) };
                    sample_note = format!(
                        ",\"sample\":{{\"cls\":\"{cls}\",\"uf\":{uf},\"f874\":\"{f874:#x}\",\"fa10\":\"{fa10:#x}\",\"tf\":\"{tf:#x}\",\"skip\":{skip_str},\"rel_age\":{rel_age:.2},\"bl\":[{:.1},{:.1},{:.1}],\"d_cm\":{delta:.1}}}",
                        bl[0], bl[1], bl[2]
                    );
                }
                next_bones.insert(c, bl);
            }
        }
    }
    *last_bone_local = next_bones;

    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let line = format!(
        "{{\"t\":{unix:.3},\"rate\":{},\"near_hz\":{},\"players\":{},\"conn_speeds\":{:?},\"near\":{},\"raised\":{},\"reenforced\":{},\"restored\":{},\"animated\":{},\"anim_reg\":{},\"anim_en\":{},\"anim_inst\":{},\"anim_kin\":{},\"anim_sleep\":{},\"anim_sampled\":{},\"anim_moved\":{},\"anim_max_cm\":{anim_max_cm:.1}{sample_note},\"ms\":{:.3}}}\n",
        inp.knobs.rate.unwrap_or(0),
        inp.knobs.near_hz.unwrap_or(0.0),
        inp.players_n,
        inp.conns,
        inp.near_rates.len(),
        inp.raised_n,
        inp.reenforced_n,
        inp.restored_n,
        inp.animated_n,
        inp.anim_registered,
        inp.anim_enabled,
        inp.anim_has_inst,
        anim_kin,
        anim_kin_sleep,
        anim_sampled,
        anim_moved,
        inp.ms,
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(inp.dir.join(NET_RATE_JSONL)) {
        let _ = f.write_all(line.as_bytes());
    }
}
