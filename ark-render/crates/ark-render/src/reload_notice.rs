//! Shows `openark reload`'s "what just changed" card on the HUD (ark_ui::reload_notice draws it).
//!
//! The pipeline (tools/reload.ts) writes `Win64/ark-payload/reload-notice.json` by tmp + rename when
//! a landed change goes live in this game or on the server: `{"id", "at", "items": [{"side",
//! "feature", "what", "sha", "state"}]}`. A background thread looks at its mtime twice a second (no
//! game-thread file IO); a new id or new content shows the card again. A file older than
//! [`STALE_S`] when first seen (e.g. a game restarted long after a reload) is not shown.
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ark_ui::reload_notice::{ItemState, NoticeItem, NoticeView, Side, alpha_at, draw};

use crate::hud::canvas::CanvasCtx;
use crate::hud::draw_cmd::DrawList;

const FILE: &str = "reload-notice.json";
const STALE_S: u64 = 120;

struct Shown {
    key: String,
    items: Vec<NoticeItem>,
    /// Set on the first HUD frame that draws it (a loading screen or menu doesn't use up its time).
    first_drawn: Option<Instant>,
}

static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Parsed items and a content key (id + every item), or None for a malformed file.
pub(crate) fn parse(text: &str) -> Option<(String, Vec<NoticeItem>)> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let id = v.get("id")?.as_str()?.to_string();
    let items: Vec<NoticeItem> = v
        .get("items")?
        .as_array()?
        .iter()
        .filter_map(|i| {
            Some(NoticeItem {
                side: Side::parse(i.get("side")?.as_str()?)?,
                feature: i.get("feature")?.as_str()?.chars().take(40).collect(),
                what: i.get("what")?.as_str()?.chars().take(200).collect(),
                state: ItemState::parse(i.get("state")?.as_str()?)?,
            })
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    let key = format!("{id}|{}", items.iter().map(|i| format!("{:?}{}{:?}", i.side, i.what, i.state)).collect::<String>());
    Some((key, items))
}

fn notice_path() -> PathBuf {
    crate::exe_dir().join("ark-payload").join(FILE)
}

/// Starts the file watcher once per payload generation; it ends when this generation is swapped out.
pub(crate) fn install() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let path = notice_path();
    let spawned = std::thread::Builder::new().name("ark-reload-notice".into()).spawn(move || {
        let mut last_mtime: Option<SystemTime> = None;
        while !crate::host::is_deactivated() {
            if let Ok(meta) = std::fs::metadata(&path) {
                let mtime = meta.modified().ok();
                if mtime != last_mtime {
                    last_mtime = mtime;
                    let fresh = mtime
                        .and_then(|m| SystemTime::now().duration_since(m).ok())
                        .is_some_and(|age| age.as_secs() < STALE_S);
                    if fresh && let Some((key, items)) = std::fs::read_to_string(&path).ok().as_deref().and_then(parse) {
                        let mut g = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
                        if g.as_ref().is_none_or(|s| s.key != key) {
                            crate::log(&format!("reload_notice: showing {} change(s)", items.len()));
                            *g = Some(Shown { key, items, first_drawn: None });
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    if spawned.is_err() {
        crate::log("reload_notice: watcher thread failed to start");
    }
}

/// True while a reload card is up or was up in the last few seconds (hud_toast then skips its own "vN active" line).
pub(crate) fn showing() -> bool {
    SHOWN
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.first_drawn.is_none_or(|t| t.elapsed().as_secs_f32() < 20.0)))
        .unwrap_or(false)
}

/// Every HUD frame: the card while it is up (a few hundred triangles; nothing when there is no notice).
pub(crate) fn draw_on_hud(ctx: &CanvasCtx) {
    let view = {
        let Ok(mut g) = SHOWN.lock() else { return };
        let Some(s) = g.as_mut() else { return };
        let t = *s.first_drawn.get_or_insert_with(Instant::now);
        let alpha = alpha_at(&s.items, t.elapsed().as_secs_f32());
        if alpha <= 0.0 {
            return;
        }
        NoticeView { items: s.items.clone(), alpha }
    };
    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    draw(&view, &mut list);
    ctx.submit_draw_list(&list);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_pipeline_notice_and_keys_it_by_content() {
        let a = r#"{"id":"r1","at":"2026-12-21T05:00:00Z","items":[{"side":"client","feature":"map","what":"Teleport tames to you","sha":"0bd79390","state":"waiting"},{"side":"server","feature":"map","what":"Teleport tames to you","sha":"0bd79390","state":"waiting"}]}"#;
        let (ka, items) = parse(a).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].side, Side::Server);
        // The same reload going from waiting to live shows the card again.
        let (kb, _) = parse(&a.replace("waiting", "live")).unwrap();
        assert_ne!(ka, kb);
        assert!(parse("{}").is_none());
        assert!(parse(r#"{"id":"r1","items":[{"side":"moon","feature":"x","what":"y","state":"live"}]}"#).is_none());
    }
}
