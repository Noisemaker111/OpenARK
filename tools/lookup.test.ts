import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { formatLookup, lookupEngine, parseDecompileIndexLines, parseSymbolLines, parseTypesLines, parseVtableLines } from "./lookup.ts";

describe("openark lookup instant engine fact index", () => {
  test("parsers extract struct sizes, field offsets, bitfields, symbols, vtables, and decompile metadata", () => {
    const parsed = parseTypesLines([
      "S\tAShooterWeapon\t0xd90\tAActor@0x0",
      "F\tAShooterWeapon\tEquipTime\t0x478\t-",
      "F\tAShooterWeapon\tbUseDinoRangeForTooltip\t0x534\t0",
    ]);
    expect(parsed.structMeta.get("AShooterWeapon")).toEqual({ size: "0xd90", base: "AActor@0x0" });
    expect(parsed.fields).toHaveLength(2);
    expect(parseSymbolLines(["R\tAShooterWeapon::OnEquip\t0x1234"])).toEqual([{ name: "AShooterWeapon::OnEquip", rva: "0x1234" }]);
    expect(parseVtableLines(["V\tAShooterWeapon\tOnEquip\t42"]).get("AShooterWeapon::OnEquip")).toBe("42");
    expect(parseDecompileIndexLines(["AShooterWeapon::OnEquip\t140001234\tsrc/a/AShooterWeapon.c\t10\t45\tvoid OnEquip(void * this)"]).get("AShooterWeapon::OnEquip")?.lines).toBe(45);
  });

  test("unifies client + server offsets, methods, vtable slot, linux.rs address, and --src pseudo-C in one call", () => {
    const engine = mkdtempSync(path.join(tmpdir(), "oak-lookup-"));
    mkdirSync(path.join(engine, "map", "client", "index"), { recursive: true });
    mkdirSync(path.join(engine, "map", "server", "index"), { recursive: true });
    mkdirSync(path.join(engine, "map", "server", "src"), { recursive: true });
    mkdirSync(path.join(engine, "decompile", "server", "src"), { recursive: true });

    writeFileSync(
      path.join(engine, "map", "client", "index", "types.tsv"),
      "S\tAShooterWeapon\t0xd98\tAActor@0x0\nF\tAShooterWeapon\tEquipTime\t0x47c\t-\n",
    );
    writeFileSync(
      path.join(engine, "map", "server", "index", "types.tsv"),
      "S\tAShooterWeapon\t0xd90\tAActor@0x0\nF\tAShooterWeapon\tEquipTime\t0x478\t-\n",
    );
    writeFileSync(path.join(engine, "map", "client", "index", "symbols.tsv"), "R\tAShooterWeapon::OnEquip\t0x1111\n");
    writeFileSync(path.join(engine, "map", "server", "index", "symbols.tsv"), "R\tAShooterWeapon::OnEquip\t0x2222\n");
    writeFileSync(path.join(engine, "map", "server", "index", "vtables.tsv"), "V\tAShooterWeapon\tOnEquip\t17\n");
    writeFileSync(path.join(engine, "map", "server", "src", "linux.rs"), "pub const AShooterWeapon_OnEquip: usize = 0x9999;\n");
    writeFileSync(
      path.join(engine, "decompile", "server", "index.tsv"),
      "AShooterWeapon::OnEquip\t140002222\tsrc/AShooterWeapon.c\t1\t3\tvoid OnEquip(void * this)\n",
    );
    writeFileSync(
      path.join(engine, "decompile", "server", "src", "AShooterWeapon.c"),
      "void OnEquip(void * this) {\n  return;\n}\n",
    );

    const cls = lookupEngine("AShooterWeapon", { match: "Equip", engine });
    expect(cls.kind).toBe("class");
    expect(cls.classInfo).toEqual({ name: "AShooterWeapon", winClientSize: "0xd98", winServerSize: "0xd90", base: "AActor@0x0" });
    expect(cls.fields[0]).toMatchObject({ field: "EquipTime", winClient: "0x47c", winServer: "0x478" });
    expect(cls.methods[0]).toMatchObject({ name: "AShooterWeapon::OnEquip", winClient: "0x1111", winServer: "0x2222", vtableSlot: "17", decompileLines: 3 });

    const meth = lookupEngine("AShooterWeapon::OnEquip", { includeSrc: true, engine });
    expect(meth.kind).toBe("method");
    expect(meth.linuxSymbols).toEqual([{ name: "AShooterWeapon_OnEquip", addr: "0x9999" }]);
    expect(meth.sourceSnippet).toEqual(["void OnEquip(void * this) {", "  return;", "}"]);
    expect(formatLookup(meth)).toContain("void OnEquip(void * this)");
  });

  test("resolves Class::Field across inheritance chains in one call", () => {
    const engine = mkdtempSync(path.join(tmpdir(), "oak-lookup-inh-"));
    mkdirSync(path.join(engine, "map", "client", "index"), { recursive: true });
    mkdirSync(path.join(engine, "map", "server", "index"), { recursive: true });
    const types = [
      "S\tAShooterPlayerController\t0x1000\tABasePlayerController@0x0",
      "S\tABasePlayerController\t0x900\tAPlayerController@0x0",
      "S\tAPlayerController\t0x700\tAController@0x0",
      "F\tAPlayerController\tPlayerInput\t0x560\t-",
    ].join("\n") + "\n";
    writeFileSync(path.join(engine, "map", "client", "index", "types.tsv"), types);
    writeFileSync(path.join(engine, "map", "server", "index", "types.tsv"), types);

    const direct = lookupEngine("AShooterPlayerController::PlayerInput", { engine });
    expect(direct.fields).toHaveLength(1);
    expect(direct.fields[0]).toMatchObject({ className: "APlayerController", field: "PlayerInput", winClient: "0x560", winServer: "0x560" });

    const viaMatch = lookupEngine("AShooterPlayerController", { match: "PlayerInput", engine });
    expect(viaMatch.fields).toHaveLength(1);
    expect(viaMatch.fields[0]).toMatchObject({ className: "APlayerController", field: "PlayerInput", winClient: "0x560" });
  });
});
