//! Data-driven game metadata table (play slug, default port, suggested RAM, join address) for Pelican eggs.

#[derive(Clone, Copy)]
pub struct GameMeta {
    pub keywords: &'static [&'static str],
    pub slug: &'static str,
    pub default_port: u64,
    pub suggested_memory_mb: u64,
}

/// Ordered most-specific first (modded Minecraft launchers before generic Minecraft so they
/// receive 4 GiB instead of 3 GiB).
const GAME_META: &[GameMeta] = &[
    GameMeta { keywords: &["modrinth", "forge"], slug: "mc", default_port: 25565, suggested_memory_mb: 4096 },
    GameMeta { keywords: &["minecraft", "paper", "fabric", "purpur"], slug: "mc", default_port: 25565, suggested_memory_mb: 3072 },
    GameMeta { keywords: &["palworld"], slug: "palworld", default_port: 8211, suggested_memory_mb: 6144 },
    GameMeta { keywords: &["valheim"], slug: "valheim", default_port: 2456, suggested_memory_mb: 3072 },
    GameMeta { keywords: &["factorio"], slug: "factorio", default_port: 34197, suggested_memory_mb: 2048 },
    GameMeta { keywords: &["terraria", "tmodloader"], slug: "terraria", default_port: 7770, suggested_memory_mb: 2048 },
    GameMeta { keywords: &["satisfactory"], slug: "satisfactory", default_port: 15777, suggested_memory_mb: 6144 },
    GameMeta { keywords: &["enshrouded"], slug: "enshrouded", default_port: 25566, suggested_memory_mb: 6144 },
    GameMeta { keywords: &["zomboid"], slug: "zomboid", default_port: 16261, suggested_memory_mb: 4096 },
    GameMeta { keywords: &["v rising"], slug: "vrising", default_port: 25566, suggested_memory_mb: 4096 },
    GameMeta { keywords: &["core keeper"], slug: "corekeeper", default_port: 25566, suggested_memory_mb: 2048 },
];

pub fn lookup_game_meta(egg_name: &str) -> Option<&'static GameMeta> {
    let lower = egg_name.to_ascii_lowercase();
    GAME_META.iter().find(|g| g.keywords.iter().any(|kw| lower.contains(kw)))
}

fn root_domain(host: &str) -> &str {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 2 {
        let idx = host.len() - parts[parts.len() - 1].len() - parts[parts.len() - 2].len() - 1;
        &host[idx..]
    } else {
        host
    }
}

pub fn play_slug_for_egg(egg_name: &str) -> String {
    if let Some(meta) = lookup_game_meta(egg_name) {
        return meta.slug.into();
    }
    let clean: String = egg_name
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(18)
        .collect();
    if clean.is_empty() { "game".into() } else { clean }
}

pub fn play_domain(public_host: &str, egg_name: &str) -> String {
    format!("{}.play.{}", play_slug_for_egg(egg_name), root_domain(public_host))
}

pub fn play_address(public_host: &str, egg_name: &str, port: u64) -> String {
    let slug = play_slug_for_egg(egg_name);
    let host = play_domain(public_host, egg_name);
    if port == 0 || (slug == "mc" && port == 25565) {
        host
    } else {
        format!("{host}:{port}")
    }
}

pub fn preferred_port_for_egg(egg_name: &str) -> u64 {
    lookup_game_meta(egg_name).map(|g| g.default_port).unwrap_or(25566)
}

pub fn suggested_memory_for_egg(egg_name: &str) -> u64 {
    lookup_game_meta(egg_name).map(|g| g.suggested_memory_mb).unwrap_or(3072)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_game_metadata_from_single_table() {
        assert_eq!(play_slug_for_egg("Paper Minecraft"), "mc");
        assert_eq!(preferred_port_for_egg("Paper Minecraft"), 25565);
        assert_eq!(suggested_memory_for_egg("Paper Minecraft"), 3072);
        assert_eq!(suggested_memory_for_egg("Minecraft Forge"), 4096);
        assert_eq!(play_address("gameservers.noisemakerjon.com", "Paper", 25565), "mc.play.noisemakerjon.com");
        assert_eq!(play_address("gameservers.noisemakerjon.com", "Palworld", 8211), "palworld.play.noisemakerjon.com:8211");
        assert_eq!(play_slug_for_egg("Custom Sandbox!"), "customsandbox");
    }
}
