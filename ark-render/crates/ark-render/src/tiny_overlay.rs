//! Unified in-game join overlay renderer and shared formatting/stage-size utilities.
//!
//! All join state lives in [`crate::join::coordinator::JoinCoordinator`] (Stage 115.2).
//! This module owns only the single Win32 layered window (`window.rs`), its pure
//! `JoinSnapshot -> StripFrame` projection (`strip.rs`), GDI/DIB painters
//! (`strippaint.rs`, `ministrip.rs`), and `stage-sizes.json` persistence (`sizes.rs`).

mod ministrip;
pub(crate) mod sizes;
pub(crate) mod strip;
mod strippaint;
pub(crate) mod window;

#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;

pub use sizes::StageSizes;
#[cfg(test)]
pub use sizes::StageSize;

/// How long the finished confirmation stays fully visible, then how long it fades.
pub const HOLD_MS: u64 = 1_000;
pub const FADE_MS: u64 = 400;

/// One snapshot of the stream counters (see `ark_stream::origin::LiveStreamCounters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Bytes handed to the game (cache + network).
    pub served: u64,
    /// Bytes that came from Steam (decompressed).
    pub from_origin: u64,
    /// Bytes on the wire from Steam (compressed chunk bodies).
    pub network: u64,
}

impl Counters {
    /// Panel counters from the stream's live counters: Steam bytes fetched for background
    /// readers (`open_read_background`) are not the game's and are left out.
    pub fn from_live(c: &ark_stream::origin::LiveStreamCounters, last: Counters) -> Self {
        let origin = c.raw_bytes_from_origin.map(|o| o.saturating_sub(c.background_from_origin));
        Self {
            served: c.raw_bytes_served,
            from_origin: origin.unwrap_or(last.from_origin),
            network: c.network_bytes.unwrap_or(last.network),
        }
    }
}

/// Map key for a map's main `.umap` (lowercase virtual path); `None` for the menu and shared assets.
pub fn map_key_of_umap(lower: &str) -> Option<String> {
    if !lower.ends_with(".umap") {
        return None;
    }
    match ark_stream::maps::classify_virtual_path(lower) {
        ark_stream::maps::VirtualAssetBucket::Map(k) => Some(k.to_string()),
        _ => None,
    }
}

/// Map key for a map name or URL (`TheIsland`, `/Game/Maps/TheIsland?listen`) -> `theisland`.
pub fn map_key_of_name(map: &str) -> String {
    let clean = ark_contracts::join::clean_map_name(map);
    ark_stream::maps::canonical_map_key(&clean).map_or_else(|| clean.to_ascii_lowercase(), str::to_string)
}

pub fn map_display_name(key: &str) -> String {
    ark_stream::maps::find_map_spec(key).map_or_else(|| key.to_string(), |s| s.display_name.to_string())
}

/// `ShooterGame/Content/Maps/TheIslandSubMaps/Foo/Bar/Baz.umap` -> `Maps/TheIslandSubMaps/…/Baz.umap`.
pub fn short_asset_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    let mut rest = p.as_str();
    for prefix in [
        "ShooterGame/Content/",
        "ShooterGame/SeekFreeContent/",
        "Engine/Content/",
        "Engine/SeekFreeContent/",
    ] {
        if rest.len() > prefix.len() && rest[..prefix.len()].eq_ignore_ascii_case(prefix) {
            rest = &rest[prefix.len()..];
            break;
        }
    }
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 3 {
        return parts.join("/");
    }
    format!("{}/{}/…/{}", parts[0], parts[1], parts[parts.len() - 1])
}
