import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { engineRepo, LINUX_LAYOUT, mapArgs, SERVER_FILES, TYPE_LAYOUT_DONE, TYPE_LAYOUT_REQ, TYPE_LAYOUT_TXT } from "./map.ts";

const ROOT = resolve(import.meta.dir, "..");

describe("openark map", () => {
  test("the engine repo sits next to the main checkout unless OPENARK_ENGINE says otherwise", () => {
    expect(engineRepo({}, "C:/Users/x/Projects/OpenARK")).toBe(join("C:/Users/x/Projects", "openark-engine")); // public-leak: ok
    expect(engineRepo({ OPENARK_ENGINE: "D:/engine" }, "C:/x/OpenARK")).toBe("D:/engine");
  });

  test("the server map takes the Windows PDB for types and symxfer's map for Linux addresses", () => {
    const a = mapArgs("server", "A", "E");
    expect(a[0]).toBe(join("A", "ShooterGame", "Binaries", "Win64", "ShooterGameServer.pdb"));
    expect(a.slice(1, 6)).toEqual(["map", "--out", join("E", "map", "server"), "--crate", "ase-map-server"]);
    expect(a.at(-1)).toBe(join("A", "ShooterGame", "Binaries", "Linux", "ShooterGameServer.map"));
    expect(mapArgs("client", "A", "E")).not.toContain("--linux-map");
    // With the server's kept layouts, its Linux offsets come from them.
    expect(mapArgs("server", "A", "E", true).slice(-2)).toEqual(["--linux-layout", join("A", LINUX_LAYOUT)]);
    expect(mapArgs("client", "A", "E", true)).not.toContain("--linux-layout");
    // The server PDB lands where `openark pdb server` looks for it locally (tools/openark-pdb.ts localPdb).
    expect(SERVER_FILES.map((f) => f.local)).toContain("ShooterGame/Binaries/Win64/ShooterGameServer.pdb");
  });

  test("the type layout request, file and log line match the contract arkfix answers", () => {
    const contract = readFileSync(join(ROOT, "helpers/ark-contracts/src/type_layout.rs"), "utf8");
    expect(contract).toContain(`pub const TYPE_LAYOUT_REQ: &str = "${TYPE_LAYOUT_REQ}";`);
    expect(contract).toContain(`pub const TYPE_LAYOUT_TXT: &str = "${TYPE_LAYOUT_TXT}";`);
    expect(contract).toContain(`pub const TYPE_LAYOUT_DONE: &str = "${TYPE_LAYOUT_DONE}";`);
    const netrec = readFileSync(join(ROOT, "ark-render/crates/arkfix/src/netrec.rs"), "utf8");
    expect(netrec).toContain("take(&dir, TYPE_LAYOUT_REQ)");
    expect(netrec).toContain("ark_server_abi::typelayout::dump_server()");
  });
});
