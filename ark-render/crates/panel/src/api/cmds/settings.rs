//! Settings, mods, templates, access and passwords. Every write goes through
//! `routes::settings::apply_settings`, the same path as the website's Save button
//! (config + ini files + `live-settings.kv` + live mod mounts), and takes `--dry-run`.
use super::NoArgs;
use crate::api::{Access, ApiError, Arg, Command, Ctx};
use crate::config;
use crate::routes::settings::{apply_settings, delete_template, save_template, settings_view};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A catalog setting a loose name means: the full `file|section|name` key, or the bare name
/// when it is unique. Returns (key, catalog entry).
pub fn resolve_setting(name: &str) -> Result<(String, Value), String> {
    let all: Vec<Value> = serde_json::from_str::<Vec<Value>>(config::CATALOG).map_err(|e| e.to_string())?.into_iter().filter(|s| s["topic"] != "Panel").collect();
    let key = |s: &Value| config::setting_key(s["file"].as_str().unwrap_or(""), s["section"].as_str().unwrap_or(""), s["name"].as_str().unwrap_or(""));
    let hits: Vec<&Value> = all.iter().filter(|s| key(s).eq_ignore_ascii_case(name) || s["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name))).collect();
    match hits[..] {
        [one] => Ok((key(one), one.clone())),
        [] => {
            let want = name.to_lowercase();
            let near: Vec<&str> = all.iter().filter_map(|s| s["name"].as_str()).filter(|n| n.to_lowercase().contains(&want)).take(8).collect();
            Err(if near.is_empty() { format!("no setting called {name}") } else { format!("no setting called {name}; did you mean {}?", near.join(", ")) })
        }
        _ => Err(format!("{name} is in more than one file; use the full key: {}", hits.iter().map(|s| key(s)).collect::<Vec<_>>().join(" or "))),
    }
}

/// The stored text for `value` (checked against the setting's kind); `None` = back to default.
pub fn setting_value(entry: &Value, value: &str) -> Result<Option<String>, String> {
    let v = value.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("default") {
        return Ok(None);
    }
    let name = entry["name"].as_str().unwrap_or("");
    match entry["kind"].as_str().unwrap_or("text") {
        "number" => v.parse::<f64>().map(|_| Some(v.to_string())).map_err(|_| format!("{name} needs a number, got '{v}'")),
        "bool" => match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "on" | "yes" => Ok(Some("True".into())),
            "false" | "0" | "off" | "no" => Ok(Some("False".into())),
            _ => Err(format!("{name} needs True or False, got '{v}'")),
        },
        _ => Ok(Some(v.to_string())),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetArgs {
    #[serde(default)]
    name: Option<String>,
}

pub struct SettingsGet;
impl Command for SettingsGet {
    type Args = GetArgs;
    type Output = Value;
    const NAME: &'static str = "settings get";
    const SUMMARY: &'static str = "every setting (the Settings page), or one setting's cluster value, per-map overrides and default";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[Arg::optional("name", "setting name (TamingSpeedMultiplier) or full file|section|name key")];
    async fn run(ctx: Ctx, a: GetArgs) -> Result<Value, ApiError> {
        let Some(name) = a.name else { return Ok(settings_view(&ctx).await) };
        let (key, entry) = resolve_setting(&name)?;
        let c = ctx.cfg();
        let maps: BTreeMap<&String, &String> = c.map_settings.iter().filter_map(|(m, kv)| kv.get(&key).map(|v| (m, v))).collect();
        Ok(json!({
            "key": key,
            "kind": entry["kind"],
            "default": entry["default"],
            "apply_mode": entry["apply_mode"],
            "cluster": c.settings.get(&key),
            "maps": maps,
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetArgs {
    name: String,
    value: String,
    #[serde(default)]
    map: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

pub struct SettingsSet;
impl Command for SettingsSet {
    type Args = SetArgs;
    type Output = Value;
    const NAME: &'static str = "settings set";
    const SUMMARY: &'static str = "set one setting for the cluster or one map (--map), live on running maps; `default` clears it";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[
        Arg::positional("name", "setting name (TamingSpeedMultiplier) or full file|section|name key"),
        Arg::positional("value", "new value, or `default` to clear"),
        Arg::text("map", "set it for this map only (a per-map override)"),
        Arg::flag("dry-run", "show what would change and whether it applies live; change nothing"),
    ];
    async fn run(ctx: Ctx, a: SetArgs) -> Result<Value, ApiError> {
        let (key, entry) = resolve_setting(&a.name)?;
        let value = setting_value(&entry, &a.value)?;
        let c = ctx.cfg();
        let one = |k: &str, v: Value| Value::Object([(k.to_string(), v)].into_iter().collect());
        let kv = one(&key, json!(value.clone().unwrap_or_default()));
        let (scope, before, patch) = match &a.map {
            Some(m) => {
                let info = super::map_of(&c, m)?;
                let before = c.map_settings.get(&info.map).and_then(|kv| kv.get(&key)).cloned();
                (info.map.clone(), before, one("map_settings", one(&info.map, kv)))
            }
            None => ("cluster".to_string(), c.settings.get(&key).cloned(), one("settings", kv)),
        };
        let mut out = apply_settings(&ctx, &patch, a.dry_run).await?;
        out["setting"] = json!({ "key": key, "scope": scope, "from": before, "to": value, "apply_mode": entry["apply_mode"] });
        Ok(out)
    }
    fn text(out: &Value) -> String {
        settings_text(out)
    }
}

fn settings_text(out: &Value) -> String {
    let mut s = String::new();
    if let Some(st) = out.get("setting") {
        let show = |v: &Value| v.as_str().map(String::from).unwrap_or_else(|| "default".into());
        s.push_str(&format!("{} ({}): {} -> {}\n", st["key"].as_str().unwrap_or(""), st["scope"].as_str().unwrap_or(""), show(&st["from"]), show(&st["to"])));
    }
    for c in out["changes"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        s.push_str(&format!("  change: {c}\n"));
    }
    if let Some(r) = out["restart_reasons"].as_array().filter(|r| !r.is_empty()) {
        s.push_str(&format!("  needs a handover: {}\n", r.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
    }
    s.push_str(out["note"].as_str().unwrap_or(""));
    s.trim_end().to_string()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutArgs {
    patch: Value,
    #[serde(default)]
    dry_run: bool,
}

pub struct SettingsPut;
impl Command for SettingsPut {
    type Args = PutArgs;
    type Output = Value;
    const NAME: &'static str = "settings put";
    const SUMMARY: &'static str = "apply a Settings patch as the website's Save does (game, settings, map_settings, maps, mods, admins, extra_ini...)";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[
        Arg::json("patch", "JSON object with the fields to change, as `settings get` shows them"),
        Arg::flag("dry-run", "show what would change; change nothing"),
    ];
    async fn run(ctx: Ctx, a: PutArgs) -> Result<Value, ApiError> {
        if !a.patch.is_object() {
            return Err(ApiError::bad("--patch must be a JSON object"));
        }
        apply_settings(&ctx, &a.patch, a.dry_run).await
    }
    fn text(out: &Value) -> String {
        settings_text(out)
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HistoryArgs {
    #[serde(default)]
    limit: Option<usize>,
}

pub struct SettingsHistory;
impl Command for SettingsHistory {
    type Args = HistoryArgs;
    type Output = Value;
    const NAME: &'static str = "settings history";
    const SUMMARY: &'static str = "recent server settings changes with who changed what and undo state";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[Arg::number("limit", "max entries to return (default 30)")];
    async fn run(ctx: Ctx, a: HistoryArgs) -> Result<Value, ApiError> {
        let entries = crate::settings_history::list(&ctx.cfg().ark_dir, a.limit.unwrap_or(30).min(200));
        Ok(json!({ "ok": true, "entries": entries }))
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UndoArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

pub struct SettingsUndo;
impl Command for SettingsUndo {
    type Args = UndoArgs;
    type Output = Value;
    const NAME: &'static str = "settings undo";
    const SUMMARY: &'static str = "revert a previous settings change live (defaults to the most recent non-undone change)";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[
        Arg::text("id", "history entry id to undo (defaults to latest)"),
        Arg::flag("dry-run", "preview the undo patch without applying"),
    ];
    async fn run(ctx: Ctx, a: UndoArgs) -> Result<Value, ApiError> {
        let ark_dir = ctx.cfg().ark_dir.clone();
        let (target, patch) = crate::settings_history::undo_plan(&ark_dir, a.id.as_deref())
            .map_err(ApiError::bad)?;
        let out = apply_settings(&ctx, &patch, a.dry_run).await;
        // "Saved, but not everything is live" is still an undo that was saved.
        let saved = out.as_ref().map_or_else(|e| e.status == StatusCode::BAD_GATEWAY, |_| !a.dry_run);
        if saved {
            crate::settings_history::mark_undone(&ark_dir, &target.id, &ctx.who.name);
        }
        let mut out = out?;
        out["undone_id"] = json!(target.id);
        Ok(out)
    }
    fn text(out: &Value) -> String {
        settings_text(out)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeArgs {
    request: String,
    #[serde(default)]
    map: Option<String>,
}

pub struct SettingsPropose;
impl Command for SettingsPropose {
    type Args = ProposeArgs;
    type Output = Value;
    const NAME: &'static str = "settings propose";
    const SUMMARY: &'static str = "translate a plain-words server setting request into a catalog-validated preview (never auto-applies)";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[
        Arg::positional("request", "what you want to change in plain words"),
        Arg::text("map", "optional map scope for reading current values"),
    ];
    async fn run(ctx: Ctx, a: ProposeArgs) -> Result<Value, ApiError> {
        crate::settings_propose::propose_settings(&ctx, &a.request, a.map.as_deref()).await
    }
}

pub struct ModsStatus;
impl Command for ModsStatus {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "mods status";
    const SUMMARY: &'static str = "the cluster mod list and what each running map has mounted";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[];
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        Ok(crate::mods::status(&ctx.cfg()).await)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModArgs {
    id: String,
    #[serde(default)]
    dry_run: bool,
}

const MOD_ARGS: &[Arg] = &[Arg::positional("id", "Steam Workshop mod id"), Arg::flag("dry-run", "show the plan; change nothing")];

async fn edit_mods(ctx: Ctx, a: ModArgs, add: bool) -> Result<Value, ApiError> {
    if !config::valid_mod_id(&a.id) {
        return Err(ApiError::bad(format!("{} is not a Workshop id", a.id)));
    }
    let mut mods = ctx.cfg().mods;
    let had = mods.contains(&a.id);
    match (add, had) {
        (true, true) => return Ok(json!({ "ok": true, "note": format!("mod {} is already on", a.id), "changes": [] })),
        (false, false) => return Ok(json!({ "ok": true, "note": format!("mod {} is not on", a.id), "changes": [] })),
        (true, false) => mods.push(a.id.clone()),
        (false, true) => mods.retain(|m| *m != a.id),
    }
    apply_settings(&ctx, &json!({ "mods": mods }), a.dry_run).await
}

pub struct ModsAdd;
impl Command for ModsAdd {
    type Args = ModArgs;
    type Output = Value;
    const NAME: &'static str = "mods add";
    const SUMMARY: &'static str = "add a Workshop mod to the cluster: download, stage, mount live on running maps";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = MOD_ARGS;
    async fn run(ctx: Ctx, a: ModArgs) -> Result<Value, ApiError> {
        edit_mods(ctx, a, true).await
    }
    fn text(out: &Value) -> String {
        settings_text(out)
    }
}

pub struct ModsRemove;
impl Command for ModsRemove {
    type Args = ModArgs;
    type Output = Value;
    const NAME: &'static str = "mods remove";
    const SUMMARY: &'static str = "remove a Workshop mod from the cluster (live where the mod allows it)";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = MOD_ARGS;
    async fn run(ctx: Ctx, a: ModArgs) -> Result<Value, ApiError> {
        edit_mods(ctx, a, false).await
    }
    fn text(out: &Value) -> String {
        settings_text(out)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    query: String,
}

pub struct WorkshopSearch;
impl Command for WorkshopSearch {
    type Args = SearchArgs;
    type Output = Value;
    const NAME: &'static str = "workshop search";
    const SUMMARY: &'static str = "search the ARK Steam Workshop by name";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[Arg::words("query", "search words")];
    async fn run(_: Ctx, a: SearchArgs) -> Result<Value, ApiError> {
        let items = crate::steam::workshop_search(&a.query).await.map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
        Ok(json!({ "items": items }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfoArgs {
    ids: Vec<String>,
}

pub struct WorkshopInfo;
impl Command for WorkshopInfo {
    type Args = InfoArgs;
    type Output = Value;
    const NAME: &'static str = "workshop info";
    const SUMMARY: &'static str = "Steam Workshop details for mod ids";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[Arg::rest("ids", "Workshop mod ids")];
    async fn run(_: Ctx, a: InfoArgs) -> Result<Value, ApiError> {
        let items = crate::steam::workshop_details(a.ids).await.map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
        Ok(json!({ "items": items }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateArgs {
    name: String,
    #[serde(default)]
    note: String,
    settings: BTreeMap<String, String>,
}

pub struct TemplateSave;
impl Command for TemplateSave {
    type Args = TemplateArgs;
    type Output = Value;
    const NAME: &'static str = "template save";
    const SUMMARY: &'static str = "save a custom settings template (replaces one with the same name)";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[
        Arg::positional("name", "template name"),
        Arg::text("note", "one-line note"),
        Arg::json("settings", "JSON object of file|section|name keys to values"),
    ];
    async fn run(ctx: Ctx, a: TemplateArgs) -> Result<Value, ApiError> {
        save_template(&ctx, &a.name, &a.note, a.settings)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdArgs {
    id: String,
}

pub struct TemplateDelete;
impl Command for TemplateDelete {
    type Args = IdArgs;
    type Output = Value;
    const NAME: &'static str = "template delete";
    const SUMMARY: &'static str = "delete a custom settings template";
    const ARGS: &'static [Arg] = &[Arg::positional("id", "template id (tpl-...)")];
    async fn run(ctx: Ctx, a: IdArgs) -> Result<Value, ApiError> {
        delete_template(&ctx, &a.id)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessArgs {
    #[serde(default)]
    owner_emails: Option<Vec<String>>,
    #[serde(default)]
    friend_emails: Option<Vec<String>>,
    #[serde(default)]
    allow_password_login: Option<bool>,
}

pub struct AccessSet;
impl Command for AccessSet {
    type Args = AccessArgs;
    type Output = Value;
    const NAME: &'static str = "access set";
    const SUMMARY: &'static str = "Google sign-in lists (owners, friends) and the password-login switch";
    const ARGS: &'static [Arg] = &[
        Arg::json("owner-emails", "JSON list of owner Gmail addresses"),
        Arg::json("friend-emails", "JSON list of friend Gmail addresses"),
        Arg::json("allow-password-login", "true or false"),
    ];
    async fn run(ctx: Ctx, a: AccessArgs) -> Result<Value, ApiError> {
        crate::auth::update_access(&ctx, a.owner_emails, a.friend_emails, a.allow_password_login)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordArgs {
    who: String,
    password: String,
}

pub struct Password;
impl Command for Password {
    type Args = PasswordArgs;
    type Output = Value;
    const NAME: &'static str = "password";
    const SUMMARY: &'static str = "change the owner or friend website password (signs out everyone using the old one)";
    const ARGS: &'static [Arg] = &[Arg::positional("who", "owner or friend"), Arg::positional("password", "the new password (8+ characters)")];
    async fn run(ctx: Ctx, a: PasswordArgs) -> Result<Value, ApiError> {
        crate::auth::change_password(&ctx, &a.who, &a.password)
    }
}

pub struct GateState;
impl Command for GateState {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "gate state";
    const SUMMARY: &'static str = "staging passes, blocked hashes, known-good builds and circuit breakers as JSON (`ark gate` prints it as text)";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[];
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        Ok(crate::gate::gate_status_json(&ctx.cfg()))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonArgs {
    who: String,
    role: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    servers: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonRoleArgs {
    id: String,
    role: String,
    #[serde(default)]
    servers: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonId {
    id: String,
}

const SERVERS_ARG: Arg = Arg::json("servers", "JSON list of server ids (\"ark\" is the ARK cluster); leave out for all of them");
const ROLE_ARG: Arg = Arg::positional("role", "Helper, Manager or Owner");
const ID_ARG: &[Arg] = &[Arg::positional("id", "the person's id (see `ark people`)")];

pub struct People;
impl Command for People {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "people";
    const SUMMARY: &'static str = "who may manage the servers, and as what";
    const ARGS: &'static [Arg] = &[];
    const ACCESS: Access = Access::View;
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        Ok(crate::people::list(&ctx))
    }
}

pub struct PeopleAdd;
impl Command for PeopleAdd {
    type Args = PersonArgs;
    type Output = Value;
    const NAME: &'static str = "people add";
    const SUMMARY: &'static str = "add a person by name or email and get their one-use invite link";
    const ARGS: &'static [Arg] = &[Arg::positional("who", "name or email"), ROLE_ARG, Arg::optional("email", "their Google email"), SERVERS_ARG];
    async fn run(ctx: Ctx, a: PersonArgs) -> Result<Value, ApiError> {
        crate::people::add(&ctx, &a.who, a.email.as_deref(), &a.role, a.servers.as_deref())
    }
}

pub struct PeopleSet;
impl Command for PeopleSet {
    type Args = PersonRoleArgs;
    type Output = Value;
    const NAME: &'static str = "people set";
    const SUMMARY: &'static str = "change what a person may do";
    const ARGS: &'static [Arg] = &[Arg::positional("id", "the person's id (see `ark people`)"), ROLE_ARG, SERVERS_ARG];
    async fn run(ctx: Ctx, a: PersonRoleArgs) -> Result<Value, ApiError> {
        crate::people::set(&ctx, &a.id, &a.role, a.servers.as_deref())
    }
}

pub struct PeopleRemove;
impl Command for PeopleRemove {
    type Args = PersonId;
    type Output = Value;
    const NAME: &'static str = "people remove";
    const SUMMARY: &'static str = "take a person off the list; they are signed out at once";
    const ARGS: &'static [Arg] = ID_ARG;
    async fn run(ctx: Ctx, a: PersonId) -> Result<Value, ApiError> {
        crate::people::remove(&ctx, &a.id)
    }
}

pub struct PeopleLink;
impl Command for PeopleLink {
    type Args = PersonId;
    type Output = Value;
    const NAME: &'static str = "people link";
    const SUMMARY: &'static str = "make a new invite link for a person (the old one stops working)";
    const ARGS: &'static [Arg] = ID_ARG;
    async fn run(ctx: Ctx, a: PersonId) -> Result<Value, ApiError> {
        crate::people::relink(&ctx, &a.id)
    }
}
