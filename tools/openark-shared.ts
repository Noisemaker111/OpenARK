// openark-shared.ts — small shared helpers for the openark CLI modules (kept separate so openark.ts and openark-ops.ts never import each other).

export async function runCapture(argv: string[], cwd: string): Promise<{ code: number; out: string }> {
  const proc = Bun.spawn(argv, { cwd, stdout: "pipe", stderr: "pipe" });
  const [so, se, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { code, out: `${so}\n${se}` };
}

export async function runCaptureTimeout(argv: string[], timeoutMs: number): Promise<{ code: number; out: string }> {
  const proc = Bun.spawn(argv, { stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => {
    try {
      proc.kill();
    } catch {
      // already exited
    }
  }, timeoutMs);
  try {
    const [so, se, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
    return { code, out: `${so}\n${se}` };
  } finally {
    clearTimeout(timer);
  }
}

export function commandError(message: string, json: boolean, code = 2): number {
  if (json) console.log(JSON.stringify({ error: message }));
  else console.error(`openark: ${message}`);
  return code;
}

export function wantsJson(args: string[]): boolean {
  return args.includes("--json");
}

export function gitOut(args: string[], cwd: string): string {
  try {
    const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
    return new TextDecoder().decode(r.stdout ?? new Uint8Array()).trim();
  } catch {
    return "";
  }
}

export function humanSize(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
}

/** Value after `name` in `args`; returns `dflt` when absent or empty. */
export function flag(args: string[], name: string): string | undefined;
export function flag(args: string[], name: string, dflt: string): string;
export function flag(args: string[], name: string, dflt?: string): string | undefined {
  const i = args.indexOf(name);
  const val = i >= 0 ? args[i + 1] : undefined;
  if (dflt === undefined) return val;
  return val ? val : dflt;
}

/** Value after `name` in `args`, ignoring a following `--...` flag token. */
export function flagValue(args: string[], name: string): string | undefined {
  const val = flag(args, name);
  return val && !val.startsWith("--") ? val : undefined;
}
