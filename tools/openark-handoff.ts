// openark-handoff.ts — Pull a track's current scope and the worktree's latest handoff into one brief.
import { randomUUID } from "node:crypto";
import { mkdir, rename, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { parseArgs } from "node:util";

export const handoffUsage = "openark handoff <phase> <track> [--save <notes.md>] [--dry-run] [--json]";

type Checkpoint = { head: string; scope: string; notes: string };

export async function cmdHandoff(args: string[], boardPath: string): Promise<number> {
  let json = args.includes("--json");
  const fail = (error: string, code: number) => {
    if (json) console.log(JSON.stringify({ error }));
    else console.error(`openark handoff: ${error}`);
    return code;
  };

  let phase: string | undefined;
  let track: string | undefined;
  let save: string | undefined;
  let dryRun = false;
  try {
    const parsed = parseArgs({
      args, allowPositionals: true,
      options: {
        save: { type: "string" },
        json: { type: "boolean" },
        "dry-run": { type: "boolean" },
        help: { type: "boolean", short: "h" },
      },
    });
    json = parsed.values.json ?? false;
    if (parsed.values.help) {
      console.log(handoffUsage);
      return 0;
    }
    [phase, track] = parsed.positionals;
    if (parsed.positionals.length !== 2 || !phase?.match(/^[1-9]\d*$/) || !track?.match(/^[1-9]\d*$/)) {
      return fail(handoffUsage, 2);
    }
    save = parsed.values.save;
    dryRun = parsed.values["dry-run"] ?? false;
  } catch (error) {
    return fail((error as Error).message, 2);
  }

  const id = `Phase ${phase} · Track ${track}`;
  try {
    const board = (await Bun.file(boardPath).text()).split(/\r?\n/);
    const start = board.indexOf("## Master Phase & Track Board");
    if (start === -1) return fail(`Master Phase & Track Board missing in ${boardPath}`, 1);
    const end = board.findIndex((line, index) => index > start && line.startsWith("## "));
    const section = board.slice(start, end === -1 ? undefined : end);
    const row = section.findIndex((line) => line.startsWith(`- [ ] **${id} — `) ||
      line.startsWith(`- [x] **${id} — `));
    if (row === -1) return fail(`unknown ${id} in ${boardPath}`, 2);

    const scope = section[row]!;
    const complete = scope.startsWith("- [x]");
    if (complete && save !== undefined) return fail(`${id} is already complete in ${boardPath}`, 2);

    const git = Bun.spawnSync(["git", "rev-parse", "--show-toplevel", "--absolute-git-dir", "HEAD"]);
    if (git.exitCode !== 0) return fail("run inside the Git worktree whose handoff you want", 2);
    const [root, gitDir, head] = git.stdout.toString().trimEnd().split(/\r?\n/);
    if (!root || !gitDir || !head) return fail("could not read Git worktree and HEAD", 1);

    const checkpointPath = path.join(gitDir, "openark", `phase-${phase}-track-${track}.json`);
    const file = Bun.file(checkpointPath);
    let checkpoint: Checkpoint | null = null;
    if (save !== undefined) {
      const notes = (await Bun.file(save).text()).trim();
      if (!notes) return fail("checkpoint is empty", 2);
      checkpoint = { head, scope, notes };
      if (!dryRun) {
        await mkdir(path.dirname(checkpointPath), { recursive: true });
        const temp = `${checkpointPath}.${randomUUID()}.tmp`;
        try {
          await writeFile(temp, JSON.stringify(checkpoint) + "\n", { flag: "wx" });
          await rename(temp, checkpointPath);
        } finally {
          await rm(temp, { force: true });
        }
      }
    } else if (await file.exists()) {
      checkpoint = await file.json() as Checkpoint;
    }

    const boardLine = start + row + 1;
    const phaseHeading = section.slice(0, row).findLast((line) => line.startsWith("### "));
    const boundary = section.find((line) => line.startsWith("Every task must map "));
    const source = `${boardPath}:${boardLine}`;
    const current = checkpoint ? checkpoint.head === head && checkpoint.scope === scope && !complete : null;
    const action = save === undefined ? "read" : dryRun ? "preview" : "saved";
    if (json) {
      console.log(JSON.stringify({ id, scope, phaseHeading, boundary, source, root, head, complete, action, current, checkpoint }, null, 1));
      return 0;
    }
    console.log([phaseHeading, scope, boundary, `Board: ${source}`, `Worktree: ${root} @ ${head}`, ""]
      .filter((line) => line !== undefined).join("\n"));
    if (!checkpoint) {
      console.log("No saved handoff in this worktree.");
      return 0;
    }
    const label = action === "saved" ? "Saved checkpoint" : action === "preview" ? "Checkpoint preview" : "Saved handoff";
    console.log(`## ${label} (HEAD when saved: ${checkpoint.head})`);
    if (!current) console.log("Track or HEAD changed since save. Check the cited evidence against the current checkout.");
    console.log(checkpoint.notes);
    return 0;
  } catch (error) {
    return fail((error as Error).message, 1);
  }
}
