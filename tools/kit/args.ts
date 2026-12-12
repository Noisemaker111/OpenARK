// args.ts — Declarative typed CLI flag parser for OpenARK tools.
// Supports boolean / string / number / repeatable-string flags, defaults,
// `--flag=val` and `--flag val` forms, `--` positional terminator, and
// `--help`/`-h` detection. Unknown flags and malformed values fail closed.

export interface BooleanFlagDef { type: "boolean"; default?: boolean; help?: string }
export interface StringFlagDef { type: "string"; default?: string; help?: string }
export interface NumberFlagDef { type: "number"; default?: number; help?: string }
export interface StringArrayFlagDef { type: "string[]"; default?: string[]; help?: string }
export type FlagDef = BooleanFlagDef | StringFlagDef | NumberFlagDef | StringArrayFlagDef;
export type FlagSpec = Record<string, FlagDef>;

type FlagValue<F extends FlagDef> = F extends BooleanFlagDef ? boolean
  : F extends StringFlagDef ? string
  : F extends NumberFlagDef ? number
  : F extends StringArrayFlagDef ? string[]
  : never;

/** Parsed values: flags with defaults are always present; optional flags may be undefined. */
export type ParsedFlags<S extends FlagSpec> = {
  [K in keyof S]: FlagValue<S[K]> | (undefined extends S[K]["default"] ? undefined : never);
};

export interface ParseFlagsResult<S extends FlagSpec> {
  values: ParsedFlags<S>;
  /** Non-flag arguments (including everything after `--`). */
  positional: string[];
  /** True when `--help` or `-h` appeared anywhere before `--`. */
  help: boolean;
}

function defaultFor<F extends FlagDef>(def: F): FlagValue<F> | undefined {
  if (def.type === "string[]") return [...(def.default ?? [])] as FlagValue<F>;
  return def.default as FlagValue<F> | undefined;
}

function parseBoolean(name: string, raw: string): boolean {
  const v = raw.trim().toLowerCase();
  if (v === "true" || v === "1" || v === "yes") return true;
  if (v === "false" || v === "0" || v === "no") return false;
  throw new Error(`invalid boolean for --${name}: "${raw}" (expected true/false)`);
}

function parseNumber(name: string, raw: string): number {
  const n = Number(raw);
  if (!Number.isFinite(n)) throw new Error(`invalid number for --${name}: "${raw}"`);
  return n;
}

/**
 * Parse `argv` (typically `process.argv.slice(2)`) against a declarative spec.
 * Flag names are the long `--name` forms from the spec keys.
 * Throws on unknown flags, missing values, and malformed numbers/booleans.
 */
export function parseFlags<S extends FlagSpec>(argv: readonly string[], spec: S): ParseFlagsResult<S> {
  const values: Record<string, unknown> = {};
  for (const [name, def] of Object.entries(spec)) values[name] = defaultFor(def);
  const positional: string[] = [];
  let help = false;
  let terminated = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (terminated) { positional.push(arg); continue; }
    if (arg === "--") { terminated = true; continue; }
    if (arg === "--help" || arg === "-h") { help = true; continue; }
    if (!arg.startsWith("--") || arg === "--") { positional.push(arg); continue; }

    const eq = arg.indexOf("=");
    const name = eq >= 0 ? arg.slice(2, eq) : arg.slice(2);
    const inlineVal = eq >= 0 ? arg.slice(eq + 1) : undefined;
    const def = spec[name];
    if (!def) throw new Error(`unknown flag --${name}`);

    if (def.type === "boolean") {
      values[name] = inlineVal === undefined ? true : parseBoolean(name, inlineVal);
      continue;
    }
    let raw = inlineVal;
    if (raw === undefined) {
      const next = argv[i + 1];
      if (next === undefined) throw new Error(`missing value for --${name}`);
      raw = next;
      i++;
    }
    if (def.type === "string") {
      values[name] = raw;
    } else if (def.type === "number") {
      values[name] = parseNumber(name, raw);
    } else {
      (values[name] as string[]).push(raw);
    }
  }
  return { values: values as ParsedFlags<S>, positional, help };
}

/** Render spec entries as aligned `--help` lines, one flag per line. */
export function formatHelp(spec: FlagSpec, opts: { title?: string; usage?: string } = {}): string {
  const lines: string[] = [];
  if (opts.title) lines.push(opts.title);
  if (opts.usage) lines.push(`Usage: ${opts.usage}`);
  const names = Object.keys(spec).sort();
  const width = Math.max(0, ...names.map((n) => n.length));
  for (const name of names) {
    const def = spec[name];
    const valueHint = def.type === "boolean" ? "" : def.type === "number" ? " <number>" : def.type === "string[]" ? " <string>..." : " <string>";
    const flag = `--${name}${valueHint}`.padEnd(width + 7);
    const extras: string[] = [];
    if (def.help) extras.push(def.help);
    if (def.type === "string[]" || def.type !== "boolean") {
      const d = def.default;
      if (d !== undefined) extras.push(`default: ${Array.isArray(d) ? d.join(",") : d}`);
    } else if (def.default !== undefined) {
      extras.push(`default: ${def.default}`);
    }
    lines.push(extras.length ? `${flag}  ${extras.join("  ")}` : flag.trimEnd());
  }
  lines.push("--help  Show this help");
  return lines.join("\n");
}
