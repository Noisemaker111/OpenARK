// Switch one isolated testmap's fast UDP mode on hot-swap, and inspect its game socket and ring FDs.
import { createHash } from "node:crypto";
import { readFileSync, readdirSync, readlinkSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const TESTMAPS = "/srv/ark/testmaps";
const MODES = ["off", "mmsg", "uring-gso"] as const;

interface Receipt {
  pid: number;
  gen: number;
  sha256: string;
  ok: boolean;
  hot_swapped: boolean;
  swap_ms: number;
}

function run(argv: string[]): string {
  const child = Bun.spawnSync(argv);
  if (child.exitCode !== 0) {
    throw new Error(`${argv[0]} failed: ${child.stderr.toString().trim() || child.stdout.toString().trim()}`);
  }
  return child.stdout.toString().trim();
}

function snapshot(pid: number, port: number) {
  const proc = `/proc/${pid}`;
  const socketFds = new Set<string>();
  const ioUringFds: number[] = [];
  for (const fd of readdirSync(`${proc}/fd`)) {
    try {
      const target = readlinkSync(`${proc}/fd/${fd}`);
      if (target.startsWith("socket:[")) socketFds.add(target);
      if (target === "anon_inode:[io_uring]") ioUringFds.push(Number(fd));
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
  }
  // /proc/<pid>/net/udp lists the namespace, so require the matching inode in this process's FDs.
  const portHex = port.toString(16).toUpperCase().padStart(4, "0");
  const socket = readFileSync(`${proc}/net/udp`, "utf8").split("\n").slice(1)
    .map(line => line.trim().split(/\s+/))
    .find(fields => fields[1]?.endsWith(`:${portHex}`) && socketFds.has(`socket:[${fields[9]}]`));
  if (!socket) throw new Error(`No IPv4 game socket for PID ${pid} on UDP ${port}`);
  ioUringFds.sort((a, b) => a - b);
  return { pid, port, socket_inode: socket[9], socket_drops: Number(socket.at(-1)), io_uring_fds: ioUringFds };
}

function replace(path: string, contents: string | Buffer) {
  const next = `${path}.proof-${process.pid}`;
  writeFileSync(next, contents, { flag: "wx" });
  renameSync(next, path);
}

function main(args: string[]) {
  const [name, mode = "--inspect", artifact] = args;
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,31}$/.test(name ?? "")
      || (mode !== "--inspect" && (!MODES.some(allowed => allowed === mode) || !artifact))
      || (mode === "--inspect" && artifact) || args.length > 3) {
    throw new Error("Usage: bun tools/vps.ts testmap-udp <alias> [--inspect | <off|mmsg|uring-gso> <VPS-libarkfix.so>]");
  }
  const tm: { unit: string; state_dir: string; game_port: number } = JSON.parse(
    run(["/srv/ark/bin/ark", "testmap", "status", name, "--json"]),
  );
  const dir = join(TESTMAPS, name);
  const state = join(dir, "state");
  if (tm.unit !== `ark-test-${name}.service` || tm.state_dir !== state || realpathSync(state) !== state) {
    throw new Error(`Refusing unexpected testmap paths or systemd unit for ${name}`);
  }
  const pid = Number(run(["systemctl", "--user", "show", tm.unit, "-p", "MainPID", "--value"]));
  const receiptPath = join(state, "arkfix-loaded.json");
  const readReceipt = (): Receipt => JSON.parse(readFileSync(receiptPath, "utf8"));
  const previous = readReceipt();
  if (pid <= 1 || pid !== previous.pid || !previous.ok) throw new Error("No matching running arkfix receipt");
  const before = snapshot(pid, tm.game_port);
  if (mode === "--inspect") {
    console.log(JSON.stringify({ ...before, receipt: previous }));
    return;
  }

  // The host ignores a same-SHA install. An ELF trailer changes the hash while leaving its loadable
  // segments identical, so each mode uses the same code and takes the real deactivate/activate path.
  const bytes = Buffer.concat([
    readFileSync(artifact),
    Buffer.from(`\narkfix-testmap:${name}:${mode}:pid${pid}:gen${previous.gen + 1}\n`),
  ]);
  const sha = createHash("sha256").update(bytes).digest("hex");
  replace(join(state, "fast-udp.mode"), mode + "\n");
  replace(join(dir, "libarkfix.so"), bytes);
  console.error(`[${name}] waiting for ${mode} activation in PID ${pid}, generation ${previous.gen + 1}`);
  // The receipt is replaced by rename. Watch the journal event, then verify the exact receipt.
  run(["watch-run", "run", "--stall", "12s", "--until", `hot-swapped .*sha256 ${sha.slice(0, 12)}`,
    "--fail-on", "hot-swap FAILED", "--", "journalctl", "--user", "-u", tm.unit,
    "--follow", "-n", "40", "--no-pager", "-o", "cat"]);
  const receipt = readReceipt();
  if (!receipt.ok || !receipt.hot_swapped || receipt.sha256 !== sha || receipt.pid !== pid
      || receipt.gen !== previous.gen + 1) throw new Error("arkfix receipt does not match the activation");
  const after = snapshot(pid, tm.game_port);
  if (before.socket_inode !== after.socket_inode) throw new Error("Hot-swap replaced the game socket");
  console.log(JSON.stringify({ mode, before, after, receipt }));
}

if (import.meta.main) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`[testmap-udp] ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}
