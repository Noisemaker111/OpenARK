// A stand-in for the compute CLI in tests (OPENARK_COMPUTE="<bun> tools/gate/compute-stub.ts"): appends its argv to
// $COMPUTE_STUB_LOG, then runs the command after `--` here with COMPUTE_JOB_ID set (as compute does), or, with
// COMPUTE_STUB_EXIT set, exits with that code without running anything.
import { appendFileSync } from "node:fs";

const argv = process.argv.slice(2);
if (process.env.COMPUTE_STUB_LOG) appendFileSync(process.env.COMPUTE_STUB_LOG, `${JSON.stringify(argv)}\n`);
const fixed = process.env.COMPUTE_STUB_EXIT;
if (fixed !== undefined && fixed !== "") process.exit(Number(fixed));
const cmd = argv.slice(argv.indexOf("--") + 1);
if (cmd[0] === "bun") cmd[0] = process.execPath;
const p = Bun.spawn(cmd, { stdout: "inherit", stderr: "inherit", stdin: "ignore", env: { ...process.env, COMPUTE_JOB_ID: "cj-stub" } });
process.exit(await p.exited);
