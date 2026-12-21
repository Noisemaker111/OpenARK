// The files one winclient slot's Win64 folder holds for a `winclient.ts run`: stage a signed payload (WINCLIENT_PAYLOAD), clear old artifacts, keep results.
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/** Stages the signed payload and its `state.json` (which names the version the loader boots) into `win64/ark-payload/`; the returned function puts the slot back. */
export function stagePayload(win64: string, from: string): () => void {
  if (!from) return () => {};
  const names = (existsSync(from) ? readdirSync(from) : []).filter((n) => /^payload-v\d+\.(dll|manifest\.json)$/.test(n) || n === "state.json");
  if (!names.some((n) => n.endsWith(".dll")) || !names.includes("state.json")) throw new Error(`WINCLIENT_PAYLOAD=${from} needs a signed payload-v<N>.dll and its state.json`);
  const dir = join(win64, "ark-payload");
  mkdirSync(dir, { recursive: true });
  const statePath = join(dir, "state.json");
  const oldState = existsSync(statePath) ? readFileSync(statePath) : null;
  const added = names.filter((n) => n !== "state.json" && !existsSync(join(dir, n)));
  for (const n of names) copyFileSync(join(from, n), join(dir, n));
  console.log(`[run] staged ${names.join(", ")} into this slot only`);
  return () => { for (const n of added) rmSync(join(dir, n), { force: true }); if (oldState) writeFileSync(statePath, oldState); else rmSync(statePath, { force: true }); };
}

/** Where the payload's bench `ui-dump <name>` writes `<name>.json` (beside the game), and where a run keeps them. */
export const UI_DUMP_DIR = "ark-bench-ui";
export const RUN_UI_DIR = "ui";

/** WINCLIENT_WIN64_FILES: every file in `from` copied next to ShooterGame.exe for this run; the undo puts the slot back. */
export function stageWin64Files(win64: string, from: string): () => void {
  if (!from || !existsSync(from)) return () => {};
  const names = readdirSync(from).filter((n) => statSync(join(from, n)).isFile());
  const old = new Map(names.map((n) => [n, existsSync(join(win64, n)) ? readFileSync(join(win64, n)) : null]));
  for (const n of names) copyFileSync(join(from, n), join(win64, n));
  if (names.length) console.log(`[run] staged ${names.join(", ")} next to ShooterGame.exe for this run`);
  return () => {
    for (const [n, buf] of old) buf ? writeFileSync(join(win64, n), buf) : rmSync(join(win64, n), { force: true });
  };
}

export function cleanWin64Artifacts(win64: string): void {
  if (!existsSync(win64)) return;
  for (const name of (existsSync(win64) ? readdirSync(win64) : [])) {
    if (
      name === "d3d11.dll" ||
      name.startsWith("ark-render") ||
      name.startsWith("ark-bench") ||
      name.startsWith("ark-session-report")
    ) {
      rmSync(join(win64, name), { force: true, recursive: true });
    }
  }
}

export function keepArtifacts(win64: string, outDir: string): void {
  mkdirSync(outDir, { recursive: true });
  for (const name of (existsSync(win64) ? readdirSync(win64) : [])) {
    if (name.startsWith("ark-render") || name === "ark-bench-results.txt" || name.startsWith("ark-session-report")) {
      const src = join(win64, name);
      if (existsSync(src) && statSync(src).isFile()) {
        try {
          copyFileSync(src, join(outDir, name));
        } catch {}
      }
    }
  }
  const dumps = join(win64, UI_DUMP_DIR);
  if (existsSync(dumps) && statSync(dumps).isDirectory()) {
    const ui = join(outDir, RUN_UI_DIR);
    mkdirSync(ui, { recursive: true });
    for (const name of readdirSync(dumps).filter((n) => n.endsWith(".json"))) {
      try {
        copyFileSync(join(dumps, name), join(ui, name));
      } catch {}
    }
  }
  rmSync(join(win64, "d3d11.dll"), { force: true });
  rmSync(join(win64, "ark-bench.txt"), { force: true });
}

/** The line in a client script that marks where the join goes (menu steps run before it); without it the join comes first. */
export const JOIN_MARK = "{join}";

/** The bench script a run writes: the join and EnableCheats at the script's `{join}` line, else before the whole script. */
export function benchWithJoin(script: string, joinLine: string, adminPw: string): string {
  const body = script.replace(/\r\n/g, "\n");
  const join = [joinLine, `cmd EnableCheats ${adminPw}`].join("\n");
  const lines = body.split("\n");
  const at = lines.findIndex((l) => l.trim() === JOIN_MARK);
  if (at < 0) return [join, body].join("\n");
  if (lines.slice(at + 1).some((l) => l.trim() === JOIN_MARK)) throw new Error(`a client script may hold one ${JOIN_MARK} line`);
  lines[at] = join;
  return lines.join("\n");
}
