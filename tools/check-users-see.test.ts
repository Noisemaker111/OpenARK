import { describe, expect, test } from "bun:test";
import { checkCommits, parseCommitLog, readCommits } from "./check-users-see.ts";
import { splitAuditOutput } from "./ram-audit.ts";

const rec = (sha: string, msg: string, files: string[]) => `\x1e${sha}\x1f${msg}\n\x1f\n\n${files.join("\n")}\n`;

describe("users-see batched check", () => {
  test("parseCommitLog splits one git log stream into commits with message and files", () => {
    const out = rec("a".repeat(40), "subject\n\nbody", ["crates/panel/web/x.tsx", "tools/y.ts"]) + rec("b".repeat(40), "merge", []);
    const c = parseCommitLog(out);
    expect(c).toHaveLength(2);
    expect(c[0]).toEqual({ sha: "a".repeat(40), message: "subject\n\nbody", files: ["crates/panel/web/x.tsx", "tools/y.ts"] });
    expect(c[1].files).toEqual([]);
  });

  test("checkCommits refuses a UI commit without Users see, honors the line and a later cover line", () => {
    const ui = ["crates/panel/web/app.tsx"];
    const bare = { sha: "1234567890abcdef", message: "tweak", files: ui };
    expect(checkCommits([bare])).toHaveLength(1);
    expect(checkCommits([bare])[0]).toContain('REFUSED: commit 12345678 ("tweak")');
    expect(checkCommits([{ ...bare, message: "tweak\n\nUsers see: a bigger map button" }])).toEqual([]);
    const cover = { sha: "f".repeat(40), message: "docs\n\nUsers see (1234567): a bigger map button", files: ["docs/a.md"] };
    expect(checkCommits([cover, bare])).toEqual([]);
    expect(checkCommits([{ sha: "c".repeat(40), message: "tools only", files: ["tools/x.ts"] }])).toEqual([]);
  });

  test("readCommits reads HEAD with one git call and rejects a bad range", () => {
    const head = readCommits({ commit: "HEAD" });
    expect(head.ok).toBe(true);
    if (head.ok) expect(head.commits).toHaveLength(1);
    expect(readCommits({ range: "no-such-ref..HEAD" }).ok).toBe(false);
  });
});

describe("ram-audit one-round-trip output", () => {
  test("splitAuditOutput separates the report from the saved JSON", () => {
    expect(splitAuditOutput("report\n===RAM_AUDIT_JSON===\n{\"a\":1}\n")).toEqual({ report: "report\n", json: '{"a":1}\n' });
    expect(splitAuditOutput("report only\n")).toEqual({ report: "report only\n", json: null });
  });
});
