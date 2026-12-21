//! What the payload's UI drew on one HUD frame, as the JSON a bench script's `ui-dump <name>`
//! writes (`ui/<name>.json` in a `vps client` run) and `openark mod ui --dump` renders to PNG.
//!
//! One `Panel` per `DrawList` the payload submitted to `FCanvas` that frame, in draw order and
//! tagged by who drew it (`pings` with the tame/KO card, `wheel`, `map` with the minimap and HUD
//! widgets, `phone`, `chat`, `reload-card`). Each keeps its text lines in order, so a check reads
//! what is on screen without rendering it. `state` holds short model summaries (`phone`, `wheel`).
//! Not in it: ARK's own HUD and the update toast, which draw through `UCanvas` directly.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::draw_cmd::{DrawCmd, DrawList};

pub const SCHEMA: &str = "openark.ui-dump/1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Panel {
    /// Who drew it: `pings`, `wheel`, `map`, `phone`, `chat`, `reload-card`.
    pub source: String,
    /// Every text command's string, in draw order.
    pub text: Vec<String>,
    /// Commands left out because a coordinate was NaN or infinite (JSON has no such number; the
    /// GPU draws nothing for them either).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped_non_finite: usize,
    pub list: DrawList,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiDump {
    pub schema: String,
    pub name: String,
    /// HUD frames drawn since the payload loaded.
    pub frame: u64,
    pub viewport: Viewport,
    /// Sources that drew something this frame, first-drawn first, each once.
    pub open: Vec<String>,
    pub panels: Vec<Panel>,
    #[serde(default)]
    pub state: BTreeMap<String, String>,
}

/// Every text command's string in `list`, in draw order.
pub fn text_lines(list: &DrawList) -> Vec<String> {
    list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.clone()) } else { None }).collect()
}

fn finite(v: &[f32]) -> bool {
    v.iter().all(|f| f.is_finite())
}

/// Keeps the commands JSON can carry: a triangle with a NaN or infinite value goes, the rest of its run stays.
fn finite_only(list: &DrawList) -> (DrawList, usize) {
    let mut dropped = 0;
    let mut out = DrawList { clip_x: list.clip_x, clip_y: list.clip_y, cmds: Vec::with_capacity(list.cmds.len()) };
    for cmd in &list.cmds {
        let col = |c: &crate::color::Color| finite(&[c.r, c.g, c.b, c.a]);
        let keep = match cmd {
            DrawCmd::Rect { x, y, w, h, color, .. } => finite(&[*x, *y, *w, *h]) && col(color),
            DrawCmd::Line { x0, y0, x1, y1, thickness, color, .. } => finite(&[*x0, *y0, *x1, *y1, *thickness]) && col(color),
            DrawCmd::Text { x, y, scale, color, .. } => finite(&[*x, *y, *scale]) && col(color),
            DrawCmd::NineSlice { x, y, w, h, border_px, tint, .. } => finite(&[*x, *y, *w, *h, *border_px]) && col(tint),
            DrawCmd::TexturedQuad { x, y, w, h, u_center, v_center, uv_half_w, uv_half_h, rot_rad, tint, .. } => {
                finite(&[*x, *y, *w, *h, *u_center, *v_center, *uv_half_w, *uv_half_h, *rot_rad]) && col(tint)
            }
            DrawCmd::Beam { base_x, base_y, top_x, top_y, base_half_w, top_half_w, color, core_alpha, glow_alpha, .. } => {
                finite(&[*base_x, *base_y, *top_x, *top_y, *base_half_w, *top_half_w, *core_alpha, *glow_alpha]) && col(color)
            }
            DrawCmd::Triangle { tex, blend, tris } => {
                let ok: Vec<_> = tris.iter().filter(|t| t.iter().all(|v| finite(&[v.x, v.y, v.u, v.v]) && col(&v.color))).copied().collect();
                dropped += tris.len() - ok.len();
                if !ok.is_empty() {
                    out.cmds.push(DrawCmd::Triangle { tex: *tex, blend: *blend, tris: ok });
                }
                continue;
            }
        };
        if keep {
            out.cmds.push(cmd.clone());
        } else {
            dropped += 1;
        }
    }
    (out, dropped)
}

impl UiDump {
    /// One frame's submitted lists (`(source, list)` in draw order); empty lists are left out.
    pub fn new(name: &str, frame: u64, viewport: (f32, f32), lists: Vec<(String, DrawList)>, state: BTreeMap<String, String>) -> Self {
        let mut open: Vec<String> = Vec::new();
        let panels: Vec<Panel> = lists
            .into_iter()
            .filter(|(_, l)| !l.cmds.is_empty())
            .map(|(source, l)| {
                if !open.contains(&source) {
                    open.push(source.clone());
                }
                let (list, dropped_non_finite) = finite_only(&l);
                Panel { text: text_lines(&list), source, dropped_non_finite, list }
            })
            .collect();
        Self { schema: SCHEMA.into(), name: name.into(), frame, viewport: Viewport { w: viewport.0, h: viewport.1 }, open, panels, state }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a UiDump always serializes")
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let d: Self = serde_json::from_str(text).map_err(|e| format!("not a ui-dump: {e}"))?;
        if d.schema != SCHEMA {
            return Err(format!("ui-dump schema {:?}, this build reads {SCHEMA:?}", d.schema));
        }
        Ok(d)
    }

    /// The whole frame as one list at the viewport size, panels in the order the game drew them.
    pub fn composite(&self) -> DrawList {
        let mut out = DrawList::new(self.viewport.w, self.viewport.h);
        for p in &self.panels {
            out.cmds.extend(p.list.cmds.iter().cloned());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::palette;
    use crate::geom::FontKind;

    #[test]
    fn dump_keeps_draw_order_text_and_sources_and_reads_back() {
        let mut a = DrawList::new(320.0, 180.0);
        a.fill_rect(0.0, 0.0, 10.0, 10.0, palette::BG_SURFACE);
        a.draw_text(1.0, 2.0, "COMMANDS", FontKind::Normal, 1.0, palette::TEXT_PRIMARY);
        a.draw_text(1.0, 2.0, "Follow Me", FontKind::Normal, 1.0, palette::TEXT_PRIMARY);
        let mut b = DrawList::new(320.0, 180.0);
        b.fill_rect(f32::NAN, 0.0, 10.0, 10.0, palette::BG_SURFACE);
        b.fill_rect(5.0, 5.0, 10.0, 10.0, palette::BG_SURFACE);
        let empty = DrawList::new(320.0, 180.0);
        let state = BTreeMap::from([("wheel".to_string(), "command wheel: 0=Follow Me".to_string())]);
        let lists = vec![("wheel".into(), a.clone()), ("phone".into(), empty), ("map".into(), b), ("wheel".into(), a)];
        let d = UiDump::new("wheel", 42, (320.0, 180.0), lists, state);
        assert_eq!(d.open, ["wheel", "map"], "each source once, an empty list is not open");
        assert_eq!(d.panels.len(), 3);
        assert_eq!(d.panels[0].text, ["COMMANDS", "Follow Me"]);
        assert_eq!((d.panels[1].dropped_non_finite, d.panels[1].list.cmds.len()), (1, 1), "the NaN rect goes, the other stays");
        assert_eq!(d.composite().cmds.len(), 3 + 1 + 3);

        let json = d.to_json();
        assert!(json.starts_with(r#"{"schema":"openark.ui-dump/1","name":"wheel","frame":42,"viewport":{"w":320.0,"h":180.0},"open":["wheel","map"]"#), "{}", &json[..120]);
        assert_eq!(UiDump::from_json(&json).unwrap(), d);
        assert!(UiDump::from_json(&json.replace("ui-dump/1", "ui-dump/9")).unwrap_err().contains("schema"));
        assert!(UiDump::from_json("{}").is_err());
    }
}
