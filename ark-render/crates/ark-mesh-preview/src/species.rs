//! A species Blueprint turned into something drawable.

use crate::anim::{Anim, pose};
use crate::content::{Blueprint, Content};
use crate::material::{COLORS, Material};
use crate::math::{Transform, V3, add, mul, norm, qrot};
use crate::mesh::Mesh;
use crate::package::Value;
use crate::render::{Geometry, Point, Surface, View, render};
use ui_raster::Image;

#[derive(Clone, Debug)]
pub struct DinoSpec {
    /// `/Game/.../Rex_Character_BP.Rex_Character_BP_C`.
    pub species: String,
    /// Colour IDs per region; 0 keeps the material's own.
    pub colors: [u8; 6],
    /// The saddle item Blueprint, if worn.
    pub saddle: Option<String>,
    /// 1 for an adult; a baby is the species' `BabyScale` growing toward 1.
    pub growth: f32,
    /// Largest texture side to load.
    pub texture_size: usize,
}

impl DinoSpec {
    pub fn new(species: &str) -> Self {
        Self { species: species.into(), colors: [0; 6], saddle: None, growth: 1.0, texture_size: 1024 }
    }
}

pub struct Part {
    pub mesh: Mesh,
    pub materials: Vec<Material>,
}

pub struct Dino {
    pub name: String,
    /// The body first, then anything worn (posed by the body's bones).
    pub parts: Vec<Part>,
    pub anim: Option<Anim>,
    pub anim_path: Option<String>,
    /// Mesh component: facing and scale.
    pub component: Transform,
    pub colors: [u8; 6],
    pub notes: Vec<String>,
}

fn rotator(r: V3) -> [f32; 4] {
    // Pitch and roll are zero on creature meshes; yaw turns about +Z.
    let half = r[1].to_radians() * 0.5;
    [0.0, 0.0, half.sin(), half.cos()]
}

/// Loads a mesh and the materials of its slots, `overrides` replacing by slot.
pub fn load_part(content: &Content, mesh_path: &str, overrides: &[Value], size: usize, notes: &mut Vec<String>) -> Result<Part, String> {
    let mesh = Mesh::read(&*content.package(mesh_path)?).map_err(|e| format!("{mesh_path}: {e}"))?;
    let materials = mesh
        .materials
        .iter()
        .enumerate()
        .map(|(i, own)| {
            let chosen = match overrides.get(i) {
                Some(Value::Obj(Some(o))) => Some(o),
                _ => own.as_ref(),
            };
            match chosen.and_then(|m| content.target(m)) {
                Some(path) => Material::load(content, path, size, notes).unwrap_or_else(|e| {
                    notes.push(e);
                    Material::default()
                }),
                None => Material::default(),
            }
        })
        .collect();
    Ok(Part { mesh, materials })
}

/// How well a sequence name reads as "standing around". Lower is better; `None` is not one.
fn idle_rank(name: &str) -> Option<(usize, usize)> {
    let n = name.to_ascii_lowercase();
    if !n.contains("idle") {
        return None;
    }
    let off = ["sleep", "torpid", "swim", "fly", "air", "aim", "fall", "rid", "additive", "carr", "water", "sit", "climb", "break", "burrow", "submerge"];
    Some((off.iter().filter(|w| n.contains(*w)).count(), name.len()))
}

/// The animation Blueprint's own idle, else one from the folders beside the mesh.
fn find_idle(content: &Content, anim_blueprint: Option<&str>, mesh_path: &str) -> Vec<String> {
    let mut found: Vec<((usize, usize, usize), String)> = Vec::new();
    if let Some(pkg) = anim_blueprint.and_then(|p| content.package(p).ok()) {
        for i in 0..pkg.imports.len() {
            let Some(r) = pkg.resolve(-(i as i32) - 1) else { continue };
            if r.class == "AnimSequence"
                && let Some((off, len)) = idle_rank(&r.name)
                && let Some(target) = content.target(&r)
            {
                found.push(((off, 0, len), target.to_owned()));
            }
        }
    }
    let folder = mesh_path.rsplit_once('/').map_or("", |p| p.0);
    let parent = folder.rsplit_once('/').map_or("", |p| p.0);
    for dir in [folder.to_owned(), format!("{folder}/Animations"), format!("{parent}/Animations"), parent.to_owned()] {
        let Some(rel) = dir.strip_prefix("/Game/") else { continue };
        let Ok(entries) = std::fs::read_dir(content.root.join(rel)) else { continue };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            if let Some(stem) = file.strip_suffix(".uasset")
                && let Some((off, len)) = idle_rank(stem)
            {
                found.push(((off, 1, len), format!("{dir}/{stem}")));
            }
        }
    }
    found.sort();
    found.into_iter().map(|f| f.1).collect()
}

/// The mesh component a saddle item attaches, as `(mesh, material overrides)`.
fn saddle_mesh(content: &Content, item: &Blueprint) -> Option<(String, Vec<Value>)> {
    item.defaults.array("ActorClassAttachmentInfos").iter().find_map(|info| {
        let Value::Struct(info) = info else { return None };
        info.array("ItemAttachmentInfos").iter().find_map(|a| {
            let Value::Struct(a) = a else { return None };
            let component = item.components.get(&a.obj("ComponentToAttach")?.name)?;
            let mesh = content.target(component.obj("SkeletalMesh")?)?;
            Some((mesh.to_owned(), component.array("OverrideMaterials").to_vec()))
        })
    })
}

impl Dino {
    pub fn load(content: &Content, spec: &DinoSpec) -> Result<Self, String> {
        let bp = content.blueprint(&spec.species)?;
        let mesh_name = bp.defaults.obj("Mesh").map_or("CharacterMesh0", |m| m.name.as_str());
        let component = bp.components.get(mesh_name).ok_or_else(|| format!("{}: no mesh component", spec.species))?;
        let mesh_path = component
            .obj("SkeletalMesh")
            .and_then(|m| content.target(m))
            .ok_or_else(|| format!("{}: no skeletal mesh", spec.species))?
            .to_owned();
        let mut notes = Vec::new();
        let body = load_part(content, &mesh_path, component.array("OverrideMaterials"), spec.texture_size, &mut notes)?;

        let anim_bp = component.obj("AnimBlueprintGeneratedClass").and_then(|a| content.target(a));
        let mut anim = None;
        let mut anim_path = None;
        for candidate in find_idle(content, anim_bp, &mesh_path).into_iter().take(6) {
            match Anim::read(content, &candidate) {
                Ok(a) => {
                    anim = Some(a);
                    anim_path = Some(candidate);
                    break;
                }
                Err(e) => notes.push(e),
            }
        }
        if anim.is_none() {
            notes.push(format!("{}: no idle animation, drawn in its bind pose", spec.species));
        }

        let mut parts = vec![body];
        if let Some(saddle) = &spec.saddle {
            let item = content.blueprint(saddle)?;
            let (mesh, overrides) = saddle_mesh(content, &item).ok_or_else(|| format!("{saddle}: attaches no skeletal mesh"))?;
            parts.push(load_part(content, &mesh, &overrides, spec.texture_size, &mut notes)?);
        }

        let baby = bp.defaults.float("BabyScale").unwrap_or(0.1);
        let growth = spec.growth.clamp(0.0, 1.0);
        let size = if growth >= 1.0 { 1.0 } else { baby + (1.0 - baby) * growth };
        let scale = component.vector("RelativeScale3D").unwrap_or([1.0; 3]);
        let yaw = component.vector("RelativeRotation").unwrap_or([0.0, -90.0, 0.0]);
        let component = Transform { rot: rotator(yaw), pos: [0.0; 3], scale: mul(scale, size) };
        let name = bp.defaults.text("DescriptiveName").unwrap_or("Creature").to_owned();
        Ok(Self { name, parts, anim, anim_path, component, colors: spec.colors, notes })
    }

    pub fn anim_length(&self) -> f32 {
        self.anim.as_ref().map_or(0.0, |a| a.length)
    }

    fn geometry(&self, time: f32) -> Geometry<'_> {
        let mut geo = Geometry { points: Vec::new(), triangles: Vec::new(), surfaces: Vec::new() };
        let body = &self.parts[0].mesh;
        let posed = pose(&body.bones, self.anim.as_ref(), time);
        for (index, p) in self.parts.iter().enumerate() {
            let mesh = &p.mesh;
            let bind = pose(&mesh.bones, None, 0.0);
            // Worn meshes share the body's bones by name; extra bones follow their parent.
            let mut now: Vec<Transform> = Vec::with_capacity(mesh.bones.len());
            for (i, bone) in mesh.bones.iter().enumerate() {
                let found = if index == 0 { Some(i) } else { body.bones.iter().position(|b| b.name == bone.name) };
                now.push(match (found, bone.parent) {
                    (Some(b), _) => posed[b],
                    (None, Some(parent)) => Transform::compose(&now[parent], &bone.local),
                    (None, None) => bone.local,
                });
            }
            let base = geo.points.len() as u32;
            for v in &mesh.vertices {
                let (mut pos, mut normal, mut tangent) = ([0.0; 3], [0.0; 3], [0.0; 3]);
                let mut total = 0.0;
                for &(bone, weight) in v.bones.iter().filter(|b| b.1 > 0.0) {
                    let (from, to) = (&bind[usize::from(bone)], &now[usize::from(bone)]);
                    pos = add(pos, mul(to.point(from.unpoint(v.pos)), weight));
                    normal = add(normal, mul(to.direction(from.undirection(v.normal)), weight));
                    tangent = add(tangent, mul(to.direction(from.undirection(v.tangent)), weight));
                    total += weight;
                }
                let pos = if total > 0.0 { mul(pos, 1.0 / total) } else { v.pos };
                geo.points.push(Point {
                    pos: self.component.point(pos),
                    normal: norm(qrot(self.component.rot, normal)),
                    tangent: norm(qrot(self.component.rot, tangent)),
                    sign: v.sign,
                    uv: v.uv,
                });
            }
            for section in &mesh.sections {
                let Some(material) = p.materials.get(section.material) else { continue };
                let surface = geo.surfaces.len();
                // The game paints the creature's own mesh; a worn saddle keeps its material's colours.
                let worn = index > 0;
                let colors = std::array::from_fn(|i| match if worn { 0 } else { self.colors[i] } {
                    0 => material.colors[i].unwrap_or([1.0; 3]),
                    id => COLORS.get(usize::from(id)).copied().unwrap_or([1.0; 3]),
                });
                geo.surfaces.push(Surface { material, colors });
                for t in mesh.indices[section.indices.clone()].chunks_exact(3) {
                    geo.triangles.push(([base + t[0], base + t[1], base + t[2]], surface));
                }
            }
        }
        geo
    }

    /// Height and length in metres as it stands (1 unit is 1 cm).
    pub fn size_m(&self) -> (f32, f32) {
        let geo = self.geometry(0.0);
        let span = |k: usize| {
            let lo = geo.points.iter().map(|p| p.pos[k]).fold(f32::MAX, f32::min);
            let hi = geo.points.iter().map(|p| p.pos[k]).fold(f32::MIN, f32::max);
            (hi - lo).max(0.0) / 100.0
        };
        (span(2), span(0))
    }

    pub fn render(&self, time: f32, view: &View) -> Image {
        render(&self.geometry(time), view)
    }
}
