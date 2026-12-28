#!/usr/bin/env bun
// Asks ARK's own client program where it puts every element of every screen of `screens.txt`, and keeps the answers in
// `recordings/placed.json`. It starts no game: `ask.py` runs ARK's functions in the emulator of `stock-answers/`. It needs
// ARK's client program and its symbols (`openark pdb client` fetches both) and takes about three minutes.
//   bun truth-pack/placed/record.ts
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { gameFiles, listed } from "../score.ts";
import { objectsOf } from "../screens.ts";

const HERE = import.meta.dir;
const files = listed(join(HERE, "..", "screens.txt"));
const ark = await gameFiles(files);
const work = mkdtempSync(join(tmpdir(), "placed-"));
try {
  writeFileSync(join(work, "screens.json"), JSON.stringify(Object.fromEntries(files.map((f) => [f, objectsOf(readFileSync(join(ark, f)))]))));
  const venv = join(process.env.STOCK_ANSWERS_CACHE ?? "/var/tmp/stock-answers", "venv");
  const run = (...cmd: string[]) => {
    if (spawnSync(cmd[0]!, cmd.slice(1), { cwd: resolve(HERE, "..", ".."), stdio: "inherit" }).status !== 0) throw new Error(`${cmd[0]} did not finish; what it has is kept, so run this again`);
  };
  if (!existsSync(join(venv, "bin", "python"))) {
    run("python3", "-m", "venv", venv);
    run(join(venv, "bin", "pip"), "install", "-q", "unicorn==2.1.4", "capstone==5.0.7");
  }
  run(join(venv, "bin", "python"), join(HERE, "ask.py"), join(work, "screens.json"), join(work, "placed.json"));
  const got = JSON.parse(readFileSync(join(work, "placed.json"), "utf8")) as Record<string, { placed?: Record<string, number[] | string | null>; unknown?: string[]; stopped?: string }>;
  for (const [file, a] of Object.entries(got)) {
    const unsure = Object.entries(a.placed ?? {}).filter(([, v]) => typeof v === "string").map(([name]) => name);
    if (!a.placed || a.unknown?.length || unsure.length) throw new Error(`${file}: ${a.stopped ?? `${[...(a.unknown ?? []), ...unsure].join(", ")} not known`}`);
  }
  // A line a screen, so that a change shows which.
  writeFileSync(join(HERE, "..", "recordings", "placed.json"), `{\n${Object.entries(got).map(([f, a]) => `${JSON.stringify(f)}: ${JSON.stringify(a.placed)}`).join(",\n")}\n}\n`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
