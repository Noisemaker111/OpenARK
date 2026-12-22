//! Server-side plain-words settings proposer (`POST /api/settings/propose`).
//!
//! Security & design invariants:
//! - Owner-only (`Access::Owner`); no AI keys ever leave the server to the browser or game.
//! - Uses Jon's existing included AI access configured on the server (`<ark_dir>/ai-settings.json`
//!   or Vertex ADC), with a strict per-UTC-day quota (`<ark_dir>/ai-usage.json`, default 50/day).
//! - The model ONLY picks setting names and scalar values from the verified catalog.
//!   All formulas, current values, apply modes, side-effect warnings and drawings come
//!   deterministically from the catalog & code, never from the model.
//! - Never auto-applies: returns a structured proposal for Jon to preview and tap Apply.
//! - When AI is unavailable or over quota, returns a clean unavailable response while sliders work.
use crate::api::{ApiError, Ctx};
use crate::config;
use crate::http;
use crate::util;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const AI_CONFIG_FILE: &str = "ai-settings.json";
const AI_USAGE_FILE: &str = "ai-usage.json";
pub const DEFAULT_DAILY_LIMIT: u32 = 50;

#[derive(Clone, Debug, Deserialize)]
pub struct AiConfig {
    /// `"openai_compat"` (e.g. Jon's CLIProxyAPI hub) or `"vertex_adc"` (gcloud ADC refresh token).
    pub mode: String,
    /// Endpoint URL for openai_compat, or optional override for vertex.
    #[serde(default)]
    pub url: String,
    /// Optional Bearer token for a local/Tailscale hub (never sent to browser/game).
    #[serde(default)]
    pub token: String,
    /// Model name (e.g. `"google/gemini-helium"`).
    #[serde(default)]
    pub model: String,
    /// GCP project for vertex_adc mode.
    #[serde(default)]
    pub vertex_project: String,
    /// Path to gcloud ADC JSON on the server for vertex_adc mode.
    #[serde(default)]
    pub adc_path: String,
    /// Max requests per UTC day.
    #[serde(default = "default_limit")]
    pub daily_limit: u32,
}

fn default_limit() -> u32 {
    DEFAULT_DAILY_LIMIT
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct UsageState {
    utc_day: u64,
    used: u32,
}

fn current_utc_day() -> u64 {
    util::now_unix() / 86_400
}

pub fn check_and_consume_quota(ark_dir: &Path, limit: u32) -> Result<(u32, u32), (u32, u32)> {
    let day = current_utc_day();
    let path = ark_dir.join(AI_USAGE_FILE);
    let mut st: UsageState = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if st.utc_day != day {
        st.utc_day = day;
        st.used = 0;
    }
    if st.used >= limit {
        return Err((0, limit));
    }
    st.used += 1;
    let remaining = limit.saturating_sub(st.used);
    let _ = ark_contracts::kv::atomic_write(&path, &serde_json::to_string(&st).unwrap_or_default());
    Ok((remaining, limit))
}

#[cfg(test)]
pub fn remaining_quota(ark_dir: &Path, limit: u32) -> (u32, u32) {
    let day = current_utc_day();
    let path = ark_dir.join(AI_USAGE_FILE);
    let st: UsageState = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let used = if st.utc_day == day { st.used } else { 0 };
    (limit.saturating_sub(used), limit)
}

fn load_ai_config(ark_dir: &Path) -> Option<AiConfig> {
    if let Ok(text) = std::fs::read_to_string(ark_dir.join(AI_CONFIG_FILE)) {
        if let Ok(cfg) = serde_json::from_str::<AiConfig>(&text) {
            return Some(cfg);
        }
    }
    // Optional env override for local dev / CI testing.
    if let Some(url) = std::env::var("OPENARK_AI_URL").ok().filter(|s| !s.trim().is_empty()) {
        return Some(AiConfig {
            mode: "openai_compat".into(),
            url,
            token: std::env::var("OPENARK_AI_TOKEN").unwrap_or_default(),
            model: std::env::var("OPENARK_AI_MODEL").unwrap_or_else(|_| "gemini-2.5-flash".into()),
            vertex_project: String::new(),
            adc_path: String::new(),
            daily_limit: std::env::var("OPENARK_AI_DAILY_LIMIT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_DAILY_LIMIT),
        });
    }
    let adc = PathBuf::from(
        std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
            .unwrap_or_else(|_| format!("{}/.config/gcloud/application_default_credentials.json", std::env::var("HOME").unwrap_or_default())),
    );
    if adc.exists() {
        return Some(AiConfig {
            mode: "vertex_adc".into(),
            url: String::new(),
            token: String::new(),
            model: std::env::var("OPENARK_AI_MODEL").unwrap_or_else(|_| "google/gemini-helium".into()),
            vertex_project: std::env::var("GCP_VERTEX_PROJECT").unwrap_or_else(|_| "noisemaker-compute".into()),
            adc_path: adc.display().to_string(),
            daily_limit: DEFAULT_DAILY_LIMIT,
        });
    }
    None
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub file: String,
    pub section: String,
    pub name: String,
    pub kind: String,
    pub default: String,
    pub topic: String,
    pub apply_mode: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub visual_group: Option<String>,
}

pub fn load_catalog() -> Vec<CatalogEntry> {
    serde_json::from_str::<Vec<CatalogEntry>>(config::CATALOG)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.topic != "Panel")
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProposedChange {
    pub key: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub default: String,
    pub apply_mode: String,
    pub verified: bool,
    pub visual_group: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ValidatedProposal {
    pub kind: String, // "propose" | "answer" | "refuse"
    pub reply: String,
    pub changes: Vec<ProposedChange>,
    pub notes: Vec<String>,
}

/// Extracts the first top-level JSON object from an LLM reply (tolerating markdown code fences).
pub fn extract_json(text: &str) -> Option<Value> {
    let s = text.find('{')?;
    let e = text.rfind('}')?;
    if e <= s {
        return None;
    }
    serde_json::from_str(&text[s..=e]).ok()
}

/// Strictly validates a raw LLM JSON plan against the verified catalog and current server settings.
/// Rejects unknown setting names, non-numeric / negative / out-of-range numbers, and automatically
/// redirects restart-only `StructurePreventResourceRadiusMultiplier` to live
/// `ResourceNoReplenishRadiusStructures` when appropriate.
pub fn validate_proposal(
    raw: &Value,
    catalog: &[CatalogEntry],
    current_values: &BTreeMap<String, String>,
) -> Result<ValidatedProposal, String> {
    let obj = raw.as_object().ok_or("model returned non-object response")?;
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("").trim();
    let reply = obj
        .get("reply")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(400)
        .collect::<String>();

    match kind {
        "answer" | "refuse" => Ok(ValidatedProposal {
            kind: kind.into(),
            reply: if reply.is_empty() {
                "That request cannot be done with server settings.".into()
            } else {
                reply
            },
            changes: Vec::new(),
            notes: Vec::new(),
        }),
        "propose" | "settings" => {
            let arr = obj
                .get("changes")
                .and_then(Value::as_array)
                .ok_or("model returned propose without changes array")?;
            if arr.is_empty() {
                return Err("model proposed zero settings".into());
            }
            if arr.len() > 8 {
                return Err("model proposed more than 8 settings at once".into());
            }
            let mut out = Vec::new();
            let mut notes = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for item in arr {
                let raw_name = item.get("name").and_then(Value::as_str).unwrap_or("").trim();
                let raw_val = match item.get("value") {
                    Some(Value::String(s)) => s.trim().to_string(),
                    Some(Value::Number(n)) => n.to_string(),
                    Some(Value::Bool(b)) => if *b { "True".into() } else { "False".into() },
                    _ => String::new(),
                };
                let reason = item
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(160)
                    .collect::<String>();

                // Prefer live ResourceNoReplenishRadiusStructures over restart-only StructurePreventResourceRadiusMultiplier.
                let eff_name = if raw_name.eq_ignore_ascii_case("StructurePreventResourceRadiusMultiplier") {
                    notes.push("Switched StructurePreventResourceRadiusMultiplier (restart-only) to ResourceNoReplenishRadiusStructures (applies live with the exact same math).".into());
                    "ResourceNoReplenishRadiusStructures"
                } else {
                    raw_name
                };

                let Some(entry) = catalog.iter().find(|c| c.name.eq_ignore_ascii_case(eff_name)) else {
                    return Err(format!("unknown setting `{raw_name}` rejected"));
                };
                if !seen.insert(entry.name.to_ascii_lowercase()) {
                    continue;
                }
                if !matches!(entry.kind.as_str(), "number" | "int" | "bool") {
                    return Err(format!("`{}` is a {} setting and cannot be proposed directly", entry.name, entry.kind));
                }
                let normalized = match entry.kind.as_str() {
                    "bool" => match raw_val.to_ascii_lowercase().as_str() {
                        "true" | "1" | "on" | "yes" => "True".to_string(),
                        "false" | "0" | "off" | "no" => "False".to_string(),
                        _ => return Err(format!("`{}` requires True or False, got `{raw_val}`", entry.name)),
                    },
                    "int" => {
                        let n: i64 = raw_val
                            .parse::<f64>()
                            .map(|f| f.round() as i64)
                            .map_err(|_| format!("`{}` requires an integer, got `{raw_val}`", entry.name))?;
                        if !(0..=1_000_000).contains(&n) {
                            return Err(format!("`{}` value {n} is out of safe range", entry.name));
                        }
                        n.to_string()
                    }
                    _ => {
                        let n: f64 = raw_val
                            .parse()
                            .map_err(|_| format!("`{}` requires a number, got `{raw_val}`", entry.name))?;
                        if !n.is_finite() || !(0.0..=100_000.0).contains(&n) {
                            return Err(format!("`{}` value `{raw_val}` is out of safe range", entry.name));
                        }
                        if entry.name.eq_ignore_ascii_case("MaxFallSpeedMultiplier") && n <= 0.0 {
                            return Err("MaxFallSpeedMultiplier must be > 0 (0 divides by zero in TakeFallingDamage)".into());
                        }
                        if entry.name.eq_ignore_ascii_case("ResourcesRespawnPeriodMultiplier") && n < 0.05 {
                            return Err("ResourcesRespawnPeriodMultiplier below 0.05 is unsafe for server load".into());
                        }
                        format_num(n)
                    }
                };

                let key = config::setting_key(&entry.file, &entry.section, &entry.name);
                let from = current_values
                    .get(&key)
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| entry.default.clone());
                out.push(ProposedChange {
                    key,
                    name: entry.name.clone(),
                    from,
                    to: normalized,
                    default: entry.default.clone(),
                    apply_mode: entry.apply_mode.clone(),
                    verified: entry.verified,
                    visual_group: entry.visual_group.clone().unwrap_or_else(|| "none".into()),
                    reason,
                });
            }
            if out.is_empty() {
                return Err("no valid setting changes remained after validation".into());
            }
            Ok(ValidatedProposal {
                kind: "propose".into(),
                reply: if reply.is_empty() {
                    "Here is the proposed setting change — check the visual preview before applying.".into()
                } else {
                    reply
                },
                changes: out,
                notes,
            })
        }
        other => Err(format!("unknown proposal kind `{other}`")),
    }
}

fn format_num(n: f64) -> String {
    let s = format!("{n:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".into()
    } else {
        trimmed.into()
    }
}

pub fn build_system_prompt(catalog: &[CatalogEntry], current_values: &BTreeMap<String, String>) -> String {
    let mut lines = Vec::new();
    for c in catalog.iter().filter(|c| c.verified) {
        let key = config::setting_key(&c.file, &c.section, &c.name);
        let cur = current_values
            .get(&key)
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or(c.default.as_str());
        let dir = c.direction.as_deref().unwrap_or("value");
        let sum = c.summary.as_deref().unwrap_or("");
        lines.push(format!("{} | {} | cur={} | def={} | mode={} | dir={} | {}", c.name, c.kind, cur, c.default, c.apply_mode, dir, sum));
    }
    format!(
        concat!(
            "You translate an ARK: Survival Evolved server owner's plain-English request into exact setting changes from the VERIFIED catalog below.\n",
            "Output ONLY one JSON object (no markdown, no prose):\n",
            "- To propose changes: {{\"kind\":\"propose\",\"changes\":[{{\"name\":\"<ExactCatalogName>\",\"value\":\"<scalar>\",\"reason\":\"<short reason>\"}}],\"reply\":\"<1 plain sentence>\"}}\n",
            "- To answer a question without changing settings: {{\"kind\":\"answer\",\"reply\":\"<short plain answer>\"}}\n",
            "- If impossible with server settings, unsafe/destructive, or asks for something ARK settings cannot do: {{\"kind\":\"refuse\",\"reply\":\"<plain explanation why>\"}}\n",
            "CRITICAL SERVER TRUTHS (never get these backwards!):\n",
            "1. MaxFallSpeedMultiplier: HIGHER = SAFER falls (taller safe drops, less damage). LOWER = MORE fall damage from shorter drops! Above 3.54 = 0 fall damage from any height. Never set <= 0.\n",
            "2. ResourceNoReplenishRadiusStructures: LOWER = closer regrowth to bases (default 1.0 = 50 m for trees/rocks; 0.25 = 12.5 m). ALWAYS use this live setting instead of restart-only StructurePreventResourceRadiusMultiplier.\n",
            "3. ResourceNoReplenishRadiusPlayers: LOWER = resources regrow closer while a player is nearby (default 1.0 = 90 m). Pair with ResourceNoReplenishRadiusStructures when asked for trees/rocks near base.\n",
            "4. ResourcesRespawnPeriodMultiplier: LOWER = FASTER regrowth (0.25 = 4x faster; trees 17-29m instead of 67-117m).\n",
            "5. PlayerResistanceMultiplier / DinoResistanceMultiplier / TamedDinoResistanceMultiplier / StructureResistanceMultiplier: LOWER = LESS damage taken (0.5 = half damage).\n",
            "6. DayTimeSpeedScale / NightTimeSpeedScale / DayCycleSpeedScale: LOWER = LONGER duration, HIGHER = SHORTER duration.\n",
            "7. BabyCuddleIntervalMultiplier / MatingIntervalMultiplier: LOWER = FASTER/SOONER.\n",
            "Only pick names from this verified list. Do not invent numbers or drawings in reply (the UI calculates them from formulas).\n",
            "CATALOG:\n{}"
        ),
        lines.join("\n")
    )
}

async fn call_ai(ai: &AiConfig, system: &str, user_req: &str) -> Result<String, String> {
    let (url, token) = if ai.mode == "vertex_adc" {
        let adc_text = std::fs::read_to_string(&ai.adc_path)
            .map_err(|e| format!("Vertex ADC unreadable: {e}"))?;
        let adc: Value = serde_json::from_str(&adc_text).map_err(|e| format!("bad ADC json: {e}"))?;
        let (Some(cid), Some(csec), Some(rt)) = (
            adc["client_id"].as_str(),
            adc["client_secret"].as_str(),
            adc["refresh_token"].as_str(),
        ) else {
            return Err("Vertex ADC missing refresh_token fields".into());
        };
        let tok_cfg = format!(
            "request = \"POST\"\nurl = \"https://oauth2.googleapis.com/token\"\n\
             data-urlencode = \"grant_type=refresh_token\"\n\
             data-urlencode = \"client_id={}\"\n\
             data-urlencode = \"client_secret={}\"\n\
             data-urlencode = \"refresh_token={}\"\n",
            http::curl_escape(cid),
            http::curl_escape(csec),
            http::curl_escape(rt),
        );
        let raw = http::curl_stdin(&tok_cfg, 15).await?;
        let tv: Value = serde_json::from_slice(&raw).map_err(|e| format!("oauth json: {e}"))?;
        let access = tv["access_token"].as_str().ok_or("oauth refresh returned no access_token")?.to_string();
        let project = if ai.vertex_project.is_empty() { "noisemaker-compute" } else { &ai.vertex_project };
        let endpoint = if ai.url.is_empty() {
            format!("https://aiplatform.googleapis.com/v1/projects/{project}/locations/global/endpoints/openapi/chat/completions")
        } else {
            ai.url.clone()
        };
        (endpoint, access)
    } else {
        if ai.url.is_empty() {
            return Err("AI endpoint URL is empty".into());
        }
        (ai.url.clone(), ai.token.clone())
    };

    let body = json!({
        "model": if ai.model.is_empty() { "google/gemini-helium" } else { &ai.model },
        "temperature": 0.1,
        "max_tokens": 900,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user_req }
        ]
    });
    let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    let tok_opt = (!token.is_empty()).then_some(token.as_str());
    let (status, resp) = http::http_call("POST", &url, tok_opt, Some("application/json"), Some(&bytes), 30).await?;
    if !(200..300).contains(&status) {
        let preview = String::from_utf8_lossy(&resp).chars().take(200).collect::<String>();
        return Err(format!("AI service HTTP {status}: {preview}"));
    }
    let j: Value = serde_json::from_slice(&resp).map_err(|e| format!("bad AI JSON: {e}"))?;
    let content = j["choices"][0]["message"]["content"]
        .as_str()
        .ok_or("AI returned empty content")?;
    Ok(content.to_string())
}

pub async fn propose_settings(ctx: &Ctx, request: &str, map: Option<&str>) -> Result<Value, ApiError> {
    let req = request.trim();
    if req.is_empty() {
        return Err(ApiError::bad("Tell me what you want to change first."));
    }
    if req.len() > 600 {
        return Err(ApiError::bad("Request is too long (max 600 characters)."));
    }
    let c = ctx.cfg();
    let Some(ai) = load_ai_config(&c.ark_dir) else {
        return Ok(json!({
            "ok": true,
            "ai_available": false,
            "kind": "unavailable",
            "reply": "The plain-words AI helper isn't connected on this server yet — all sliders, presets, and visualizers still work directly.",
            "changes": [],
            "notes": [],
            "remaining_today": 0,
            "daily_limit": DEFAULT_DAILY_LIMIT,
        }));
    };
    let (remaining, limit) = match check_and_consume_quota(&c.ark_dir, ai.daily_limit) {
        Ok(pair) => pair,
        Err((rem, lim)) => {
            return Ok(json!({
                "ok": true,
                "ai_available": false,
                "kind": "quota",
                "reply": format!("Daily AI limit reached ({lim}/{lim}). All sliders, presets, and visualizers still work directly."),
                "changes": [],
                "notes": [],
                "remaining_today": rem,
                "daily_limit": lim,
            }));
        }
    };

    let catalog = load_catalog();
    let current = match map.filter(|m| !m.is_empty() && *m != "cluster") {
        Some(m) => c.effective_settings(m),
        None => c.settings.clone(),
    };
    let system = build_system_prompt(&catalog, &current);
    let raw_reply = match call_ai(&ai, &system, req).await {
        Ok(t) => t,
        Err(e) => {
            return Ok(json!({
                "ok": true,
                "ai_available": false,
                "kind": "unavailable",
                "reply": format!("AI helper is temporarily unreachable ({e}). Sliders and visual previews still work."),
                "changes": [],
                "notes": [],
                "remaining_today": remaining,
                "daily_limit": limit,
            }));
        }
    };
    let Some(parsed) = extract_json(&raw_reply) else {
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, "AI returned an unreadable response; try rephrasing or use the sliders."));
    };
    let validated = validate_proposal(&parsed, &catalog, &current)
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("Proposal rejected by catalog guard: {e}")))?;

    Ok(json!({
        "ok": true,
        "ai_available": true,
        "kind": validated.kind,
        "reply": validated.reply,
        "changes": validated.changes,
        "notes": validated.notes,
        "remaining_today": remaining,
        "daily_limit": limit,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validator_accepts_verified_changes_and_redirects_restart_radius() {
        let cat = load_catalog();
        let cur = BTreeMap::new();
        let raw = json!({
            "kind": "propose",
            "reply": "Trees and rocks will regrow closer and faster.",
            "changes": [
                { "name": "StructurePreventResourceRadiusMultiplier", "value": "0.25", "reason": "closer to base" },
                { "name": "ResourceNoReplenishRadiusPlayers", "value": "0.3", "reason": "closer to player" },
                { "name": "ResourcesRespawnPeriodMultiplier", "value": "0.25", "reason": "4x faster" }
            ]
        });
        let p = validate_proposal(&raw, &cat, &cur).unwrap();
        assert_eq!(p.kind, "propose");
        assert_eq!(p.changes.len(), 3);
        assert_eq!(p.changes[0].name, "ResourceNoReplenishRadiusStructures");
        assert_eq!(p.changes[0].apply_mode, "live");
        assert_eq!(p.changes[0].visual_group, "base-regrow");
        assert!(!p.notes.is_empty());
    }

    #[test]
    fn validator_rejects_hallucinated_settings_and_zero_fall_speed() {
        let cat = load_catalog();
        let cur = BTreeMap::new();

        let bogus = json!({
            "kind": "propose",
            "reply": "Flying enabled!",
            "changes": [{ "name": "EnableHumanFlight", "value": "True", "reason": "fly" }]
        });
        assert!(validate_proposal(&bogus, &cat, &cur).unwrap_err().contains("unknown setting"));

        let zero_fall = json!({
            "kind": "propose",
            "reply": "No fall damage",
            "changes": [{ "name": "MaxFallSpeedMultiplier", "value": "0", "reason": "zero" }]
        });
        assert!(validate_proposal(&zero_fall, &cat, &cur).unwrap_err().contains("MaxFallSpeedMultiplier must be > 0"));

        let refuse = json!({ "kind": "refuse", "reply": "ARK server settings cannot grant human flight." });
        let r = validate_proposal(&refuse, &cat, &cur).unwrap();
        assert_eq!(r.kind, "refuse");
        assert!(r.changes.is_empty());
    }

    #[test]
    fn daily_quota_enforces_limit_cleanly() {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-ai-quota-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(remaining_quota(&dir, 2), (2, 2));
        assert_eq!(check_and_consume_quota(&dir, 2), Ok((1, 2)));
        assert_eq!(check_and_consume_quota(&dir, 2), Ok((0, 2)));
        assert_eq!(check_and_consume_quota(&dir, 2), Err((0, 2)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_settings_commands_require_owner_access() {
        use crate::api::find;
        use crate::auth::{Role, Session};
        let cfg = crate::config::tests::sample_config();
        let friend = Session { name: "Friend".into(), email: None, picture: None, role: Role::Friend, since: 0 };
        let owner = Session { name: "Owner".into(), email: None, picture: None, role: Role::Owner, since: 0 };
        for cmd in [
            "settings get",
            "settings set",
            "settings put",
            "settings history",
            "settings undo",
            "settings propose",
        ] {
            let e = find(cmd).unwrap_or_else(|| panic!("missing command `{cmd}`"));
            assert!(!e.allowed(&friend, &cfg), "`{cmd}` must reject non-owner friends");
            assert!(e.allowed(&owner, &cfg), "`{cmd}` must allow server owners");
        }
    }
}
