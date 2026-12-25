import { describe, expect, test } from "bun:test";
import { parseRepoMapPaths, suggestVerifyCommands } from "./web.ts";

describe("vps/web monorepo path matching", () => {

  test("parseRepoMapPaths + suggestVerifyCommands handles real repo-map output lines", () => {
    const realRepoMapOut = [
      "bun run check (in ark-render/crates/panel/web) - tsc --noEmit && bun scripts/check-ui.ts",
      "ark-render/crates/panel/web/src/views/PerformanceView.tsx  [used by App.tsx]",
      "ark-render/crates/arkswarm/ (7 matching files, e.g. Cargo.toml)",
      "ark-render/tools/vps/panel.ts - panel deploy helper  [used by ui.rs]",
      "ark-render/crates/ark-loader/src/verify.rs - Ed25519 signature verification  [used by lib.rs]",
    ].join("\n");

    const paths = parseRepoMapPaths(realRepoMapOut);
    expect(paths).toEqual([
      "ark-render/crates/panel/web/src/views/PerformanceView.tsx",
      "ark-render/crates/arkswarm/",
      "ark-render/tools/vps/panel.ts",
      "ark-render/crates/ark-loader/src/verify.rs",
    ]);

    const cmds = suggestVerifyCommands(paths, []);
    expect(cmds).toContain("bun tools/vps.ts test arkswarm");
    expect(cmds).toContain("bun tools/vps.ts check ark-loader");
    expect(cmds).toContain("bun tools/vps.ts test ark-loader");
    expect(cmds).toContain("bun tools/vps.ts web check");
    expect(cmds).toContain("bun test tools/vps.test.ts");
  });
});
