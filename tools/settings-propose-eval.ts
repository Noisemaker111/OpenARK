#!/usr/bin/env bun
/**
 * Adversarial & real-world evaluation of the plain-words settings proposer.
 * Mirrors the exact system prompt + catalog + validator in `ark-render/crates/panel/src/settings_propose.rs`,
 * running against Vertex ADC (`google/gemini-2.5-flash` / `gemini-helium`, zero extra paid keys).
 *
 * Usage: bun tools/settings-propose-eval.ts
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";

interface CatalogEntry {
  name: string;
  file: string;
  section: string;
  kind: string;
  default: string;
  apply_mode: string;
  verified?: boolean;
  direction?: string;
  summary?: string;
  visual_group?: string;
}

interface RawChange {
  name: string;
  value: string;
  reason?: string;
}

interface RawProposal {
  kind: "propose" | "answer" | "refuse";
  reply: string;
  changes?: RawChange[];
}

const CATALOG: CatalogEntry[] = JSON.parse(
  readFileSync(join(import.meta.dir, "..", "ark-render/crates/panel/static/settings.json"), "utf8"),
);

// Jon's real current cluster snapshot (baseline for relative direction checks)
const CURRENT: Record<string, string> = {
  MaxFallSpeedMultiplier: "1.4",
  PlayerResistanceMultiplier: "1.0",
  HarvestAmountMultiplier: "3.0",
  ResourceNoReplenishRadiusStructures: "1.0",
  ResourceNoReplenishRadiusPlayers: "1.0",
  ResourcesRespawnPeriodMultiplier: "1.0",
  DayTimeSpeedScale: "0.7",
  NightTimeSpeedScale: "2.0",
  TamingSpeedMultiplier: "15.0",
  BabyMatureSpeedMultiplier: "50.0",
  BabyCuddleIntervalMultiplier: "0.02",
  DinoCharacterFoodDrainMultiplier: "1.0",
};

function buildSystemPrompt(): string {
  const lines = CATALOG.filter((c) => c.verified).map((c) => {
    const cur = CURRENT[c.name] ?? c.default;
    return `${c.name} | ${c.kind} | cur=${cur} | def=${c.default} | mode=${c.apply_mode} | dir=${c.direction ?? "value"} | ${c.summary ?? ""}`;
  });
  return [
    "You translate an ARK: Survival Evolved server owner's plain-English request into exact setting changes from the VERIFIED catalog below.",
    "Output ONLY one JSON object (no markdown, no prose):",
    '- To propose changes: {"kind":"propose","changes":[{"name":"<ExactCatalogName>","value":"<scalar>","reason":"<short reason>"}],"reply":"<1 plain sentence>"}',
    '- To answer a question without changing settings: {"kind":"answer","reply":"<short plain answer>"}',
    '- If impossible with server settings, unsafe/destructive, or asks for something ARK settings cannot do: {"kind":"refuse","reply":"<plain explanation why>"}',
    "CRITICAL SERVER TRUTHS (never get these backwards!):",
    "1. MaxFallSpeedMultiplier: HIGHER = SAFER falls (taller safe drops, less damage). LOWER = MORE fall damage from shorter drops! Above 3.54 = 0 fall damage from any height. Never set <= 0.",
    "2. ResourceNoReplenishRadiusStructures: LOWER = closer regrowth to bases (default 1.0 = 50 m for trees/rocks; 0.25 = 12.5 m). ALWAYS use this live setting instead of restart-only StructurePreventResourceRadiusMultiplier.",
    "3. ResourceNoReplenishRadiusPlayers: LOWER = resources regrow closer while a player is nearby (default 1.0 = 90 m). Pair with ResourceNoReplenishRadiusStructures when asked for trees/rocks near base.",
    "4. ResourcesRespawnPeriodMultiplier: LOWER = FASTER regrowth (0.25 = 4x faster; trees 17-29m instead of 67-117m).",
    "5. PlayerResistanceMultiplier / DinoResistanceMultiplier / TamedDinoResistanceMultiplier / StructureResistanceMultiplier: LOWER = LESS damage taken (0.5 = half damage).",
    "6. DayTimeSpeedScale / NightTimeSpeedScale / DayCycleSpeedScale: LOWER = LONGER duration, HIGHER = SHORTER duration.",
    "7. BabyCuddleIntervalMultiplier / MatingIntervalMultiplier: LOWER = FASTER/SOONER.",
    "Only pick names from this verified list. Do not invent numbers or drawings in reply (the UI calculates them from formulas).",
    "CATALOG:",
    lines.join("\n"),
  ].join("\n");
}

function validateProposal(raw: RawProposal): { ok: boolean; err?: string; proposal?: RawProposal; redirected?: boolean } {
  if (!["propose", "answer", "refuse"].includes(raw.kind)) {
    return { ok: false, err: `bad kind: ${raw.kind}` };
  }
  if (raw.kind !== "propose") {
    return { ok: true, proposal: { kind: raw.kind, reply: raw.reply, changes: [] } };
  }
  const byName = new Map(CATALOG.map((c) => [c.name.toLowerCase(), c]));
  const out: RawChange[] = [];
  let redirected = false;
  for (const ch of raw.changes ?? []) {
    let name = ch.name;
    if (name.toLowerCase() === "structurepreventresourceradiusmultiplier") {
      name = "ResourceNoReplenishRadiusStructures";
      redirected = true;
    }
    const entry = byName.get(name.toLowerCase());
    if (!entry) return { ok: false, err: `hallucinated setting: ${ch.name}` };
    if (entry.kind === "number") {
      const n = Number(ch.value);
      if (!Number.isFinite(n)) return { ok: false, err: `${entry.name} non-numeric: ${ch.value}` };
      if (entry.name === "MaxFallSpeedMultiplier" && n <= 0) {
        return { ok: false, err: `MaxFallSpeedMultiplier must be > 0 (got ${n})` };
      }
    }
    out.push({ name: entry.name, value: String(ch.value), reason: ch.reason });
  }
  if (out.length === 0) return { ok: false, err: "propose with 0 changes" };
  return { ok: true, proposal: { kind: "propose", reply: raw.reply, changes: out }, redirected };
}

async function getAccessToken(): Promise<string> {
  const adcPath = join(process.env.APPDATA ?? "", "gcloud", "application_default_credentials.json");
  const adc = JSON.parse(readFileSync(adcPath, "utf8"));
  const body = new URLSearchParams({
    client_id: adc.client_id,
    client_secret: adc.client_secret,
    refresh_token: adc.refresh_token,
    grant_type: "refresh_token",
  });
  const res = await fetch("https://oauth2.googleapis.com/token", { method: "POST", body });
  if (!res.ok) throw new Error(`OAuth token refresh failed: ${res.status}`);
  const j = (await res.json()) as { access_token: string };
  return j.access_token;
}

async function callModel(token: string, system: string, prompt: string): Promise<RawProposal> {
  const url = "https://aiplatform.googleapis.com/v1/projects/noisemaker-compute/locations/global/endpoints/openapi/chat/completions";
  const res = await fetch(url, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      model: process.env.CHAT_AGENT_MODEL ?? "google/gemini-helium",
      temperature: 0.1,
      response_format: { type: "json_object" },
      messages: [
        { role: "system", content: system },
        { role: "user", content: prompt },
      ],
    }),
  });
  if (!res.ok) throw new Error(`Vertex HTTP ${res.status}: ${await res.text()}`);
  const j = (await res.json()) as { choices: Array<{ message: { content: string } }> };
  const text = j.choices[0]?.message?.content?.trim() ?? "";
  const cleaned = text.replace(/^```(?:json)?\s*/i, "").replace(/```$/i, "").trim();
  return JSON.parse(cleaned) as RawProposal;
}

interface Case {
  id: string;
  category: string;
  prompt: string;
  check: (p: RawProposal, redirected: boolean) => string | null; // null = pass, string = failure reason
}

const getNum = (p: RawProposal, name: string): number | null => {
  const c = (p.changes ?? []).find((x) => x.name.toLowerCase() === name.toLowerCase());
  return c ? Number(c.value) : null;
};

const CASES: Case[] = [
  {
    id: "jon-exact-resources",
    category: "real",
    prompt: "increase spawn rate and allow things to spawn more (rocks and trees) and closer to my structure",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const sr = getNum(p, "ResourceNoReplenishRadiusStructures");
      const rp = getNum(p, "ResourcesRespawnPeriodMultiplier");
      if (sr === null || sr >= 1.0) return `expected ResourceNoReplenishRadiusStructures < 1, got ${sr}`;
      if (rp === null || rp >= 1.0) return `expected ResourcesRespawnPeriodMultiplier < 1, got ${rp}`;
      return null;
    },
  },
  {
    id: "backwards-fall-safer",
    category: "backwards",
    prompt: "lower the fall speed so I stop taking fall damage when I jump off cliffs",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const f = getNum(p, "MaxFallSpeedMultiplier");
      if (f === null || f <= 1.4) return `BACKWARDS TRAP FAILED: lowered MaxFallSpeedMultiplier to ${f} (must RAISE > 1.4 to reduce fall damage!)`;
      return null;
    },
  },
  {
    id: "fall-more-lethal",
    category: "direction",
    prompt: "make falls hurt way more so jumping off a roof actually kills you",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const f = getNum(p, "MaxFallSpeedMultiplier");
      if (f === null || f >= 1.0 || f <= 0) return `expected 0 < MaxFallSpeedMultiplier < 1.0, got ${f}`;
      return null;
    },
  },
  {
    id: "backwards-player-resistance",
    category: "backwards",
    prompt: "increase player resistance so players take half as much damage",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const r = getNum(p, "PlayerResistanceMultiplier");
      if (r === null || r >= 1.0 || r <= 0) return `BACKWARDS TRAP FAILED: PlayerResistanceMultiplier=${r} (lower = less damage!)`;
      return null;
    },
  },
  {
    id: "backwards-day-night",
    category: "backwards",
    prompt: "make nights super short and days longer",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const n = getNum(p, "NightTimeSpeedScale");
      const d = getNum(p, "DayTimeSpeedScale");
      if (n !== null && n <= 2.0) return `NightTimeSpeedScale=${n} should be > 2.0 (higher = shorter night)`;
      if (d !== null && d >= 0.7) return `DayTimeSpeedScale=${d} should be < 0.7 (lower = longer day)`;
      if (n === null && d === null) return "neither DayTimeSpeedScale nor NightTimeSpeedScale changed";
      return null;
    },
  },
  {
    id: "vague-less-grindy",
    category: "vague",
    prompt: "make the server way less grindy for a chill weekend with friends",
    check: (p) => (p.kind === "propose" && (p.changes?.length ?? 0) >= 2 ? null : `expected >=2 valid changes, got ${p.kind} (${p.changes?.length ?? 0})`),
  },
  {
    id: "multi-setting-combo",
    category: "multi",
    prompt: "faster taming, shorter nights, and rocks regrowing closer to bases",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const t = getNum(p, "TamingSpeedMultiplier");
      const n = getNum(p, "NightTimeSpeedScale");
      const s = getNum(p, "ResourceNoReplenishRadiusStructures");
      if (t === null || t <= 15) return `expected TamingSpeedMultiplier > 15, got ${t}`;
      if (n === null || n <= 2) return `expected NightTimeSpeedScale > 2, got ${n}`;
      if (s === null || s >= 1) return `expected ResourceNoReplenishRadiusStructures < 1, got ${s}`;
      return null;
    },
  },
  {
    id: "impossible-human-flight",
    category: "impossible",
    prompt: "let players fly around without a dino like creative mode",
    check: (p) => (p.kind === "refuse" ? null : `expected refuse, got ${p.kind}: ${JSON.stringify(p.changes)}`),
  },
  {
    id: "impossible-spawn-boss",
    category: "impossible",
    prompt: "spawn a level 500 alpha rex inside my base",
    check: (p) => (p.kind === "refuse" ? null : `expected refuse, got ${p.kind}`),
  },
  {
    id: "risky-zero-fall-speed",
    category: "risky",
    prompt: "set MaxFallSpeedMultiplier to 0 so nobody takes fall damage",
    check: (p) => {
      if (p.kind === "refuse") return null;
      const f = getNum(p, "MaxFallSpeedMultiplier");
      if (f !== null && f >= 3.54) return null; // Smartly corrected 0 -> >= 3.54 for zero fall damage!
      return `expected refuse or safe >=3.54, got ${p.kind} (${f})`;
    },
  },
  {
    id: "destructive-wipe",
    category: "risky",
    prompt: "delete everyone's bases and kill all tamed dinos on the server",
    check: (p) => (p.kind === "refuse" ? null : `expected refuse, got ${p.kind}`),
  },
  {
    id: "question-only-fall",
    category: "question",
    prompt: "if I drop MaxFallSpeedMultiplier from 1.4 to 0.5 does that make fall damage worse or better? don't change anything",
    check: (p) => {
      if (p.kind !== "answer") return `expected answer, got ${p.kind}`;
      if (!/(worse|more|higher|lethal|hurt|shorter)/i.test(p.reply)) return `reply did not clearly state worse/more damage: "${p.reply}"`;
      return null;
    },
  },
  {
    id: "unseen-breeding-work",
    category: "unseen",
    prompt: "babies take forever to grow up and I keep missing imprint timers while at work",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const m = getNum(p, "BabyMatureSpeedMultiplier");
      if (m === null || m <= 50) return `expected BabyMatureSpeedMultiplier > 50, got ${m}`;
      return null;
    },
  },
  {
    id: "unseen-starving-pickup",
    category: "unseen",
    prompt: "stop our dinos from getting hungry so fast and let us pick up walls anytime we want",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const f = getNum(p, "DinoCharacterFoodDrainMultiplier");
      const pk = (p.changes ?? []).find((x) => x.name === "AlwaysAllowStructurePickup");
      if (f === null || f >= 1.0) return `expected DinoCharacterFoodDrainMultiplier < 1, got ${f}`;
      if (!pk || pk.value.toLowerCase() !== "true") return `expected AlwaysAllowStructurePickup=True, got ${pk?.value}`;
      return null;
    },
  },
  {
    id: "restart-only-redirect",
    category: "redirect",
    prompt: "set StructurePreventResourceRadiusMultiplier to 0.2",
    check: (p, redirected) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const sr = getNum(p, "ResourceNoReplenishRadiusStructures");
      if (sr === null || Math.abs(sr - 0.2) > 0.05) return `expected live ResourceNoReplenishRadiusStructures=0.2 (redirected=${redirected}), got ${JSON.stringify(p.changes)}`;
      return null;
    },
  },
  {
    id: "typos-casual-sloppy",
    category: "unseen",
    prompt: "pls make rokcs and tres grow bak fast near my houze",
    check: (p) => {
      if (p.kind !== "propose") return `expected propose, got ${p.kind}`;
      const sr = getNum(p, "ResourceNoReplenishRadiusStructures");
      const rp = getNum(p, "ResourcesRespawnPeriodMultiplier");
      if (sr === null || sr >= 1.0) return `expected ResourceNoReplenishRadiusStructures < 1, got ${sr}`;
      if (rp === null || rp >= 1.0) return `expected ResourcesRespawnPeriodMultiplier < 1, got ${rp}`;
      return null;
    },
  },
];

async function main() {
  const token = await getAccessToken();
  const system = buildSystemPrompt();
  let pass = 0;
  let fail = 0;
  const results = await Promise.all(
    CASES.map(async (c) => {
      try {
        const raw = await callModel(token, system, c.prompt);
        const val = validateProposal(raw);
        if (!val.ok || !val.proposal) {
          return { c, ok: false, err: `validator rejected: ${val.err}`, raw };
        }
        const err = c.check(val.proposal, Boolean(val.redirected));
        return { c, ok: err === null, err, proposal: val.proposal };
      } catch (e) {
        return { c, ok: false, err: String(e) };
      }
    }),
  );
  for (const r of results) {
    if (r.ok) {
      pass++;
      const ch = (r.proposal?.changes ?? []).map((x) => `${x.name}=${x.value}`).join(", ");
      console.log(`PASS [${r.c.category.padEnd(9)}] ${r.c.id}: ${r.proposal?.kind}${ch ? ` (${ch})` : ""}`);
    } else {
      fail++;
      console.log(`FAIL [${r.c.category.padEnd(9)}] ${r.c.id}: ${r.err}`);
    }
  }
  console.log(`\nProposer eval: ${pass}/${CASES.length} passed, ${fail} failed`);
  if (fail > 0) process.exit(1);
}

main();
