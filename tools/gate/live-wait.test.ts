import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gitIn, verdictFor } from "../land-queue.ts";
import { clientFilesOf, hold, readWaiting, splitForLive, waiter } from "./live-wait.ts";
import { clientKey, findProof, proofFile } from "./real-use.ts";

function repo() {
  const dir = mkdtempSync(join(tmpdir(), "live-wait-"));
  const git = gitIn(dir);
  const put = (rel: string, text: string) => {
    mkdirSync(join(dir, rel, ".."), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  // The waiter queues through <root>/tools/land.ts: a stub that records what it was given.
  put("tools/land.ts", `require("node:fs").writeFileSync(${JSON.stringify(join(dir, "queued.txt"))}, process.argv.slice(2).join(" "));`);
  git(["init", "-q", "-b", "main"]);
  git(["config", "user.name", "t"]);
  git(["config", "user.email", "t@t"]);
  put("ark-render/crates/livemods/src/a.rs", "1");
  put("helpers/x/src/lib.rs", "1");
  git(["add", "-A"]);
  git(["commit", "-q", "-m", "base"]);
  const branch = (name: string, rel: string) => {
    git(["checkout", "-q", "-b", name, "main"]);
    put(rel, name);
    git(["add", "-A"]);
    git(["commit", "-q", "-m", name]);
    const sha = git(["rev-parse", "HEAD"]).out;
    git(["checkout", "-q", "main"]);
    return sha;
  };
  return { dir, git, branch, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

describe("client commits wait for a live game", () => {
  test("a batch splits: server/tooling SHAs land now, client-payload SHAs wait with their files", () => {
    const r = repo();
    try {
      const server = r.branch("server", "ark-render/crates/livemods/src/a.rs");
      const client = r.branch("client", "helpers/x/src/lib.rs");
      const base = r.git(["rev-parse", "main"]).out;
      const split = splitForLive([{ sha: server, at: "t" }, { sha: client, at: "t" }], (sha) => clientFilesOf(r.git, base, sha));
      expect(split.now.map((e) => e.sha)).toEqual([server]);
      expect(split.wait).toEqual([{ entry: { sha: client, at: "t" }, files: ["helpers/x/src/lib.rs"] }]);
      const state = join(r.dir, "state");
      hold(state, split.wait, "2026-12-21T06:00:00Z");
      hold(state, split.wait, "2026-12-21T07:00:00Z"); // held twice: one entry, first hold time kept
      expect(readWaiting(state)).toEqual([{ sha: client, at: "t", files: ["helpers/x/src/lib.rs"], heldAt: "2026-12-21T06:00:00Z" }]);
    } finally {
      r.cleanup();
    }
  }, 60_000);

  test("land --wait reads a held SHA as waiting (done for the worker), not as failed", () => {
    const line = JSON.stringify({ run: "r", event: "result", at: "2026-12-21T06:00:01Z", ok: true, batch: { landed: ["a"], waiting: ["b"] } });
    expect(verdictFor([line], "b", "2026-12-21T06:00:00Z")?.kind).toBe("waiting");
    expect(verdictFor([line], "a", "2026-12-21T06:00:00Z")?.kind).toBe("landed");
  });

  test("the waiter: once the game is up it swaps the stacked client code live, then clears the wait for land", async () => {
    const r = repo();
    const old = { p: process.env.OPENARK_PRESENCE_CMD, d: process.env.OPENARK_DEV_CMD };
    try {
      const client = r.branch("client", "helpers/x/src/lib.rs");
      r.git(["update-ref", "refs/remotes/origin/main", "main"]); // the waiter stacks on origin/main
      const state = join(r.dir, "target");
      hold(state, [{ entry: { sha: client, at: "t" }, files: ["helpers/x/src/lib.rs"] }]);
      // Stubs: presence says the game is up at once; "dev" writes the live-swap record for the code it was run in.
      const dev = join(r.dir, "dev.ts");
      writeFileSync(dev, `import { clientKey, proofFile, writeProof } from ${JSON.stringify(join(import.meta.dir, "real-use.ts"))};\n` +
        `writeProof(proofFile(${JSON.stringify(r.dir)}), { key: clientKey(process.cwd()), at: "now", head: "x", version: "v999", target: "Tiny", reason: "test" });\n`);
      process.env.OPENARK_PRESENCE_CMD = `${process.execPath} -e 0`;
      process.env.OPENARK_DEV_CMD = `${process.execPath} ${dev}`;
      const code = await waiter(r.dir, state);
      expect(code).toBe(0);
      expect(readWaiting(state)).toEqual([]);
      expect(require("node:fs").readFileSync(join(r.dir, "queued.txt"), "utf8")).toBe(`--queue ${client}`);
      // The record matches the client code main gets once the SHA lands (keyed to client files only).
      r.git(["merge", "--ff-only", "-q", client]);
      expect(findProof(proofFile(r.dir), clientKey(r.dir))).not.toBeNull();
    } finally {
      process.env.OPENARK_PRESENCE_CMD = old.p;
      process.env.OPENARK_DEV_CMD = old.d;
      if (old.p === undefined) delete process.env.OPENARK_PRESENCE_CMD;
      if (old.d === undefined) delete process.env.OPENARK_DEV_CMD;
      r.cleanup();
    }
  }, 60_000);

  test("a swap that does not go live keeps the commits waiting, with the reason", async () => {
    const r = repo();
    try {
      const client = r.branch("client", "helpers/x/src/lib.rs");
      r.git(["update-ref", "refs/remotes/origin/main", "main"]);
      const state = join(r.dir, "target");
      hold(state, [{ entry: { sha: client, at: "t" }, files: ["helpers/x/src/lib.rs"] }]);
      process.env.OPENARK_PRESENCE_CMD = `${process.execPath} -e 0`;
      process.env.OPENARK_DEV_CMD = `${process.execPath} -e process.exit(3)`;
      expect(await waiter(r.dir, state)).toBe(1);
      const w = readWaiting(state);
      expect(w.map((x) => x.sha)).toEqual([client]);
      expect(w[0]!.lastTry).toContain("did not go live");
    } finally {
      delete process.env.OPENARK_PRESENCE_CMD;
      delete process.env.OPENARK_DEV_CMD;
      r.cleanup();
    }
  }, 60_000);
});
