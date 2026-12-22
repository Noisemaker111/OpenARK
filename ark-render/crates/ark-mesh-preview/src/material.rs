//! A material instance chain's textures and colour parameters, and ARK's creature colourisation.

use crate::content::Content;
use crate::math::V3;
use crate::package::Value;
use crate::texture::Texture;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub struct Material {
    pub diffuse: Option<Arc<Texture>>,
    /// Which colour region each texel belongs to.
    pub mask: Option<Arc<Texture>>,
    pub normal: Option<Arc<Texture>>,
    /// `_l`: specular in red, roughness in blue.
    pub surface: Option<Arc<Texture>>,
    /// `_r`: standalone linear roughness map (human skin, armor, environment rocks/sand).
    pub roughness: Option<Arc<Texture>>,
    /// `Color0..5`, linear.
    pub colors: [Option<V3>; 6],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Slot {
    Diffuse,
    Mask,
    Normal,
    Surface,
    Roughness,
}

/// From the parameter's name, else from the texture's own `_d`/`_m`/`_n`/`_l`/`_r` suffix.
fn classify(param: &str, texture: &str) -> Option<Slot> {
    let p = param.to_ascii_lowercase();
    if p.contains("detail") || p.contains("dirt") || p.contains("blood") || p.contains("wound") || p.contains("emissive") {
        return None;
    }
    if p.contains("coloriz") || p.contains("colormask") || p.contains("color mask") {
        return Some(Slot::Mask);
    }
    if p.contains("normal") {
        return Some(Slot::Normal);
    }
    if p.contains("albedo") || p.contains("diffuse") || p.contains("basecolor") || p.contains("base color") {
        return Some(Slot::Diffuse);
    }
    if p.contains("roughness") {
        return Some(Slot::Roughness);
    }
    if p.contains("material map") || p.contains("specular") {
        return Some(Slot::Surface);
    }
    let t = texture.to_ascii_lowercase();
    let ends = |s: &[&str]| s.iter().any(|s| t.ends_with(s));
    if ends(&["_d", "_diffuse", "_albedo"]) {
        Some(Slot::Diffuse)
    } else if ends(&["_m", "_mask"]) {
        Some(Slot::Mask)
    } else if ends(&["_n", "_normal"]) {
        Some(Slot::Normal)
    } else if ends(&["_l"]) {
        Some(Slot::Surface)
    } else if ends(&["_r"]) {
        Some(Slot::Roughness)
    } else {
        None
    }
}

#[derive(Default)]
struct Chain {
    textures: HashMap<Slot, String>,
    colors: [Option<V3>; 6],
}

fn walk(content: &Content, path: &str, depth: u32, chain: &mut Chain) -> Result<(), String> {
    let pkg = content.package(path)?;
    if let Some(export) = pkg.export_of_class("MaterialInstanceConstant") {
        let (props, _) = pkg.properties(export)?;
        // A child's parameter wins, so only fill what is still unset on the way up.
        for v in props.array("TextureParameterValues") {
            let Value::Struct(s) = v else { continue };
            let Some(tex) = s.obj("ParameterValue") else { continue };
            if let (Some(slot), Some(target)) = (classify(s.text("ParameterName").unwrap_or(""), &tex.name), content.target(tex)) {
                chain.textures.entry(slot).or_insert_with(|| target.to_owned());
            }
        }
        for v in props.array("VectorParameterValues") {
            let Value::Struct(s) = v else { continue };
            let index = s.text("ParameterName").and_then(|n| n.strip_prefix("Color")).and_then(|n| n.parse::<usize>().ok());
            if let (Some(i @ 0..6), Some(Value::Color(c))) = (index, s.get("ParameterValue")) {
                chain.colors[i].get_or_insert([c[0], c[1], c[2]]);
            }
        }
        if let Some(parent) = props.obj("Parent").and_then(|p| content.target(p))
            && depth < 8
            && content.exists(parent)
        {
            walk(content, parent, depth + 1, chain)?;
        }
    } else {
        // A compiled base material keeps no graph: its textures are its imports.
        for im in pkg.imports.iter().enumerate().filter(|(_, i)| i.class_name == "Texture2D") {
            let Some(r) = pkg.resolve(-(im.0 as i32) - 1) else { continue };
            if let (Some(slot), Some(target)) = (classify("", &r.name), content.target(&r)) {
                chain.textures.entry(slot).or_insert_with(|| target.to_owned());
            }
        }
    }
    Ok(())
}

impl Material {
    /// Missing textures stay `None` and are reported in `notes`.
    pub fn load(content: &Content, path: &str, max_texture: usize, notes: &mut Vec<String>) -> Result<Self, String> {
        let mut chain = Chain::default();
        walk(content, path, 0, &mut chain)?;
        let mut texture = |slot: Slot| {
            let target = chain.textures.get(&slot)?;
            match content.package(target).and_then(|p| Texture::read(&p, max_texture)) {
                Ok(t) => Some(Arc::new(t)),
                Err(e) => {
                    notes.push(format!("{target}: {e}"));
                    None
                }
            }
        };
        let (diffuse, mask, normal, surface, roughness) = (
            texture(Slot::Diffuse),
            texture(Slot::Mask),
            texture(Slot::Normal),
            texture(Slot::Surface),
            texture(Slot::Roughness),
        );
        if diffuse.is_none() {
            notes.push(format!("{path}: no diffuse texture"));
        }
        Ok(Self { diffuse, mask, normal, surface, roughness, colors: chain.colors })
    }
}

/// How ARK's creature master material paints a texel (read out of its compiled pixel shader):
/// the mask's pure and mixed channels weigh the six regions, the paint multiplies the diffuse and
/// gains 1.2x saturation, and whatever no region claims keeps the diffuse.
pub fn colorize(diffuse: V3, mask: V3, colors: &[V3; 6]) -> V3 {
    let [r, g, b] = mask;
    let sat = |v: f32| v.clamp(0.0, 1.0);
    // Regions 0..5 are red, green, blue, yellow, cyan, magenta.
    let weights = [sat(r - g - b), sat(g - r - b), sat(b - r - g), g.min(r), b.min(g), b.min(r)];
    let mut paint = [0.0f32; 3];
    for (w, c) in weights.iter().zip(colors) {
        for k in 0..3 {
            paint[k] += w * c[k];
        }
    }
    let lit: V3 = std::array::from_fn(|k| paint[k] * diffuse[k]);
    let avg = (lit[0] + lit[1] + lit[2]) / 3.0;
    let white = b.min(g.min(r));
    let claimed = sat(white + r.max(g).max(b));
    std::array::from_fn(|k| diffuse[k] * (1.0 - claimed) + sat((lit[k] - avg) * 1.2 + avg))
}

/// The game's colour IDs as linear RGB (index 0 is "no colour").
pub const COLORS: [V3; 66] = [
    [1.0, 1.0, 1.0],
    [1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0],
    [0.0, 1.0, 0.0],
    [1.0, 1.0, 0.0],
    [0.0, 1.0, 1.0],
    [1.0, 0.0, 1.0],
    [0.532, 1.0, 0.5],
    [0.581, 0.6, 0.594],
    [0.19, 0.137, 0.099],
    [1.0, 0.462, 0.15],
    [1.0, 0.952, 0.26],
    [1.0, 0.181, 0.15],
    [0.2, 0.2, 0.2],
    [0.04, 0.04, 0.04],
    [0.1, 0.039, 0.019],
    [0.012, 0.065, 0.0],
    [0.225, 0.011, 0.006],
    [1.0, 1.0, 1.0],
    [1.0, 0.4, 0.4],
    [0.1, 0.02, 0.02],
    [1.0, 0.475, 0.3],
    [0.25, 0.084, 0.025],
    [0.6, 0.6, 0.36],
    [0.3, 0.3, 0.15],
    [0.75, 1.0, 0.75],
    [0.195, 0.3, 0.195],
    [0.013, 0.05, 0.013],
    [0.7, 0.75, 1.0],
    [0.037, 0.052, 0.125],
    [0.78, 0.7, 1.0],
    [0.049, 0.03, 0.1],
    [1.0, 0.75, 0.5],
    [0.3, 0.24, 0.18],
    [0.1, 0.075, 0.05],
    [0.1, 0.1, 0.1],
    [1.75, 1.75, 1.75],
    [0.48, 0.31, 0.231],
    [0.825, 0.705, 0.668],
    [0.635, 0.393, 0.302],
    [0.555, 0.459, 0.352],
    [0.25, 0.185, 0.134],
    [0.36, 0.133, 0.067],
    [0.605, 0.193, 0.091],
    [0.51, 0.077, 0.0],
    [0.193, 0.235, 0.15],
    [0.286, 0.34, 0.192],
    [0.385, 0.375, 0.263],
    [0.177, 0.296, 0.34],
    [0.191, 0.175, 0.31],
    [0.442, 0.369, 0.535],
    [0.122, 0.224, 0.395],
    [0.063, 0.107, 0.18],
    [0.116, 0.38, 0.825],
    [0.057, 0.139, 0.665],
    [0.85, 0.85, 0.85],
    [0.08, 0.08, 0.08],
    [0.006, 0.056, 0.058],
    [0.0, 0.165, 0.117],
    [0.0, 0.565, 0.413],
    [0.048, 0.1, 0.07],
    [0.045, 0.076, 0.048],
    [0.041, 0.037, 0.036],
    [0.098, 0.089, 0.086],
    [0.332, 0.292, 0.283],
    [0.082, 0.105, 0.093],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mask_colour_picks_its_region_and_black_keeps_the_diffuse() {
        let mut colors = [[0.0; 3]; 6];
        let masks = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0]];
        for (region, mask) in masks.into_iter().enumerate() {
            colors = [[0.0; 3]; 6];
            colors[region] = [0.5, 0.5, 0.5];
            let out = colorize([0.8; 3], mask, &colors);
            assert!((out[0] - 0.4).abs() < 1e-5, "region {region}: {out:?}");
        }
        assert_eq!(colorize([0.8, 0.2, 0.1], [0.0; 3], &colors), [0.8, 0.2, 0.1]);
    }
}
