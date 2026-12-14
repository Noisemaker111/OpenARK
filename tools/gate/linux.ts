// gate/linux.ts — the gate's Linux lane on Windows: the Linux-only crates a change touches run on the
// box before anything is pushed (E66/E71: CI was the only Linux run, three ~5 min rounds to prove one
// branch). tools/check.ts runs it as a suite when such a crate changed since origin/main.
//
//   bun tools/gate/linux.ts <crate>...
//
// `vps test` builds the test profile, where code only tests use counts as used; a non-test
// `vps build --fast` of each crate catches dead code that warnings=deny fails in the release build
// (F69: `vps test arkfix` passed, then the parity run's release build failed on a dead function).
import path from "node:path";

const root = path.resolve(import.meta.dir, "../..");

export function laneSteps(crates: string[]): string[][] {
  return [["vps", "test", ...crates], ...crates.map((c) => ["vps", "build", c, "--fast"])];
}

if (import.meta.main) {
  const crates = process.argv.slice(2);
  if (!crates.length) {
    console.error("usage: bun tools/gate/linux.ts <crate>...");
    process.exit(2);
  }
  for (const step of laneSteps(crates)) {
    console.log(`$ openark ${step.join(" ")}`);
    const code = await Bun.spawn([process.execPath, "tools/openark.ts", ...step], { cwd: root, stdout: "inherit", stderr: "inherit" }).exited;
    if (code !== 0) {
      console.log(`linux lane FAILED: openark ${step.join(" ")} exited ${code}`);
      process.exit(code || 1);
    }
  }
  console.log(`linux lane ok: ${crates.join(", ")} tested and built (fast) on the box`);
}
