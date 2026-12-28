//! The held Dino Book as the survivor sees it, offline: the cooked book mesh posed by the same code
//! the game runs, seen by a 90 degree first-person eye, with its pages drawn where the game draws
//! them. No arms: they are the survivor's own mesh. No species icon: the game reads it at run time,
//! so the page shows the glyph it falls back to. `OPENARK_SPELL_DINO=<n>` turns to the n-th sample dino.

use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::FontKind;
use crate::preview::ark;
use crate::spell_book::glyph_draw::GroundPreviewProjector;
use crate::spell_book::rune::{DEFAULT_STAGE_LEVELS, Rune, draw_rune};
use crate::spell_book::motes::{Life, MoteStage, Motes, Symbol, draw_motes};
use crate::spell_book::{BookModel, glyph_spec_for, pages, sample_book};
use ark_mesh_preview::content::Content;
use ark_mesh_preview::material::COLORS;
use ark_mesh_preview::mesh::Mesh;
use ark_mesh_preview::package::Package;
use ark_mesh_preview::texture::Texture;
use dino_motion::math::{Quat, Transform, Vec3};
use dino_motion::skeleton::{BoneInfo, Skeleton, SurvivorRig};
use dino_motion::spell_book::{BookAct, page_corners, pose_held_book};
use std::path::PathBuf;
use ui_raster::Image;

/// ARK's colour table is linear; a swatch shows it gamma-encoded, as the game's UI does.
fn swatch_color(id: u8) -> Option<Color> {
    let c = COLORS.get(id as usize)?;
    let srgb = |v: f32| if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    Some(Color::rgba(srgb(c[0]), srgb(c[1]), srgb(c[2]), 1.0))
}

/// The book mesh and its colour texture as `cook.ts` cooked them, from the repo.
fn book_mesh(tier: u8) -> Result<(Mesh, Texture), String> {
    let name = ["Metal", "Fab", "Tek"][usize::from(tier.clamp(1, 3) - 1)];
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/mod/spell-book/dist/999000095");
    let mesh = Mesh::read(&Package::read(&dir.join(format!("SK_DinoBook_{name}.uasset")))?)?;
    let tex = Texture::read(&Package::read(&dir.join(format!("T_DinoBook_{name}_D.uasset")))?, 1024)?;
    Ok((mesh, tex))
}

/// The posed book, `w` x `h`, clear where it is not: component space is (-right, forward, up) from
/// the eye.
fn held_book(tier: u8, act: BookAct, w: usize, h: usize) -> Result<Image, String> {
    let (mesh, tex) = book_mesh(tier)?;
    let mut skel = Skeleton { bones: Vec::new(), ref_pose: Vec::new() };
    for b in &mesh.bones {
        skel.bones.push(BoneInfo { name: b.name.clone(), parent: b.parent.map_or(-1, |p| p as i32) });
        let l = &b.local;
        skel.ref_pose.push(Transform::new(Quat::from_arr(l.rot), Vec3::new(l.pos[0], l.pos[1], l.pos[2]), Vec3::new(l.scale[0], l.scale[1], l.scale[2])));
    }
    let arms = SurvivorRig::from_skeleton(&skel).ok_or("the book mesh has no arm bones")?;
    let ref_cs = skel.ref_space_bases();
    let mut local = skel.ref_pose.clone();
    pose_held_book(&skel, &arms, &ref_cs, &mut local, act);
    let mut posed = Vec::new();
    skel.fill_space_bases(&local, &mut posed);

    let points: Vec<(Vec3, Vec3)> = mesh
        .vertices
        .iter()
        .map(|v| {
            let (mut at, mut normal) = (Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 0.0));
            for &(bone, weight) in v.bones.iter().filter(|b| b.1 > 0.0) {
                let (to, from) = (posed[usize::from(bone)], ref_cs[usize::from(bone)]);
                let back = from.quat().conj();
                let inside = back.rotate(Vec3::new(v.pos[0], v.pos[1], v.pos[2]) - from.translation());
                at = at + to.transform_point(inside) * weight;
                normal = normal + to.quat().rotate(back.rotate(Vec3::new(v.normal[0], v.normal[1], v.normal[2]))) * weight;
            }
            (at, normal)
        })
        .collect();

    let mut rgba = vec![0u8; w * h * 4];
    let mut depth = vec![0.0f32; w * h];
    let half = w as f32 * 0.5;
    let light = Vec3::new(0.35, -0.6, 0.72);
    for tri in mesh.indices.chunks_exact(3) {
        let i = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if i.iter().any(|&i| points[i].0.y < 2.0) {
            continue;
        }
        let s = i.map(|i| {
            let p = points[i].0;
            [half - p.x / p.y * half, h as f32 * 0.5 - p.z / p.y * half, 1.0 / p.y]
        });
        let area = (s[1][0] - s[0][0]) * (s[2][1] - s[0][1]) - (s[2][0] - s[0][0]) * (s[1][1] - s[0][1]);
        if area.abs() < 1e-6 {
            continue;
        }
        let span = |axis: usize, max: usize| {
            let lo = s.iter().map(|p| p[axis]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
            let hi = s.iter().map(|p| p[axis]).fold(f32::MIN, f32::max).ceil().clamp(0.0, max as f32) as usize;
            lo..hi
        };
        for y in span(1, h) {
            for x in span(0, w) {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let edge = |a: [f32; 3], b: [f32; 3]| ((b[0] - a[0]) * (py - a[1]) - (px - a[0]) * (b[1] - a[1])) / area;
                let k = [edge(s[1], s[2]), edge(s[2], s[0]), edge(s[0], s[1])];
                if k.iter().any(|&k| k < 0.0) {
                    continue;
                }
                let z = k[0] * s[0][2] + k[1] * s[1][2] + k[2] * s[2][2];
                if z <= depth[y * w + x] {
                    continue;
                }
                depth[y * w + x] = z;
                let c = [0, 1, 2].map(|n| k[n] * s[n][2] / z);
                let uv = |a: usize| c[0] * mesh.vertices[i[0]].uv[a] + c[1] * mesh.vertices[i[1]].uv[a] + c[2] * mesh.vertices[i[2]].uv[a];
                let texel = tex.sample(uv(0), uv(1), 0);
                let normal = (points[i[0]].1 * c[0] + points[i[1]].1 * c[1] + points[i[2]].1 * c[2]).normalized_or(light);
                let lit = 0.55 + 0.45 * normal.dot(light).abs();
                for n in 0..3 {
                    rgba[(y * w + x) * 4 + n] = (texel[n] * lit * 255.0).clamp(0.0, 255.0) as u8;
                }
                rgba[(y * w + x) * 4 + 3] = 255;
            }
        }
    }
    Ok(Image { w: w as u32, h: h as u32, rgba })
}

fn book_model(tier: u8) -> BookModel {
    let mut m = sample_book();
    m.book_tier = tier;
    m.max_capacity = if tier == 3 { 7 } else { 5 };
    let said = ark_contracts::dino_books::lines(tier, &crate::spell_book::sample_facts());
    for e in &mut m.entries {
        e.lines.clone_from(&said);
        for s in e.color_regions.iter_mut().flatten() {
            s.color = swatch_color(s.id);
        }
    }
    pictures(&mut m);
    m.selected = std::env::var("OPENARK_SPELL_DINO").ok().and_then(|v| v.parse().ok()).unwrap_or(0).min(m.entries.len() - 1);
    m
}

/// The book in the hands during `act`, showing `m`, with the pages on it once they are open.
fn show(list: &mut DrawList, mut m: BookModel, act: BookAct) {
    let (w, h) = (list.clip_x, list.clip_y);
    match held_book(m.book_tier, act, w as usize, h as usize) {
        Ok(book) => {
            ark::set_portrait(2, book);
            list.draw_textured_rect(0.0, 0.0, w, h, 0.5, 0.5, 0.5, 0.5, 0.0, Color::hex(0xFFFFFF, 1.0), TextureRef::InspectRenderTarget { native_res: 2 });
        }
        Err(e) => eprintln!("preview: {e}"),
    }
    let Some(at) = page_corners(act) else { return };
    let screen = |p: [f32; 3]| [w * 0.5 + p[1] / p[0] * w * 0.5, h * 0.5 - p[2] / p[0] * w * 0.5];
    m.turn = at.turn;
    pages::draw_pages(list, &m, [at.left.map(screen), at.right.map(screen)]);
}

/// The client pictures each dino with ARK's species icon, which the free server's files lack. The
/// pictures here are ARK's own inked heads for the saddle slot, so the boxes can be judged; a species
/// without one is named in its box, as the client does before its picture loads.
fn pictures(m: &mut BookModel) {
    let Ok(content) = Content::find() else { return };
    for (i, e) in m.entries.iter().enumerate() {
        let head = match e.species_name.as_str() {
            "Rex" => "TRex",
            "Sauropod" | "Brontosaurus" => "Brontosaurus",
            "Argentavis" => "Argentavis",
            other => other,
        };
        match ark_mesh_preview::ui::image(&content, &format!("/Game/PrimalEarth/UI/Empty_{head}Head_Icon")) {
            Ok(image) => {
                ark::set_portrait(20 + i, image);
                m.icons.insert(e.spell_id, TextureRef::InspectRenderTarget { native_res: 20 + i });
            }
            Err(e) => eprintln!("preview: {e}"),
        }
    }
}
const OPEN: BookAct = BookAct::Read { held_s: 9.0, turn: 1.0 };

pub fn metal_scene(list: &mut DrawList) {
    show(list, book_model(1), OPEN);
}

pub fn fab_scene(list: &mut DrawList) {
    show(list, book_model(2), OPEN);
}

pub fn tek_scene(list: &mut DrawList) {
    show(list, book_model(3), OPEN);
}

/// Every box of the first book taken.
pub fn full_scene(list: &mut DrawList) {
    let mut m = book_model(1);
    for e in m.entries.iter_mut().take(m.max_capacity) {
        e.in_book = true;
    }
    pictures(&mut m);
    show(list, m, OPEN);
}

pub fn empty_scene(list: &mut DrawList) {
    let mut m = book_model(1);
    m.entries.clear();
    m.selected = 0;
    show(list, m, OPEN);
}

/// Waking and turning, as four frames of one picture.
fn strip(list: &mut DrawList, m: &BookModel, acts: [(&str, BookAct); 4]) {
    let (w, h) = (list.clip_x * 0.5, list.clip_y * 0.5);
    for (i, (label, act)) in acts.into_iter().enumerate() {
        let (x, y) = ((i % 2) as f32 * w, (i / 2) as f32 * h);
        let mut frame = DrawList::new(list.clip_x, list.clip_y);
        let mut model = m.clone();
        model.anim_time_s += i as f32;
        match held_book(model.book_tier, act, w as usize, h as usize) {
            Ok(book) => {
                ark::set_portrait(10 + i, book);
                list.draw_textured_rect(x, y, w, h, 0.5, 0.5, 0.5, 0.5, 0.0, Color::hex(0xFFFFFF, 1.0), TextureRef::InspectRenderTarget { native_res: 10 + i });
            }
            Err(e) => eprintln!("preview: {e}"),
        }
        if let Some(at) = page_corners(act) {
            let screen = |p: [f32; 3]| [w * 0.5 + p[1] / p[0] * w * 0.5, h * 0.5 - p[2] / p[0] * w * 0.5];
            model.turn = at.turn;
            pages::draw_pages(&mut frame, &model, [at.left.map(screen), at.right.map(screen)]);
            pages::transform(&mut frame, |px, py| (x + px, y + py));
            list.cmds.extend(frame.cmds);
        }
        list.draw_styled_text(x + 24.0, y + 28.0, label, TextStyle::HeaderGoBold, FontKind::Big, 1.0, Color::hex(0xFFFFFF, 1.0), TextAlign::Left, true);
    }
}

pub fn wake_scene(list: &mut DrawList) {
    let at = |held_s| BookAct::Read { held_s, turn: 1.0 };
    strip(list, &book_model(1), [("0.00 s", at(0.0)), ("0.30 s", at(0.3)), ("0.72 s", at(0.72)), ("1.10 s", at(1.1))]);
}

pub fn turn_scene(list: &mut DrawList) {
    let at = |turn| BookAct::Read { held_s: 9.0, turn };
    let mut m = book_model(1);
    m.selected = 1;
    strip(list, &m, [("turn 0.15", at(0.15)), ("turn 0.40", at(0.4)), ("turn 0.70", at(0.7)), ("flat", at(1.0))]);
}

/// Species as unlike each other as ARK has, with the head that stands for each
/// offline, how ARK's flags say it lives, and a level.
const LEARNERS: [(&str, &str, Life, u8); 6] = [
    ("Rex_Character_BP_C", "TRex", Life::Hunts, 4),
    ("Dodo_Character_BP_C", "Dodo", Life::Grazes, 1),
    ("Sauropod_Character_BP_C", "Brontosaurus", Life::Grazes, 5),
    ("Argent_Character_BP_C", "Argentavis", Life::Flies, 3),
    ("Megalodon_Character_BP_C", "Megalodon", Life::Swims, 2),
    ("Ankylo_Character_BP_C", "Ankylosaurus", Life::Grazes, 3),
];

/// The learner's symbol, its head loaded into preview slot `slot`.
fn learner(slot: usize, (class, head, life, rank): (&str, &str, Life, u8)) -> Symbol {
    let image = Content::find().map_err(|e| e.to_string()).and_then(|content| ark_mesh_preview::ui::image(&content, &format!("/Game/PrimalEarth/UI/Empty_{head}Head_Icon")));
    let icon = match image {
        Ok(image) => {
            ark::set_portrait(40 + slot, image);
            TextureRef::InspectRenderTarget { native_res: 40 + slot }
        }
        Err(e) => {
            eprintln!("preview: {e}");
            TextureRef::InspectRenderTarget { native_res: 0 }
        }
    };
    Symbol { icon, species: glyph_spec_for(class, None).rune_seed, life, rank }
}

/// Six readings on one sheet, each a label, a stage and its clock. The dark egg stands in for the
/// creature's body and hides what passes behind it, as the game's trace does.
fn readings(list: &mut DrawList, stages: [(String, MoteStage, f32); 6]) {
    const EYE: [f32; 3] = [0.0, 0.0, 200.0];
    const BODY: [f32; 3] = [700.0, 0.0, 130.0];
    const RADIUS: f32 = 110.0;
    const HALF: f32 = 130.0;
    let (w, h) = (list.clip_x / 3.0, list.clip_y * 0.5);
    let behind = |p: [f32; 3]| {
        // Where the ray from the eye first meets the body, as a share of the way to `p`.
        let o: [f32; 3] = core::array::from_fn(|i| (EYE[i] - BODY[i]) / [RADIUS, RADIUS, HALF][i]);
        let d: [f32; 3] = core::array::from_fn(|i| (p[i] - EYE[i]) / [RADIUS, RADIUS, HALF][i]);
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (a, b, c) = (dot(d, d), 2.0 * dot(o, d), dot(o, o) - 1.0);
        let root = b * b - 4.0 * a * c;
        root > 0.0 && (-b - root.sqrt()) / (2.0 * a) < 0.99
    };
    for (i, (label, stage, time_s)) in stages.into_iter().enumerate() {
        let (x, y) = ((i % 3) as f32 * w, (i / 3) as f32 * h);
        let mut frame = DrawList::new(w, h);
        // Screen right is +Y and up is +Z, for a 90 degree eye looking along +X.
        let aspect = w / h;
        let vp = [[0.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 0.0], [0.0, aspect, 0.0, 0.0], [0.0, -EYE[2] * aspect, 0.0, 0.0]];
        let egg: Vec<[TriVert; 3]> = (0..48)
            .map(|k| {
                let rim = |k: usize| {
                    let a = k as f32 / 48.0 * std::f32::consts::TAU;
                    let at = [w * 0.5 + a.cos() * RADIUS / BODY[0] * w * 0.5, h * 0.5 - (BODY[2] - EYE[2] + a.sin() * HALF) / BODY[0] * w * 0.5];
                    TriVert::new(at[0], at[1], 0.0, 0.0, Color::hex(0x1C3038, 1.0))
                };
                let mid = TriVert::new(w * 0.5, h * 0.5 - (BODY[2] - EYE[2]) / BODY[0] * w * 0.5, 0.0, 0.0, Color::hex(0x35525C, 1.0));
                [mid, rim(k), rim(k + 1)]
            })
            .collect();
        frame.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Translucent, tris: egg });
        let motes = Motes { stage, pos: BODY, radius_uu: RADIUS * 1.5, color: [1.0, 0.72, 0.36], seed: 7, time_s };
        draw_motes(&mut frame, &motes, vp, &|p| !behind(p));
        pages::transform(&mut frame, |px, py| (x + px, y + py));
        list.cmds.extend(frame.cmds);
        list.draw_styled_text(x + 24.0, y + 28.0, &label, TextStyle::HeaderGoBold, FontKind::Big, 1.0, Color::hex(0xFFFFFF, 1.0), TextAlign::Left, true);
    }
}

/// Six very different species part way through being learned.
pub fn learning_scene(list: &mut DrawList) {
    let stages = core::array::from_fn(|i| {
        let symbol = learner(i, LEARNERS[i]);
        let label = format!("{}  -  level stage {}  -  {:?}", LEARNERS[i].1, symbol.rank, symbol.gait());
        (label, MoteStage::Learn { progress: 0.75, height_uu: 130.0, symbol }, 3.3)
    });
    readings(list, stages);
}

/// One species from the first moment to learned, and the quick reading a ping gives.
pub fn learning_steps_scene(list: &mut DrawList) {
    let symbol = learner(0, LEARNERS[0]);
    let learn = |progress| MoteStage::Learn { progress, height_uu: 130.0, symbol };
    readings(list, [
        ("progress 10%".into(), learn(0.1), 0.6),
        ("progress 50%".into(), learn(0.5), 3.0),
        ("progress 95%".into(), learn(0.95), 5.7),
        ("learned, drawing together".into(), MoteStage::Learned { height_uu: 130.0, symbol }, 0.3),
        ("learned".into(), MoteStage::Learned { height_uu: 130.0, symbol }, 0.7),
        ("pinged when already known".into(), MoteStage::Scan { progress: 0.5, height_uu: 130.0, symbol }, 0.8),
    ]);
}

/// One dino's rune at all five stages, and the shiny one, laid on the ground.
pub fn rune_sheet(list: &mut DrawList) {
    let spec = glyph_spec_for("Rex_Character_BP_C", None);
    let (w, h) = (list.clip_x / 3.0, list.clip_y / 2.0);
    let [a, b, c, d] = DEFAULT_STAGE_LEVELS;
    let labels = [
        format!("Stage 1  -  level 1 to {a}"),
        format!("Stage 2  -  level {} to {b}", a + 1),
        format!("Stage 3  -  level {} to {c}", b + 1),
        format!("Stage 4  -  level {} to {d}", c + 1),
        format!("Stage 5  -  level {} and up", d + 1),
        "Shiny".to_string(),
    ];
    for (i, label) in labels.iter().enumerate() {
        let (x, y) = ((i % 3) as f32 * w, (i / 3) as f32 * h);
        let radius = w * 0.19;
        let proj = GroundPreviewProjector { cx: x + w * 0.5, cy: y + h * 0.57, radius, cam_pitch_deg: 52.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
        let shiny = i == 5;
        let stage = if shiny { 4 } else { i as u8 + 1 };
        draw_rune(list, Rune::Dino { spec: &spec, stage, shiny }, &proj, radius, 1.3, 1.0);
        list.draw_styled_text(x + w * 0.5, y + h * 0.055, label, TextStyle::HeaderGoBold, FontKind::Big, 1.5, Color::rgba(1.0, 1.0, 1.0, 1.0), TextAlign::Center, true);
    }
}

