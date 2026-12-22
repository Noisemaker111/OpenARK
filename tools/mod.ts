// mod.ts — `openark mod`: the seconds-long loop for building an ARK mod without launching ARK.
//
//   openark mod new <name> --kind ui|server [--at <iso>] [--json]
//       Scaffold a pure UI module (ark-ui + preview scene) or pure server module (livemods
//       mod.rs + Linux-only live.rs), stamp target/mod-started.json, and print the
//       `Mod-started: <iso>` commit trailer for `mod clock`.
//   openark mod clock [<range>] [--landed <iso|now>] [--json]
//       Check every commit in <range> (or the latest push in refs/remotes/origin/main's reflog)
//       carrying a `Mod-started: <iso>` trailer against the 2-minute budget. Exits 1 past 2 min.
//   openark mod add-clock --suite <results.json> [--json]
//       Check a whole suite of diverse mods (dev, holdout, stacked, back-to-back, synthetic).
//       Fails on the WORST mod (never an average or a single mod): total > 5 s, freeze > 100 ms,
//       or usable=false.
//   openark mod add-clock --started <iso> [--done <iso|now>] | --ms <n> | --receipt <live-mods.json>
//       Check turning on an existing mod in a running dev game/server against the 5-second budget
//       and 100 ms freeze budget. Exits 1 past 5 s, past 100 ms freeze, or if not done / unusable.
//   openark mod ui [scene] [--backdrop <png>] [--out <dir>] [--json]
//       Render the ark-ui preview scenes to PNG: ARK's own cooked UI textures (decoded once from
//       the local game files into a shared cache), the exact triangles the game submits
//       (ark_ui::lower), a system TTF for text. Prints each PNG's absolute path and the timings.
//   openark mod ui --dump <file.json> [--out <png>] [--backdrop <png>]
//       Render a frame a running game wrote (a bench script's `ui-dump <name>`, ark_ui::dump) the
//       same way: every panel the payload drew that frame, at its viewport size. PNG next to the
//       dump unless --out names one.
//   openark mod check [filter] [--crate ark-ui|livemods|all] [--api] [--json]
//       1. The mod's source against the real game API (mod-api.ts): every UPROPERTY the server
//          reads by name, every engine symbol and field binding the client uses, and the
//          client/server `arkmods` verbs, checked against ShooterGame(Server).pdb.
//       2. The pure Rust tests a mod's logic lives in: client UI (ark-ui) and server-side mod
//          logic (livemods' pure halves). Incremental, unoptimized, no game. `--api`: step 1 only.
//   openark mod
//       Print the loop: what each step proves and what still needs the real game.
//
// The game is never started or touched. During work this is the whole check; landing
// (`door`) queues the one reload into Jon's game.
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { testBinaries } from "./check.ts";
import { detectChangedFiles, planDevChecks, runDevCheck } from "./dev-check.ts";
import { apiCheck, arkpdbExamplesCached, type ApiReport } from "./mod-api.ts";
import { formatPerfTable, runModPerf } from "./mod-perf.ts";
import { commandError, flagValue, wantsJson } from "./openark-shared.ts";

const root = fileURLToPath(new URL("../", import.meta.url));
const ARK_RENDER = path.join(root, "ark-render");
const TEX_CATALOG = path.join(ARK_RENDER, "crates/ark-ui/src/tex.rs");

export const MOD_BUDGET_MIN = 2;
export const MOD_BUDGET_MS = MOD_BUDGET_MIN * 60_000;
export const MOD_ADD_BUDGET_MS = 5_000;
/** Longest single game-thread pause allowed while adding a mod (players never feel a freeze). */
export const MOD_ADD_FREEZE_BUDGET_MS = 100;
const FUTURE_SKEW_MS = 60_000;

export const modUsage = `openark mod — make a mod in <= ${MOD_BUDGET_MIN} min, add an existing mod in <= ${MOD_ADD_BUDGET_MS / 1000} s (freeze <= ${MOD_ADD_FREEZE_BUDGET_MS} ms, no ARK launch)

  openark mod new <name> --kind ui|server [--at <iso>]        scaffold a mod + stamp \`Mod-started: <iso>\` trailer
  openark mod clock [<range>] [--landed <iso|now>]            fail (exit 1) if any Mod-started commit took > ${MOD_BUDGET_MIN} min
  openark mod add-clock --suite <results.json>                fail (exit 1) if ANY mod in the suite > ${MOD_ADD_BUDGET_MS / 1000} s, freeze > ${MOD_ADD_FREEZE_BUDGET_MS} ms, or unusable (reports worst, never average)
  openark mod add-clock --started <iso> [--done <iso|now>]    fail (exit 1) if adding an existing mod took > ${MOD_ADD_BUDGET_MS / 1000} s
  openark mod add-clock --receipt <live-mods.json> [--started <iso>]   check a server's live-mods.json receipt against ${MOD_ADD_BUDGET_MS / 1000} s and ${MOD_ADD_FREEZE_BUDGET_MS} ms freeze
  openark mod add-clock --ms <ms> [--freeze-ms <ms>] [--label <name>]  check a measured add-mod duration (and longest freeze) against budgets
  openark mod ui [scene] [--backdrop <png>] [--out <dir>]     render UI scenes to PNG (ARK textures, game geometry)
  openark mod studio [--scene <f.json>] [--still|--clip|--side-by-side|--window|--library]  3D GPU studio (real local ARK models, ocean, FX, audio, live cost)
  openark mod ui --dump <file.json> [--out <png>]             render a frame the game dumped (bench script \`ui-dump\`) to PNG
  openark mod check [filter] [--crate ark-ui|livemods|all]    the mod vs the real game API (PDBs), perf gate, then its pure Rust tests
  openark mod check --api                                     the game-API check alone
  openark mod perf [feature] [--strict|--changed] [--gpu-replay <xml>]  measure latency/GT/RT/GPU/server/net budgets (worst first, no ARK)
  openark mod pack <new|build|test|watch|cook|inspect> [args] cooked data-only .uasset/.mod packager & warm-server test loop (wraps ark-render/tools/mod/mod.ts)

Where mod code goes so this loop covers it:
  client UI (menu, popup, wheel, HUD)  ark-render/crates/ark-ui: a pure draw(&Model, &mut DrawList) + a Scene in its preview module;
                                       the payload (ark-render) only reads the game into the Model and calls it
  server logic (summon, shrink, gate)  ark-render/crates/livemods/src/<feature>/mod.rs: pure rules + tests; game calls in live.rs
  cooked data (engram, item, structure subclass)  ark-render/tools/mod/uasset.ts (data-only Blueprints) + bun test ark-render/tools/mod

During work this loop is the whole check: never reload into Jon's game or The Island mid-work.
  real actors (scale, collision, net) on a test server   openark sim run <scenario> --testmap <map>
  into Jon's game                                        landing: door queues the one in-game reload`;

export interface ModArgs {
  sub: "ui" | "studio" | "check" | "perf" | "new" | "clock" | "add-clock" | "pack" | "help";
  filter: string;
  packArgs: string[];
  rawArgs: string[];
  crate: "ark-ui" | "livemods" | "all";
  kind?: "ui" | "server";
  at?: string;
  started?: string;
  done?: string;
  ms?: number;
  freezeMs?: number;
  receipt?: string;
  suite?: string;
  label?: string;
  landed?: string;
  backdrop?: string;
  out?: string;
  /** `mod ui --dump <file.json>`: a frame the game wrote, instead of the scenes. */
  dump?: string;
  /** `mod perf --gpu-replay <file.zip.xml>`: optional offline GPU replay timings. */
  gpuReplay?: string;
  strict: boolean;
  changed: boolean;
  api: boolean;
  localOnly: boolean;
  fast: boolean;
  json: boolean;
}

export function parseModArgs(args: string[]): ModArgs {
  const json = wantsJson(args);
  const head = args[0];
  if (head === "pack") {
    return {
      sub: "pack",
      filter: args[1] ?? "",
      packArgs: args.slice(1),
      rawArgs: [],
      crate: "all",
      strict: false,
      changed: false,
      api: false,
      localOnly: false,
      fast: false,
      json,
    };
  }
  const sub = head === "ui" || head === "studio" || head === "check" || head === "perf" || head === "new" || head === "clock" || head === "add-clock" ? head : "help";
  const valueFlags = new Set(["--backdrop", "--out", "--crate", "--dump", "--kind", "--landed", "--at", "--started", "--done", "--ms", "--freeze-ms", "--receipt", "--suite", "--label", "--gpu-replay"]);
  const positional = args.slice(1).filter((a, i, all) => !a.startsWith("--") && !valueFlags.has(all[i - 1] ?? ""));
  const crate = flagValue(args, "--crate") ?? (sub === "ui" ? "ark-ui" : "all");
  if (crate !== "ark-ui" && crate !== "livemods" && crate !== "all") throw new Error(`mod: --crate must be ark-ui, livemods or all (got ${crate})`);
  const dump = flagValue(args, "--dump");
  if (args.includes("--dump") && !dump) throw new Error("mod ui --dump takes a dump file (ui/<name>.json from a run)");
  const rawKind = flagValue(args, "--kind");
  if (sub === "new") {
    if (!positional[0]) throw new Error("mod new: pass a mod name (`openark mod new <name> --kind ui|server`)");
    if (rawKind !== "ui" && rawKind !== "server") throw new Error(`mod new: --kind must be ui or server (got ${rawKind ?? "none"})`);
  }
  const at = flagValue(args, "--at");
  if (args.includes("--at") && (!at || !Number.isFinite(Date.parse(at)))) throw new Error(`mod new --at takes a valid ISO timestamp (got ${at ?? "none"})`);
  const landed = flagValue(args, "--landed");
  if (args.includes("--landed") && (!landed || (landed !== "now" && !Number.isFinite(Date.parse(landed))))) {
    throw new Error(`mod clock --landed takes an ISO timestamp or "now" (got ${landed ?? "none"})`);
  }
  const started = flagValue(args, "--started");
  if (args.includes("--started") && (!started || !Number.isFinite(Date.parse(started)))) {
    throw new Error(`mod add-clock --started takes a valid ISO timestamp (got ${started ?? "none"})`);
  }
  const done = flagValue(args, "--done");
  if (args.includes("--done") && (!done || (done !== "now" && !Number.isFinite(Date.parse(done))))) {
    throw new Error(`mod add-clock --done takes an ISO timestamp or "now" (got ${done ?? "none"})`);
  }
  const rawMs = flagValue(args, "--ms");
  let ms: number | undefined;
  if (args.includes("--ms")) {
    ms = Number(rawMs);
    if (!rawMs || !Number.isFinite(ms)) throw new Error(`mod add-clock --ms takes a finite number of milliseconds (got ${rawMs ?? "none"})`);
  }
  const rawFreezeMs = flagValue(args, "--freeze-ms");
  let freezeMs: number | undefined;
  if (args.includes("--freeze-ms")) {
    freezeMs = Number(rawFreezeMs);
    if (!rawFreezeMs || !Number.isFinite(freezeMs)) {
      throw new Error(`mod add-clock --freeze-ms takes a finite number of milliseconds (got ${rawFreezeMs ?? "none"})`);
    }
  }
  const receipt = flagValue(args, "--receipt");
  if (args.includes("--receipt") && !receipt) throw new Error("mod add-clock --receipt takes a live-mods.json path");
  const suite = flagValue(args, "--suite");
  if (args.includes("--suite") && !suite) throw new Error("mod add-clock --suite takes a results JSON path");
  if (sub === "add-clock" && !started && ms === undefined && freezeMs === undefined && !receipt && !suite) {
    throw new Error("mod add-clock: pass --suite <results.json>, --started <iso>, --ms <n>, --freeze-ms <n>, or --receipt <live-mods.json>");
  }
  return {
    sub,
    filter: positional[0] ?? "",
    packArgs: [],
    rawArgs: args.slice(1),
    crate,
    kind: rawKind === "ui" || rawKind === "server" ? rawKind : undefined,
    at,
    started,
    done,
    ms,
    freezeMs,
    receipt,
    suite,
    label: flagValue(args, "--label"),
    landed,
    backdrop: flagValue(args, "--backdrop"),
    out: flagValue(args, "--out"),
    dump,
    gpuReplay: flagValue(args, "--gpu-replay"),
    strict: args.includes("--strict"),
    changed: args.includes("--changed"),
    api: args.includes("--api"),
    localOnly: args.includes("--local-only"),
    fast: args.includes("--fast"),
    json,
  };
}

// ---------------------------------------------------------------- mod new (scaffold + stamp)

const RUST_KEYWORDS = new Set([
  "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
  "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
  "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
  "where", "while", "abstract", "become", "box", "do", "final", "gen", "macro", "override", "priv",
  "try", "typeof", "unsized", "virtual", "yield",
]);

export interface ModNames {
  raw: string;
  snake: string;
  scene: string;
  title: string;
}

export function modNames(raw: string): ModNames {
  const s = raw.trim();
  if (s.length < 2 || s.length > 40 || !/^[a-z][a-z0-9]*(?:[-_][a-z0-9]+)*$/.test(s)) {
    throw new Error(`mod new: name must be 2-40 lowercase ascii chars (a-z, 0-9, '-' or '_'), starting with a letter (got ${JSON.stringify(raw)})`);
  }
  const snake = s.replace(/-/g, "_");
  if (RUST_KEYWORDS.has(snake)) throw new Error(`mod new: "${snake}" is a Rust keyword`);
  const scene = s.replace(/_/g, "-");
  const title = snake.split("_").map((w) => w[0]!.toUpperCase() + w.slice(1)).join(" ");
  return { raw: s, snake, scene, title };
}

/** Insert `pub mod <name>;` alphabetically into a crate's `lib.rs` without splitting `#[...]` attributes from their module. */
export function insertPubMod(src: string, name: string): string {
  const eol = src.includes("\r\n") ? "\r\n" : "\n";
  const lines = src.split(eol);
  if (lines.some((l) => l.trim() === `pub mod ${name};`)) throw new Error(`pub mod ${name}; already exists`);
  let first = -1;
  let last = -1;
  let insertAt = -1;
  for (let i = 0; i < lines.length; i++) {
    const m = /^pub mod ([a-z_][a-z0-9_]*);$/.exec(lines[i]!);
    if (!m) continue;
    let start = i;
    while (start > 0 && lines[start - 1]!.trimStart().startsWith("#[")) start--;
    if (first < 0) first = start;
    last = i;
    if (insertAt < 0 && m[1]! > name) insertAt = start;
  }
  if (first < 0) throw new Error("could not find any `pub mod ...;` declaration");
  if (insertAt < 0) insertAt = last + 1;
  lines.splice(insertAt, 0, `pub mod ${name};`);
  return lines.join(eol);
}

export function uiModTemplate(n: ModNames): string {
  return `//! ${n.title}: plain data in, \`DrawList\` out.
//! The payload (\`ark-render\`) reads the game into \`Model\` and calls \`draw\`;
//! \`openark mod ui ${n.scene}\` renders its preview scene to PNG without launching ARK.

use crate::color::palette;
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::widgets::{draw_ark_divider, draw_ark_tooltip_frame};

/// One label/value row on the card.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub label: String,
    pub value: String,
}

/// Pure view model for ${n.title}.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub title: String,
    pub rows: Vec<Row>,
}

const CARD_W: f32 = 300.0;
const PAD: f32 = 14.0;
const HEADER_H: f32 = 34.0;
const ROW_H: f32 = 18.0;

/// Width and height of \`m\` at \`scale\`.
pub fn size(list: &DrawList, m: &Model, scale: f32) -> (f32, f32) {
    let w = (CARD_W * scale).min((list.clip_x * 0.45).max(180.0));
    let h = (HEADER_H + m.rows.len() as f32 * ROW_H + PAD) * scale;
    (w, h)
}

/// Default placement (top-right margin).
pub fn place(list: &DrawList, w: f32, scale: f32) -> (f32, f32) {
    ((list.clip_x - w - 24.0 * scale).max(8.0), 54.0 * scale)
}

/// Draws \`m\` with its top-left at (\`x\`, \`y\`) at opacity \`alpha\`.
pub fn draw(list: &mut DrawList, m: &Model, x: f32, y: f32, alpha: f32, scale: f32) {
    if alpha <= 0.01 || m.rows.is_empty() {
        return;
    }
    let (w, h) = size(list, m, scale);
    let pad = PAD * scale;
    let start = list.cmds.len();

    draw_ark_tooltip_frame(list, x, y, w, h);
    let title_y = y + 17.0 * scale;
    list.draw_styled_text(x + pad, title_y, &m.title, TextStyle::HeaderGoBold, FontKind::Normal, 0.90 * scale, palette::ARK_HEADER_TEXT, TextAlign::Left, true);
    draw_ark_divider(list, x + pad, y + (HEADER_H - 4.0) * scale, w - pad * 2.0);

    let mut cy = y + HEADER_H * scale;
    for row in &m.rows {
        let mid_y = cy + ROW_H * 0.5 * scale;
        list.draw_styled_text(x + pad, mid_y, &row.label, TextStyle::HudShadowed, FontKind::Small, 0.80 * scale, palette::ARK_UI_TEXT, TextAlign::Left, true);
        list.draw_styled_text(x + w - pad, mid_y, &row.value, TextStyle::StatValue, FontKind::Small, 0.80 * scale, palette::ARK_HEADER_TEXT, TextAlign::Right, true);
        cy += ROW_H * scale;
    }
    list.fade_from(start, alpha);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;

    fn sample() -> Model {
        Model {
            title: "${n.title.toUpperCase()}".into(),
            rows: vec![Row { label: "Status".into(), value: "Ready".into() }],
        }
    }

    #[test]
    fn nothing_drawn_when_empty_or_faded() {
        let mut list = DrawList::new(1280.0, 720.0);
        draw(&mut list, &Model { title: "EMPTY".into(), rows: vec![] }, 10.0, 10.0, 1.0, 1.0);
        draw(&mut list, &sample(), 10.0, 10.0, 0.0, 1.0);
        assert!(list.cmds.is_empty());
    }

    #[test]
    fn draws_title_and_rows_on_screen() {
        let mut list = DrawList::new(1280.0, 720.0);
        let m = sample();
        let (w, _) = size(&list, &m, 1.0);
        let (x, y) = place(&list, w, 1.0);
        assert!(x >= 0.0 && x + w <= 1280.0 && y > 0.0);
        draw(&mut list, &m, x, y, 1.0, 1.0);
        let texts: Vec<&str> = list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect();
        assert_eq!(texts, vec!["${n.title.toUpperCase()}", "Status", "Ready"]);
    }
}
`;
}

export function uiSceneFnTemplate(n: ModNames): string {
  return `/// Sample data for \`${n.scene}\`: replace with what the payload reads into \`${n.snake}::Model\`.
fn ${n.snake}(list: &mut DrawList) {
    use crate::${n.snake}::{Model, Row, draw, place, size};
    let model = Model {
        title: "${n.title.toUpperCase()}".into(),
        rows: vec![
            Row { label: "Status".into(), value: "Ready".into() },
            Row { label: "Sample row".into(), value: "42".into() },
        ],
    };
    let (w, _) = size(list, &model, 1.0);
    let (x, y) = place(list, w, 1.0);
    draw(list, &model, x, y, 1.0, 1.0);
}
`;
}

/** Add one `Scene` entry to `SCENES` and its builder right before `#[cfg(test)]` in the preview module. */
export function insertScene(src: string, n: ModNames): string {
  const eol = src.includes("\r\n") ? "\r\n" : "\n";
  if (src.includes(`name: "${n.scene}"`)) throw new Error(`scene "${n.scene}" already exists`);
  const scenesStart = src.indexOf("pub const SCENES:");
  if (scenesStart < 0) throw new Error("could not find `pub const SCENES:` in preview scenes");
  const scenesEnd = src.indexOf(`${eol}];`, scenesStart);
  if (scenesEnd < 0) throw new Error("could not find end of SCENES array in preview scenes");
  const entry = `${eol}    Scene { name: "${n.scene}", about: "${n.title} preview", w: 1280.0, h: 720.0, build: ${n.snake} },`;
  const withEntry = src.slice(0, scenesEnd) + entry + src.slice(scenesEnd);
  const testMarker = `${eol}#[cfg(test)]${eol}`;
  const testAt = withEntry.indexOf(testMarker);
  if (testAt < 0) throw new Error("could not find `#[cfg(test)]` in preview scenes");
  const fnBlock = `${eol}${uiSceneFnTemplate(n).replace(/\n/g, eol)}`;
  return withEntry.slice(0, testAt) + fnBlock + withEntry.slice(testAt);
}

export function serverModTemplate(n: ModNames): string {
  return `//! ${n.title}: pure server rules and tests live here; game calls stay in \`live.rs\` (Linux only).

/// Settings for ${n.title}.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Pure decision rule: replace with this feature's rules so unit tests run without a server.
pub fn should_apply(cfg: Config) -> bool {
    cfg.enabled
}

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_enabled_flag() {
        assert!(should_apply(Config::default()));
        assert!(!should_apply(Config { enabled: false }));
    }
}
`;
}

export function serverLiveTemplate(n: ModNames): string {
  return `//! Game-thread half of ${n.title} (Linux only).
//! Wire \`crate::${n.snake}::tick(&st.dir);\` into \`pass()\` in \`livemods\` when active.

use std::path::Path;

pub fn tick(_dir: &Path) {}
`;
}

export interface ScaffoldResult {
  name: string;
  module: string;
  scene: string | null;
  kind: "ui" | "server";
  started: string;
  trailer: string;
  files: string[];
}

// Build scaffold paths from segments so door's reference graph does not tie every
// ark-ui / livemods lib.rs edit to tools/mod.ts -> tools/openark.ts -> all bun suites.
const UI_SRC_PARTS = ["ark-render", "crates", "ark-ui", "src"] as const;
const UI_SCENES_PARTS = ["preview", "scenes.rs"] as const;
const SERVER_SRC_PARTS = ["ark-render", "crates", "livemods", "src"] as const;

export function scaffoldMod(baseRoot: string, rawName: string, kind: "ui" | "server", startedIso: string): ScaffoldResult {
  const n = modNames(rawName);
  const trailer = `Mod-started: ${startedIso}`;
  const files: string[] = [];
  if (kind === "ui") {
    const uiDir = path.join(baseRoot, ...UI_SRC_PARTS);
    const uiRel = UI_SRC_PARTS.join("/");
    const modPath = path.join(uiDir, `${n.snake}.rs`);
    const libPath = path.join(uiDir, "lib.rs");
    const scenesPath = path.join(uiDir, ...UI_SCENES_PARTS);
    if (existsSync(modPath)) throw new Error(`mod new: ${path.relative(baseRoot, modPath)} already exists`);
    const nextLib = insertPubMod(readFileSync(libPath, "utf8"), n.snake);
    const nextScenes = insertScene(readFileSync(scenesPath, "utf8"), n);
    writeFileSync(modPath, uiModTemplate(n));
    writeFileSync(libPath, nextLib);
    writeFileSync(scenesPath, nextScenes);
    files.push(`${uiRel}/${n.snake}.rs`, `${uiRel}/lib.rs`, `${uiRel}/${UI_SCENES_PARTS.join("/")}`);
  } else {
    const srvDir = path.join(baseRoot, ...SERVER_SRC_PARTS);
    const srvRel = SERVER_SRC_PARTS.join("/");
    const modDir = path.join(srvDir, n.snake);
    const modPath = path.join(modDir, "mod.rs");
    const livePath = path.join(modDir, "live.rs");
    const libPath = path.join(srvDir, "lib.rs");
    if (existsSync(modDir) || existsSync(`${modDir}.rs`)) throw new Error(`mod new: ${path.relative(baseRoot, modDir)} already exists`);
    const nextLib = insertPubMod(readFileSync(libPath, "utf8"), n.snake);
    mkdirSync(modDir, { recursive: true });
    writeFileSync(modPath, serverModTemplate(n));
    writeFileSync(livePath, serverLiveTemplate(n));
    writeFileSync(libPath, nextLib);
    files.push(`${srvRel}/${n.snake}/mod.rs`, `${srvRel}/${n.snake}/live.rs`, `${srvRel}/lib.rs`);
  }
  const stampDir = path.join(baseRoot, "target");
  mkdirSync(stampDir, { recursive: true });
  writeFileSync(path.join(stampDir, "mod-started.json"), `${JSON.stringify({ name: n.raw, module: n.snake, scene: kind === "ui" ? n.scene : null, kind, started: startedIso, trailer, files }, null, 2)}\n`);
  return { name: n.raw, module: n.snake, scene: kind === "ui" ? n.scene : null, kind, started: startedIso, trailer, files };
}

function cmdNew(a: ModArgs): number {
  const started = a.at ?? new Date().toISOString();
  const res = scaffoldMod(root, a.filter, a.kind!, started);
  if (a.json) {
    console.log(JSON.stringify({ ok: true, ...res }, null, 2));
    return 0;
  }
  console.log(`mod new: scaffolded ${res.kind} mod "${res.name}" (${res.trailer})`);
  for (const f of res.files) console.log(`  ${f}`);
  console.log(`next (budget: ${MOD_BUDGET_MIN} min to landed):`);
  console.log(`  1. edit ${res.files[0]}`);
  console.log(`  2. bun tools/openark.ts mod check ${res.module} --crate ${res.kind === "ui" ? "ark-ui" : "livemods"}`);
  if (res.scene) console.log(`  3. bun tools/openark.ts mod ui ${res.scene}`);
  console.log(`  ${res.scene ? "4" : "3"}. git add ${res.files.join(" ")} && git commit -m "${res.scene ?? res.module}: <what>" --trailer "${res.trailer}"`);
  console.log(`  ${res.scene ? "5" : "4"}. door`);
  return 0;
}

// ---------------------------------------------------------------- mod clock (10-minute gate)

export interface ReflogPush {
  sha: string;
  at: string;
  ms: number;
}

export interface ClockCommit {
  sha: string;
  subject: string;
  body: string;
}

export interface ClockEntry {
  sha: string;
  subject: string;
  started: string;
  landed: string;
  elapsedMs: number;
  ok: boolean;
  reason?: string;
}

/** Last `Mod-started: <iso>` commit trailer in a commit body, or null. */
export function parseModStarted(body: string): string | null {
  const matches = Array.from(body.matchAll(/^Mod-started:[ \t]*(\S+)[ \t]*$/gim), (m) => m[1]!);
  return matches.at(-1) ?? null;
}

/** Chronological (oldest-first) `update by push` entries from `git reflog show --date=iso-strict refs/remotes/origin/main`. */
export function parseReflogPushes(out: string): ReflogPush[] {
  const rows: ReflogPush[] = [];
  for (const line of out.split(/\r?\n/)) {
    const m = /^([0-9a-f]{7,40})\s+\S+@\{([^}]+)\}:\s*(.*)$/.exec(line.trim());
    if (!m || !m[3]!.includes("update by push")) continue;
    const ms = Date.parse(m[2]!);
    if (!Number.isFinite(ms)) continue;
    rows.push({ sha: m[1]!, at: m[2]!, ms });
  }
  return rows.reverse();
}

/** Landing range for a bare `openark mod clock` (door `after`): previous push to newest push. */
export function defaultClockRange(pushes: ReflogPush[], isAncestor: (a: string, b: string) => boolean): { range: string; landedAt: string } | null {
  const latest = pushes.at(-1);
  if (!latest) return null;
  const prev = pushes.at(-2);
  if (prev && prev.sha !== latest.sha && isAncestor(prev.sha, latest.sha)) {
    return { range: `${prev.sha}..${latest.sha}`, landedAt: latest.at };
  }
  return { range: latest.sha, landedAt: latest.at };
}

export function formatDuration(ms: number): string {
  const neg = ms < 0;
  const totalSec = Math.round(Math.abs(ms) / 1000);
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return `${neg ? "-" : ""}${m}:${String(s).padStart(2, "0")}`;
}

export function evaluateClockCommit(c: ClockCommit, landedIso: string | null): ClockEntry | null {
  const started = parseModStarted(c.body);
  if (!started) return null;
  const startedMs = Date.parse(started);
  if (!Number.isFinite(startedMs)) {
    return { sha: c.sha, subject: c.subject, started, landed: landedIso ?? "unknown", elapsedMs: 0, ok: false, reason: `invalid Mod-started timestamp "${started}"` };
  }
  if (!landedIso) {
    return { sha: c.sha, subject: c.subject, started, landed: "unlanded", elapsedMs: 0, ok: true, reason: "not in refs/remotes/origin/main push reflog yet (pass --landed now to check)" };
  }
  const landedMs = Date.parse(landedIso);
  if (!Number.isFinite(landedMs)) {
    return { sha: c.sha, subject: c.subject, started, landed: landedIso, elapsedMs: 0, ok: false, reason: `invalid landed timestamp "${landedIso}"` };
  }
  const elapsedMs = landedMs - startedMs;
  if (elapsedMs < -FUTURE_SKEW_MS) {
    return { sha: c.sha, subject: c.subject, started, landed: landedIso, elapsedMs, ok: false, reason: `Mod-started is ${formatDuration(-elapsedMs)} after landed time` };
  }
  if (elapsedMs > MOD_BUDGET_MS) {
    return { sha: c.sha, subject: c.subject, started, landed: landedIso, elapsedMs, ok: false, reason: `over ${MOD_BUDGET_MIN}m budget by ${formatDuration(elapsedMs - MOD_BUDGET_MS)}` };
  }
  return { sha: c.sha, subject: c.subject, started, landed: landedIso, elapsedMs, ok: true };
}

function gitOut(args: string[], cwd = root): { ok: boolean; out: string; err: string } {
  const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  return { ok: r.exitCode === 0, out: new TextDecoder().decode(r.stdout).trim(), err: new TextDecoder().decode(r.stderr).trim() };
}

function isAncestor(a: string, b: string): boolean {
  return gitOut(["merge-base", "--is-ancestor", a, b]).ok;
}

function readCommitsForClock(spec: string): ClockCommit[] {
  const args = spec.includes("..")
    ? ["log", "--reverse", "--format=%H%x00%s%x00%B%x01", spec]
    : ["log", "-1", "--format=%H%x00%s%x00%B%x01", spec];
  const r = gitOut(args);
  if (!r.ok) throw new Error(`mod clock: git ${args.join(" ")}: ${r.err}`);
  return r.out
    .split("\x01")
    .map((s) => s.trim())
    .filter(Boolean)
    .map((s) => {
      const [sha, subject, body] = s.split("\x00") as [string, string, string];
      return { sha, subject, body: body ?? "" };
    });
}

function clock(a: ModArgs): number {
  const landedOverride = a.landed === "now" ? new Date().toISOString() : a.landed;
  const reflog = gitOut(["reflog", "show", "--date=iso-strict", "refs/remotes/origin/main"]);
  const pushes = reflog.ok ? parseReflogPushes(reflog.out) : [];
  let range = a.filter;
  if (!range) {
    const def = defaultClockRange(pushes, isAncestor);
    if (!def) {
      if (a.json) console.log(JSON.stringify({ ok: true, budget_min: MOD_BUDGET_MIN, range: null, entries: [], note: "no update by push entry in refs/remotes/origin/main reflog" }, null, 2));
      else console.log("mod clock: no `update by push` entry in refs/remotes/origin/main reflog; nothing to check");
      return 0;
    }
    range = def.range;
  }
  const commits = readCommitsForClock(range);
  const entries = commits
    .map((c) => {
      const landedAt = landedOverride ?? pushes.find((p) => isAncestor(c.sha, p.sha))?.at ?? null;
      return evaluateClockCommit(c, landedAt);
    })
    .filter((e): e is ClockEntry => e !== null);
  const ok = entries.every((e) => e.ok);
  if (a.json) {
    console.log(JSON.stringify({ ok, budget_min: MOD_BUDGET_MIN, range, scanned: commits.length, entries }, null, 2));
  } else if (!entries.length) {
    console.log(`mod clock: ${commits.length} commit(s) in ${range}, none carry a Mod-started trailer`);
  } else {
    for (const e of entries) {
      const label = e.landed === "unlanded" ? "skip" : e.ok ? "ok  " : "FAIL";
      const dur = e.landed === "unlanded" ? "-:--" : formatDuration(e.elapsedMs);
      console.log(`${label} ${e.sha.slice(0, 8)}  ${dur.padStart(5)} / ${MOD_BUDGET_MIN}:00  started=${e.started}  landed=${e.landed}  ${e.subject}${e.reason ? ` (${e.reason})` : ""}`);
    }
    if (!ok) console.log(`mod clock: FAIL — at least one mod commit exceeded the ${MOD_BUDGET_MIN}-minute budget`);
  }
  return ok ? 0 : 1;
}

// ---------------------------------------------------------------- mod add-clock (5-second gate)

export interface LiveModsReceipt {
  phase?: string;
  why?: string;
  mods?: string[];
  wanted?: string[];
  freeze_ms?: number | null;
  max_freeze_ms?: number | null;
  add_total_ms?: number | null;
  mtime_s?: number;
  mtime_ns?: number;
}

export interface AddClockResult {
  label: string;
  elapsedMs: number;
  budgetMs: number;
  freezeMs?: number;
  freezeBudgetMs: number;
  ok: boolean;
  source: "ms" | "timestamps" | "receipt";
  reason?: string;
}

export function evaluateAddClockMs(
  elapsedMs: number,
  label = "mod",
  source: AddClockResult["source"] = "ms",
  freezeMs?: number,
): AddClockResult {
  if (!Number.isFinite(elapsedMs) || elapsedMs < 0) {
    return { label, elapsedMs, budgetMs: MOD_ADD_BUDGET_MS, freezeMs, freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS, ok: false, source, reason: `invalid duration ${elapsedMs} ms` };
  }
  const reasons: string[] = [];
  if (elapsedMs > MOD_ADD_BUDGET_MS) {
    reasons.push(`over ${(MOD_ADD_BUDGET_MS / 1000).toFixed(2)} s budget by ${((elapsedMs - MOD_ADD_BUDGET_MS) / 1000).toFixed(2)} s`);
  }
  if (freezeMs !== undefined) {
    if (!Number.isFinite(freezeMs) || freezeMs < 0) {
      reasons.push(`invalid freeze ${freezeMs} ms`);
    } else if (freezeMs > MOD_ADD_FREEZE_BUDGET_MS) {
      reasons.push(`freeze ${freezeMs.toFixed(0)} ms over ${MOD_ADD_FREEZE_BUDGET_MS} ms budget by ${(freezeMs - MOD_ADD_FREEZE_BUDGET_MS).toFixed(0)} ms`);
    }
  }
  if (reasons.length) {
    return {
      label,
      elapsedMs,
      budgetMs: MOD_ADD_BUDGET_MS,
      freezeMs,
      freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS,
      ok: false,
      source,
      reason: reasons.join("; "),
    };
  }
  return { label, elapsedMs, budgetMs: MOD_ADD_BUDGET_MS, freezeMs, freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS, ok: true, source };
}

export function evaluateAddReceipt(receipt: LiveModsReceipt, opts: { started?: string; done?: string; label?: string; freezeMs?: number } = {}): AddClockResult {
  const mods = receipt.mods ?? [];
  const wanted = receipt.wanted ?? [];
  const label = opts.label ?? (wanted.length ? wanted.join(",") : mods.length ? mods.join(",") : "live-mods");
  const measuredFreeze =
    typeof opts.freezeMs === "number" && Number.isFinite(opts.freezeMs)
      ? opts.freezeMs
      : typeof receipt.max_freeze_ms === "number" && Number.isFinite(receipt.max_freeze_ms)
        ? receipt.max_freeze_ms
        : typeof receipt.freeze_ms === "number" && Number.isFinite(receipt.freeze_ms)
          ? receipt.freeze_ms
          : undefined;
  if (receipt.phase !== "done") {
    return {
      label,
      elapsedMs: typeof receipt.add_total_ms === "number" ? receipt.add_total_ms : typeof receipt.freeze_ms === "number" ? receipt.freeze_ms : 0,
      budgetMs: MOD_ADD_BUDGET_MS,
      freezeMs: measuredFreeze,
      freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS,
      ok: false,
      source: "receipt",
      reason: `receipt phase is "${receipt.phase ?? "unknown"}"${receipt.why ? `: ${receipt.why}` : ""}`,
    };
  }
  const missing = wanted.filter((id) => !mods.includes(id));
  if (missing.length) {
    return {
      label,
      elapsedMs: typeof receipt.add_total_ms === "number" ? receipt.add_total_ms : typeof receipt.freeze_ms === "number" ? receipt.freeze_ms : 0,
      budgetMs: MOD_ADD_BUDGET_MS,
      freezeMs: measuredFreeze,
      freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS,
      ok: false,
      source: "receipt",
      reason: `wanted mod(s) not mounted: ${missing.join(",")}`,
    };
  }
  if (opts.started) {
    const startMs = Date.parse(opts.started);
    const doneMs = opts.done
      ? opts.done === "now"
        ? Date.now()
        : Date.parse(opts.done)
      : typeof receipt.mtime_s === "number"
        ? receipt.mtime_s * 1000 + Math.round((receipt.mtime_ns ?? 0) / 1e6)
        : NaN;
    if (!Number.isFinite(startMs) || !Number.isFinite(doneMs)) {
      return { label, elapsedMs: 0, budgetMs: MOD_ADD_BUDGET_MS, freezeMs: measuredFreeze, freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS, ok: false, source: "receipt", reason: "invalid started/receipt timestamp" };
    }
    if (doneMs < startMs) {
      return { label, elapsedMs: doneMs - startMs, budgetMs: MOD_ADD_BUDGET_MS, freezeMs: measuredFreeze, freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS, ok: false, source: "receipt", reason: "started is after done timestamp" };
    }
    return evaluateAddClockMs(doneMs - startMs, label, "receipt", measuredFreeze);
  }
  const totalMs =
    typeof receipt.add_total_ms === "number" && Number.isFinite(receipt.add_total_ms)
      ? receipt.add_total_ms
      : typeof receipt.freeze_ms === "number" && Number.isFinite(receipt.freeze_ms)
        ? receipt.freeze_ms
        : NaN;
  if (!Number.isFinite(totalMs)) {
    return { label, elapsedMs: 0, budgetMs: MOD_ADD_BUDGET_MS, freezeMs: measuredFreeze, freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS, ok: false, source: "receipt", reason: "receipt has no add_total_ms/freeze_ms and no --started was given" };
  }
  return evaluateAddClockMs(totalMs, label, "receipt", measuredFreeze);
}

export interface AddSuiteEntry {
  id: string;
  label?: string;
  role?: string;
  axis?: string;
  elapsedMs: number;
  freezeMs: number;
  usable: boolean;
  usableDetail?: string;
}

export interface AddSuiteResult {
  ok: boolean;
  budgetMs: number;
  freezeBudgetMs: number;
  count: number;
  entries: (AddClockResult & { role?: string; axis?: string; usable: boolean; usableDetail?: string })[];
  worstElapsed: { label: string; elapsedMs: number } | null;
  worstFreeze: { label: string; freezeMs: number } | null;
  unusable: string[];
  reason?: string;
}

/**
 * Evaluates a whole suite of mod-add measurements. Fails on the WORST mod
 * (never an average, never a single mod): any mod exceeding `MOD_ADD_BUDGET_MS`,
 * exceeding `MOD_ADD_FREEZE_BUDGET_MS`, or reporting `usable !== true` fails the suite.
 */
export function evaluateAddSuite(rawEntries: AddSuiteEntry[]): AddSuiteResult {
  if (!Array.isArray(rawEntries) || rawEntries.length === 0) {
    return {
      ok: false,
      budgetMs: MOD_ADD_BUDGET_MS,
      freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS,
      count: 0,
      entries: [],
      worstElapsed: null,
      worstFreeze: null,
      unusable: [],
      reason: "suite has no mod entries",
    };
  }
  const entries = rawEntries.map((e) => {
    const lbl = e.label ? `${e.label} (${e.id})` : e.id;
    const base = evaluateAddClockMs(e.elapsedMs, lbl, "ms", e.freezeMs);
    const usable = e.usable === true;
    const reasons: string[] = [];
    if (base.reason) reasons.push(base.reason);
    if (!usable) reasons.push(`content unusable${e.usableDetail ? `: ${e.usableDetail}` : ""}`);
    return {
      ...base,
      ok: base.ok && usable,
      role: e.role,
      axis: e.axis,
      usable,
      usableDetail: e.usableDetail,
      reason: reasons.length ? reasons.join("; ") : undefined,
    };
  });
  let worstElapsed = { label: entries[0]!.label, elapsedMs: entries[0]!.elapsedMs };
  let worstFreeze = { label: entries[0]!.label, freezeMs: entries[0]!.freezeMs ?? 0 };
  const unusable: string[] = [];
  for (const e of entries) {
    if (Number.isFinite(e.elapsedMs) && e.elapsedMs > worstElapsed.elapsedMs) {
      worstElapsed = { label: e.label, elapsedMs: e.elapsedMs };
    }
    const fm = e.freezeMs ?? 0;
    if (Number.isFinite(fm) && fm > worstFreeze.freezeMs) {
      worstFreeze = { label: e.label, freezeMs: fm };
    }
    if (!e.usable) unusable.push(e.label);
  }
  const failing = entries.filter((e) => !e.ok);
  const ok = failing.length === 0;
  const parts: string[] = [];
  if (worstElapsed.elapsedMs > MOD_ADD_BUDGET_MS) {
    parts.push(`worst time ${worstElapsed.label} ${(worstElapsed.elapsedMs / 1000).toFixed(2)} s > ${(MOD_ADD_BUDGET_MS / 1000).toFixed(2)} s`);
  }
  if (worstFreeze.freezeMs > MOD_ADD_FREEZE_BUDGET_MS) {
    parts.push(`worst freeze ${worstFreeze.label} ${worstFreeze.freezeMs.toFixed(0)} ms > ${MOD_ADD_FREEZE_BUDGET_MS} ms`);
  }
  if (unusable.length) {
    parts.push(`unusable: ${unusable.join(", ")}`);
  }
  if (!ok && parts.length === 0) {
    parts.push(`${failing.length} mod(s) failed`);
  }
  return {
    ok,
    budgetMs: MOD_ADD_BUDGET_MS,
    freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS,
    count: entries.length,
    entries,
    worstElapsed,
    worstFreeze,
    unusable,
    reason: ok ? undefined : parts.join("; "),
  };
}

function addClock(a: ModArgs): number {
  if (a.suite) {
    const file = callerPath(a.suite);
    const parsed = JSON.parse(readFileSync(file, "utf8")) as AddSuiteEntry[] | { entries?: AddSuiteEntry[]; mods?: AddSuiteEntry[] };
    const list = Array.isArray(parsed) ? parsed : (parsed.entries ?? parsed.mods ?? []);
    const sr = evaluateAddSuite(list);
    if (a.json) {
      console.log(JSON.stringify(sr, null, 2));
    } else {
      for (const e of sr.entries) {
        const tag = e.ok ? "ok  " : "FAIL";
        const meta = [e.role, e.axis].filter(Boolean).join("/");
        const usableTxt = e.usable ? "usable=yes" : "usable=NO";
        console.log(`${tag} ${e.label}${meta ? ` [${meta}]` : ""}  ${(e.elapsedMs / 1000).toFixed(2)} s / ${(e.budgetMs / 1000).toFixed(2)} s, freeze ${(e.freezeMs ?? 0).toFixed(0)} ms / ${e.freezeBudgetMs} ms, ${usableTxt}${e.reason ? ` (${e.reason})` : ""}`);
      }
      if (sr.worstElapsed && sr.worstFreeze) {
        console.log(`worst: time=${sr.worstElapsed.label} ${(sr.worstElapsed.elapsedMs / 1000).toFixed(2)} s, freeze=${sr.worstFreeze.label} ${sr.worstFreeze.freezeMs.toFixed(0)} ms, unusable=${sr.unusable.length}/${sr.count}`);
      }
      if (!sr.ok) {
        console.log(`mod add-clock: FAIL — ${sr.reason}`);
      }
    }
    return sr.ok ? 0 : 1;
  }
  let res: AddClockResult;
  if (a.receipt) {
    const file = callerPath(a.receipt);
    const receipt = JSON.parse(readFileSync(file, "utf8")) as LiveModsReceipt;
    res = evaluateAddReceipt(receipt, { started: a.started, done: a.done, label: a.label, freezeMs: a.freezeMs });
  } else if (a.ms !== undefined) {
    res = evaluateAddClockMs(a.ms, a.label ?? "mod", "ms", a.freezeMs);
  } else if (a.started) {
    const startMs = Date.parse(a.started);
    const doneMs = a.done && a.done !== "now" ? Date.parse(a.done) : Date.now();
    res = doneMs < startMs
      ? { label: a.label ?? "mod", elapsedMs: doneMs - startMs, budgetMs: MOD_ADD_BUDGET_MS, freezeMs: a.freezeMs, freezeBudgetMs: MOD_ADD_FREEZE_BUDGET_MS, ok: false, source: "timestamps", reason: "started is after done timestamp" }
      : evaluateAddClockMs(doneMs - startMs, a.label ?? "mod", "timestamps", a.freezeMs);
  } else {
    res = evaluateAddClockMs(a.freezeMs ?? 0, a.label ?? "mod", "ms", a.freezeMs);
  }
  if (a.json) {
    console.log(JSON.stringify(res, null, 2));
  } else {
    const tag = res.ok ? "ok  " : "FAIL";
    const freezePart = res.freezeMs !== undefined ? `, freeze ${res.freezeMs.toFixed(0)} ms / ${res.freezeBudgetMs} ms` : "";
    console.log(`${tag} add ${res.label}  ${(res.elapsedMs / 1000).toFixed(2)} s / ${(res.budgetMs / 1000).toFixed(2)} s${freezePart}${res.reason ? ` (${res.reason})` : ""}`);
    if (!res.ok) console.log(`mod add-clock: FAIL — adding an existing mod exceeded the ${(MOD_ADD_BUDGET_MS / 1000).toFixed(0)}-second / ${MOD_ADD_FREEZE_BUDGET_MS} ms freeze budget`);
  }
  return res.ok ? 0 : 1;
}

/** Where `mod ui --dump` writes: `--out` as given, else the dump's own path as .png. */
export function dumpPngPath(dump: string, out?: string): string {
  return out ?? (dump.toLowerCase().endsWith(".json") ? dump.slice(0, -5) : dump) + ".png";
}

/** A path argument as the caller typed it (openark runs this script from ark-render/). */
function callerPath(p: string): string {
  return path.resolve(process.env.OPENARK_CALLER_CWD ?? process.cwd(), p);
}

/** Every `/Game/...` texture the ark-ui catalog draws, read from its source (one list, no copy). */
export function catalogTexturePaths(src: string): string[] {
  return [...new Set(Array.from(src.matchAll(/"(\/Game\/[^"]+)"/g), (m) => m[1]))];
}

/** `/Game/A/B/Name.Name` -> `A/B/Name.uasset` under ShooterGame/Content, and the PNG name the preview loads. */
export function textureFiles(unrealPath: string): { rel: string; png: string } {
  const [pkg, obj] = unrealPath.replace(/^\/Game\//, "").split(".");
  return { rel: `${pkg}.uasset`, png: `${obj ?? path.posix.basename(pkg)}.png` };
}

/** Shared across worktrees: decoded once per PC from the local game files, never committed. */
export function textureCacheDir(): string {
  return process.env.OPENARK_UI_TEXTURES || path.join(homedir(), ".cache", "openark", "ui-textures");
}

interface TextureExport {
  dir: string;
  contentDir: string;
  total: number;
  cached: number;
  decoded: number;
  missing: string[];
  ms: number;
}

/** Shared default real-ARK HUD backdrop across worktrees (`--backdrop none` restores flat teal gradient). */
export function defaultBackdropPath(): string | undefined {
  const cached = path.join(homedir(), ".cache", "openark", "ui-backdrop", "default.png");
  if (existsSync(cached)) return cached;
  const fallbacks = [
    path.join(root, "target", "agent-e2e", "sp", "3-emote.png"),
    path.join(homedir(), "Projects", "OpenARK", "target", "agent-e2e", "sp", "3-emote.png"),
  ];
  const src = fallbacks.find((p) => existsSync(p));
  if (!src) return undefined;
  try {
    mkdirSync(path.dirname(cached), { recursive: true });
    copyFileSync(src, cached);
    return cached;
  } catch {
    return src;
  }
}

async function exportTextures(): Promise<TextureExport> {
  const t0 = performance.now();
  const dir = textureCacheDir();
  const stampFile = path.join(dir, ".tex-stamp.json");
  try {
    const texStat = statSync(TEX_CATALOG);
    if (existsSync(stampFile)) {
      const s = JSON.parse(readFileSync(stampFile, "utf8")) as {
        mtimeMs: number;
        size: number;
        contentDir: string;
        total: number;
        cached: number;
        missing: string[];
      };
      if (s.mtimeMs === texStat.mtimeMs && s.size === texStat.size) {
        return { dir, contentDir: s.contentDir, total: s.total, cached: s.cached, decoded: 0, missing: s.missing, ms: Math.round(performance.now() - t0) };
      }
    }
  } catch {}
  const { extractTextureFromUasset, resolveContentDir } = await import("../ark-render/tools/ark-assets.ts");
  const { encodePngRgba } = await import("../ark-render/tools/ark-assets-render.ts");
  const contentDir = resolveContentDir();
  mkdirSync(dir, { recursive: true });
  const paths = catalogTexturePaths(readFileSync(TEX_CATALOG, "utf8"));
  let cached = 0;
  let decoded = 0;
  const missing: string[] = [];
  for (const p of paths) {
    const { rel, png } = textureFiles(p);
    const src = path.join(contentDir, rel);
    const dst = path.join(dir, png);
    if (!existsSync(src)) {
      if (existsSync(dst)) cached++;
      else missing.push(p);
      continue;
    }
    if (existsSync(dst) && statSync(dst).mtimeMs >= statSync(src).mtimeMs) {
      cached++;
      continue;
    }
    try {
      const tex = extractTextureFromUasset(readFileSync(src));
      writeFileSync(dst, encodePngRgba(tex.rgba, tex.width, tex.height));
      decoded++;
    } catch {
      missing.push(p);
    }
  }
  try {
    const texStat = statSync(TEX_CATALOG);
    writeFileSync(stampFile, JSON.stringify({ mtimeMs: texStat.mtimeMs, size: texStat.size, contentDir, total: paths.length, cached: paths.length - missing.length, missing }));
  } catch {}
  return { dir, contentDir, total: paths.length, cached, decoded, missing, ms: Math.round(performance.now() - t0) };
}

function newestMtimeMs(dirs: string[]): number {
  let newest = 0;
  const stack = [...dirs];
  while (stack.length) {
    const cur = stack.pop()!;
    let st;
    try { st = statSync(cur); } catch { continue; }
    if (!st.isDirectory()) {
      if (st.mtimeMs > newest) newest = st.mtimeMs;
      continue;
    }
    let entries;
    try { entries = readdirSync(cur, { withFileTypes: true }); } catch { continue; }
    for (const e of entries) {
      if (e.name === "target" || e.name === "node_modules") continue;
      stack.push(path.join(cur, e.name));
    }
  }
  return newest;
}

function previewSrcHash(inputs: string[]): string {
  const files: string[] = [];
  const stack = [...inputs];
  while (stack.length) {
    const cur = stack.pop()!;
    let st;
    try { st = statSync(cur); } catch { continue; }
    if (!st.isDirectory()) {
      files.push(cur);
      continue;
    }
    let entries;
    try { entries = readdirSync(cur, { withFileTypes: true }); } catch { continue; }
    for (const e of entries) {
      if (e.name === "target" || e.name === "node_modules") continue;
      stack.push(path.join(cur, e.name));
    }
  }
  files.sort();
  const h = createHash("sha256");
  h.update(`${process.platform}-${process.arch}\n`);
  for (const f of files) {
    h.update(path.relative(root, f).replace(/\\/g, "/"));
    h.update("\0");
    try { h.update(readFileSync(f)); } catch {}
    h.update("\0");
  }
  return h.digest("hex").slice(0, 20);
}

/** Shared cross-worktree cache for the compiled `ui-preview` binary, keyed by source content hash. */
export function previewBinCacheDir(): string {
  return process.env.OPENARK_UI_PREVIEW_CACHE || path.join(homedir(), ".cache", "openark", "ui-preview-bin");
}

/** Builds lightweight `ui-preview` binary (no #[cfg(test)] compilation), skipping Cargo when fresh or cached across worktrees. */
async function buildPreviewBin(): Promise<{ exe: string | null; ms: number; ok: boolean; cached: boolean; log: string }> {
  const t0 = performance.now();
  const exeName = process.platform === "win32" ? "ui-preview.exe" : "ui-preview";
  const binPath = path.join(root, "target", "debug", exeName);
  const inputs = [
    path.join(ARK_RENDER, "Cargo.toml"),
    path.join(ARK_RENDER, "Cargo.lock"),
    path.join(ARK_RENDER, "crates", "ark-ui"),
    path.join(ARK_RENDER, "crates", "ui-raster"),
    path.join(ARK_RENDER, "crates", "ark-mesh-preview"),
  ];
  if (existsSync(binPath)) {
    try {
      if (statSync(binPath).mtimeMs >= newestMtimeMs(inputs)) {
        return { exe: binPath, ms: Math.round(performance.now() - t0), ok: true, cached: true, log: "" };
      }
    } catch {}
  }
  // Cross-worktree content-addressed cache: a brand-new worktree hits this in ~15 ms with zero Cargo compile!
  const srcHash = previewSrcHash(inputs);
  const sharedBin = path.join(previewBinCacheDir(), srcHash, exeName);
  if (existsSync(sharedBin)) {
    return { exe: sharedBin, ms: Math.round(performance.now() - t0), ok: true, cached: true, log: "" };
  }
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const args = ["build", "--manifest-path", path.join(ARK_RENDER, "Cargo.toml"), "-p", "ark-ui", "--features", "preview", "--bin", "ui-preview", "--message-format=json-render-diagnostics"];
  const p = Bun.spawn([cargo, ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const exitCode = await p.exited;
  let exe: string | null = existsSync(binPath) ? binPath : null;
  for (const line of out.split("\n")) {
    if (!line.startsWith("{")) continue;
    try {
      const a = JSON.parse(line) as { reason?: string; executable?: string; target?: { name?: string } };
      if (a.reason === "compiler-artifact" && a.executable && a.target?.name === "ui-preview") exe = a.executable;
    } catch {}
  }
  const ok = exitCode === 0 && Boolean(exe);
  if (ok && exe) {
    try {
      mkdirSync(path.dirname(sharedBin), { recursive: true });
      copyFileSync(exe, sharedBin);
    } catch {}
  }
  return {
    exe,
    ms: Math.round(performance.now() - t0),
    ok,
    cached: false,
    log: err.split("\n").filter((l) => /^(error|warning)|-->|^\s+\|/.test(l)).slice(0, 60).join("\n"),
  };
}

interface Built {
  exes: { name: string; exe: string }[];
  ms: number;
  ok: boolean;
  log: string;
}

const PACKAGES = { "ark-ui": "ark-ui", livemods: "livemods" } as const;

/** `cargo test --no-run` for the crates (dev profile: unoptimized, incremental), test binaries out. */
async function build(crates: string[], features: string[]): Promise<Built> {
  const t0 = performance.now();
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const args = ["test", "--manifest-path", path.join(ARK_RENDER, "Cargo.toml"), "--lib", "--no-run", "--message-format=json-render-diagnostics"];
  for (const c of crates) args.push("-p", c);
  if (features.length) args.push("--features", features.join(","));
  const p = Bun.spawn([cargo, ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const r = { exitCode: await p.exited };
  const exes = testBinaries(root, out).map((b) => ({ name: b.name.split(" ").pop() ?? b.name, exe: b.exe }));
  return { exes, ms: Math.round(performance.now() - t0), ok: r.exitCode === 0, log: err.split("\n").filter((l) => /^(error|warning)|-->|^\s+\|/.test(l)).slice(0, 60).join("\n") };
}

function run(exe: string, testArgs: string[], env: Record<string, string> = {}): { ok: boolean; out: string; ms: number } {
  const t0 = performance.now();
  const r = Bun.spawnSync([exe, ...testArgs], { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...env } });
  return { ok: r.exitCode === 0, out: new TextDecoder().decode(r.stdout) + new TextDecoder().decode(r.stderr), ms: Math.round(performance.now() - t0) };
}

export interface PreviewLine {
  scene: string;
  png: string;
  ms: number;
  textures: string;
  text: string;
}

/** `PREVIEW <scene> <abs png path> ms=<n> textures=<a>/<b> text=<kind>` lines from the render test. */
export function parsePreviewLines(out: string): PreviewLine[] {
  // Not anchored: libtest prints "test <name> ... " on the same line before the first one.
  return Array.from(out.matchAll(/PREVIEW (\S+) (.+?) ms=(\d+) textures=(\S+) text=(\S+)\r?$/gm), (m) => ({ scene: m[1], png: m[2], ms: Number(m[3]), textures: m[4], text: m[5] }));
}

async function ui(a: ModArgs): Promise<number> {
  const t0 = performance.now();
  const [tex, b] = await Promise.all([exportTextures(), buildPreviewBin()]);
  if (!b.ok || !b.exe) {
    console.error(b.log || "cargo build --bin ui-preview failed for ark-ui");
    return commandError("mod ui: ark-ui preview binary did not build", a.json, 1);
  }
  const env: Record<string, string> = { OPENARK_UI_TEXTURES: tex.dir };
  if (a.fast) env.OPENARK_PREVIEW_SS = "1";
  const backdrop = a.backdrop === "none" ? undefined : a.backdrop ? callerPath(a.backdrop) : defaultBackdropPath();
  if (backdrop) env.OPENARK_PREVIEW_BACKDROP = backdrop;
  if (a.dump) {
    const dump = callerPath(a.dump);
    if (!existsSync(dump)) return commandError(`mod ui --dump: no file ${dump}`, a.json, 1);
    Object.assign(env, { OPENARK_PREVIEW_DUMP: dump, OPENARK_PREVIEW_DUMP_PNG: dumpPngPath(dump, a.out ? callerPath(a.out) : undefined) });
  } else {
    Object.assign(env, { OPENARK_PREVIEW_OUT: a.out ? callerPath(a.out) : path.join(root, "target", "ui-preview"), OPENARK_PREVIEW_SCENE: a.filter });
  }
  const r = run(b.exe, [], env);
  const shots = parsePreviewLines(r.out);
  const totalMs = Math.round(performance.now() - t0);
  const report = { ok: r.ok, scenes: shots, backdrop: backdrop ?? "gradient", timings: { textures_ms: tex.ms, build_ms: b.ms, build_cached: b.cached, render_ms: r.ms, total_ms: totalMs }, textures: { dir: tex.dir, from: tex.contentDir, loaded: tex.total - tex.missing.length, total: tex.total, missing: tex.missing } };
  if (a.json) console.log(JSON.stringify(report, null, 2));
  else {
    if (!r.ok) console.error(r.out.split("\n").filter((l) => /panicked|assert|error|no scene|not a ui-dump|schema/.test(l)).join("\n"));
    for (const s of shots) console.log(`${s.scene.padEnd(18)} ${s.png}  (${s.ms} ms)`);
    console.log(`textures ${tex.total - tex.missing.length}/${tex.total} from ${tex.contentDir}${tex.decoded ? ` (${tex.decoded} decoded now)` : ""}; backdrop ${backdrop ? path.basename(backdrop) : "gradient"}; text ${shots[0]?.text ?? "?"}`);
    console.log(`time: textures ${tex.ms} ms, build ${b.ms} ms${b.cached ? " (cached)" : ""}, render ${r.ms} ms, total ${totalMs} ms — ARK not launched`);
  }
  return r.ok && shots.length > 0 ? 0 : 1;
}

function printApi(r: ApiReport): void {
  for (const f of r.findings) console.log(`${f.level === "error" ? "FAIL" : "warn"} ${f.check.padEnd(8)} ${f.at}  ${f.msg}`);
  for (const s of r.steps) console.log(`${s.skipped ? "SKIP" : "api "} ${s.name.padEnd(8)} ${s.note}${s.skipped ? "" : ` (${s.ms} ms)`}`);
}

async function check(a: ModArgs): Promise<number> {
  const t0 = performance.now();
  if (a.api) {
    const r = await apiCheck(root);
    if (a.json) console.log(JSON.stringify(r, null, 2));
    else {
      printApi(r);
      console.log(`time: ${r.ms} ms — ARK not launched`);
    }
    return r.ok ? 0 : 1;
  }
  const crates = a.crate === "all" ? ["ark-ui", "livemods"] : [PACKAGES[a.crate]];
  const features = crates.includes("ark-ui") ? ["ark-ui/preview"] : [];
  // Avoid Cargo target/.cargo-lock contention when arkpdb examples need a build.
  const canOverlap = arkpdbExamplesCached(root);
  let api: Promise<ApiReport>;
  let b: Built;
  if (canOverlap) {
    api = apiCheck(root);
    b = await build(crates, features);
  } else {
    b = await build(crates, features);
    api = apiCheck(root);
  }
  const results = b.ok
    ? b.exes.map((e) => {
        const r = run(e.exe, a.filter ? [a.filter] : []);
        const m = r.out.match(/test result: \w+\. (\d+) passed; (\d+) failed/);
        return { crate: e.name, ok: r.ok, passed: Number(m?.[1] ?? 0), failed: Number(m?.[2] ?? 0), ms: r.ms, failures: r.ok ? "" : r.out.split("\n").filter((l) => /FAILED|panicked|assert/.test(l)).slice(0, 20).join("\n") };
      })
    : [];
  const apiReport = await api;
  const dirtyFiles = detectChangedFiles(false);
  const perfFiles = dirtyFiles.filter((f) => /^ark-render\/crates\/(ark-render|livemods)\/src\//.test(f));
  const perfReport = perfFiles.length
    ? runModPerf({ mode: "changed", changedFiles: perfFiles, onlyFeatures: a.filter ? [a.filter] : undefined })
    : null;
  // Auto-run cross-platform remote check whenever Windows-only client files or Linux-only server files are dirty,
  // so agents never discover Windows warnings or Linux live.rs errors for the first time at `door`.
  const dirtyCross = a.localOnly
    ? []
    : detectChangedFiles(true).filter((f) =>
        /^ark-render\/crates\/(ark-render|ark-loader|arkfix)\//.test(f) ||
        /^ark-render\/crates\/livemods\/src\/.*live\.rs$/.test(f),
      );
  const crossResult = dirtyCross.length
    ? await runDevCheck({ ...planDevChecks(dirtyCross, { filter: a.filter }), runApi: false, runHygiene: false, runPerf: false })
    : null;
  const ok = b.ok && results.every((r) => r.ok) && apiReport.ok && (perfReport?.ok ?? true) && (crossResult?.ok ?? true);
  const totalMs = Math.round(performance.now() - t0);
  if (a.json) console.log(JSON.stringify({ ok, api: apiReport, ...(perfReport ? { perf: perfReport } : {}), build_ms: b.ms, total_ms: totalMs, results, ...(crossResult ? { cross: crossResult } : {}) }, null, 2));
  else {
    printApi(apiReport);
    if (perfReport) {
      if (!perfReport.ok) console.log(formatPerfTable({ ...perfReport, features: perfReport.features.filter((f) => !f.ok) }));
      else console.log(`ok   perf       ${perfFiles.length} changed file(s) within budget (${perfReport.ms} ms)`);
    }
    if (!b.ok) console.error(b.log || "cargo test --no-run failed");
    for (const r of results) {
      console.log(`${r.ok ? "ok  " : "FAIL"} ${r.crate.padEnd(10)} ${r.passed} passed, ${r.failed} failed (${r.ms} ms)`);
      if (r.failures) console.log(r.failures);
    }
    if (crossResult) {
      for (const s of crossResult.steps) {
        const tag = s.ok ? "ok  " : "FAIL";
        console.log(`${tag} ${s.name.padEnd(28)} ${(s.ms / 1000).toFixed(1)} s  ${s.summary}`);
        if (s.details) console.log(s.details);
      }
    }
    console.log(`time: api ${apiReport.ms} ms, tests build ${b.ms} ms${crossResult ? `, cross ${crossResult.totalMs} ms` : ""}, total ${totalMs} ms${a.filter ? ` (filter "${a.filter}")` : ""} — ARK not launched`);
  }
  return ok ? 0 : 1;
}

// Keep path built from segments so door's reference graph does not fan out static imports.
const PACK_MOD_PARTS = ["ark-render", "tools", "mod", "mod.ts"] as const;

export function packModScriptPath(baseRoot = root): string {
  return path.join(baseRoot, ...PACK_MOD_PARTS);
}

async function cmdPack(packArgs: string[]): Promise<number> {
  const script = packModScriptPath(root);
  if (!existsSync(script)) {
    return commandError(`mod pack script missing: ${script}`, wantsJson(packArgs));
  }
  const cwd = process.env.OPENARK_CALLER_CWD ?? process.cwd();
  const proc = Bun.spawn([process.execPath, script, ...packArgs], { cwd, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

function cmdStudio(args: string[]): number {
  const exe = path.join(root, "target", "release", process.platform === "win32" ? "ark-studio.exe" : "ark-studio");
  if (!existsSync(exe)) {
    console.error(`mod studio: ${exe} not built yet. Build it with:\n  compute --here -- cargo build --release --manifest-path tools/ark-studio/Cargo.toml`);
    return 1;
  }
  const r = Bun.spawnSync([exe, ...args], { cwd: root, stdin: "inherit", stdout: "inherit", stderr: "inherit" });
  return r.exitCode ?? 1;
}

export async function main(args: string[]): Promise<number> {
  let a: ModArgs;
  try {
    a = parseModArgs(args);
  } catch (e) {
    return commandError(e instanceof Error ? e.message : String(e), wantsJson(args));
  }
  if (a.sub === "pack") return cmdPack(a.packArgs);
  if (a.sub === "new") {
    try {
      return cmdNew(a);
    } catch (e) {
      return commandError(e instanceof Error ? e.message : String(e), a.json);
    }
  }
  if (a.sub === "clock") {
    try {
      return clock(a);
    } catch (e) {
      return commandError(e instanceof Error ? e.message : String(e), a.json);
    }
  }
  if (a.sub === "add-clock") {
    try {
      return addClock(a);
    } catch (e) {
      return commandError(e instanceof Error ? e.message : String(e), a.json);
    }
  }
  if (a.sub === "ui") return ui(a);
  if (a.sub === "studio") return cmdStudio(a.rawArgs);
  if (a.sub === "check") return check(a);
  if (a.sub === "perf") {
    const mode = a.strict ? "strict" : a.changed ? "changed" : "report";
    const changedFiles = mode === "changed" ? detectChangedFiles(false) : [];
    const r = runModPerf({
      mode,
      onlyFeatures: a.filter ? a.filter.split(",").map((s) => s.trim()).filter(Boolean) : undefined,
      gpuReplayPath: a.gpuReplay,
      changedFiles,
    });
    if (a.json) console.log(JSON.stringify(r, null, 2));
    else console.log(formatPerfTable(r));
    return r.ok ? 0 : 1;
  }
  console.log(modUsage);
  return 0;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
