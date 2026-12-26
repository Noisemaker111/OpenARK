import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { TYPE_LAYOUT_DONE, TYPE_LAYOUT_REQ, TYPE_LAYOUT_TXT } from "./map.ts";

const ROOT = resolve(import.meta.dir, "..");

describe("openark map", () => {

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
