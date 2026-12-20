// `openark pdb`: verbs, the which-PDB header, the Linux reflection reader and prologue formatting.
import { describe, expect, test } from "bun:test";
import { elfFileOffset, emptySearchHint, LINUX_VERBS, linuxFields, PDB_USAGE, PDB_VERBS, pdbHeader, pdbscanArgs, portHeaderLines, type ReflectDump, rustBytes, topLinuxAddress } from "./openark-pdb.ts";

describe("openark pdb verbs", () => {
  test("every named verb has an example that calls it, and usage lists both targets' verbs", () => {
    for (const [v, m] of Object.entries(PDB_VERBS)) expect(m.example).toMatch(new RegExp(`^openark pdb (client|server|payload) ${v} `));
    for (const [v, m] of Object.entries(LINUX_VERBS)) expect(m.example.startsWith(`openark pdb server-linux ${v} `)).toBe(true);
    for (const v of ["xrefs", "callers", "calls", "vtable", "bytes", "prologue", "classes"]) expect(PDB_USAGE).toContain(`  ${v}`);
  });

  test("search --class narrows to that class's methods; xrefs/callers map to pdbscan commands", () => {
    expect(pdbscanArgs(["search", "Emote", "--class", "AShooterPlayerController"]).args).toEqual(["find", "AShooterPlayerController::", "--match", "Emote"]);
    expect(pdbscanArgs(["xrefs", "GIsServer", "--len", "8"]).args).toEqual(["xrefs", "GIsServer", "--len", "8"]);
    expect(pdbscanArgs(["vtable", "AActor", "--slot", "0x3d8"]).args).toEqual(["vtable", "AActor", "--slot", "0x3d8"]);
  });

  test("the header says which build answered; server is the Windows build", () => {
    expect(pdbHeader("server", "x/ShooterGameServer.pdb")).toContain("WINDOWS server build");
    expect(pdbHeader("server", "x")).toContain("openark pdb server-linux");
    expect(pdbHeader("server-linux", "/srv/ark/bin/pdbscan")).toContain("ELF addresses");
    expect(emptySearchHint("server", "RemoteViewing")).toContain("fields <Class> --match RemoteViewing");
  });
});

describe("openark pdb server-linux", () => {
  const dump: ReflectDump = {
    generated_at: 1_797_000_000,
    classes: [
      { name: "Actor", cpp_name: "AActor", kind: "class", super_name: null, size: 0x470, properties: [{ name: "Owner", prop_class: "ObjectProperty", offset: 0x90, elem_size: 8, array_dim: 1 }] },
      { name: "ShooterPlayerController", cpp_name: "AShooterPlayerController", kind: "class", super_name: "Actor", size: 0x1300, properties: [{ name: "RemoteViewingInventories", prop_class: "ArrayProperty", offset: 0xaa0, elem_size: 16, array_dim: 1, inner_type: "WeakObjectProperty" }] },
    ],
  };

  test("fields walks supers, sorts by offset and filters by --match", () => {
    const r = linuxFields(dump, "AShooterPlayerController");
    if ("error" in r) throw new Error(r.error);
    expect(r.header).toContain("AShooterPlayerController size=0x1300 : AActor");
    expect(r.lines[0]).toContain("+0x0090");
    expect(r.lines[1]).toContain("+0x0aa0");
    const m = linuxFields(dump, "shooterplayercontroller", "remoteviewing");
    expect("lines" in m && m.lines.length).toBe(1);
    expect(linuxFields(dump, "Shooter")).toEqual({ error: expect.stringContaining("did you mean: AShooterPlayerController") });
  });

  test("prologue: picks the box's #1 address, maps text and data to file offsets, prints a Rust const", () => {
    expect(topLinuxAddress("Win  025d0180 ...\n  #1  Linux 0x26fedb0 (size 0x24e0)  score=172.8")).toBe(0x26fedb0);
    expect(topLinuxAddress("Linux 0x2519450 (size 0x1a0)  AActor::SetOwner")).toBe(0x2519450);
    expect(elfFileOffset(0x2733500)).toBe(0x2333500);
    expect(elfFileOffset(0x5824c18)).toBe(0x5224c18);
    expect(rustBytes("X_PROLOGUE", " 55 48 89 e5\n 41 57\n")).toBe("pub const X_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];");
  });
});

test("pdb server src header carries portmap notes, Rust ports and checklist status", () => {
  const show = [
    "━━ UCharacterMovementComponent::GetLedgeMove ━━ server ShooterGameServer · build bd3c36349d65",
    "  FVector GetLedgeMove(UCharacterMovementComponent * this, ...)",
    "  addr 1424c7640 · 44 lines",
    "  history: 3 raw lookups and 1 dossier views by 1 other agent(s)",
    "── Rust ports (1) ──",
    "  games/evolved/ark-movement/src/modes.rs:76  CharacterMovement::get_ledge_move",
    "── notes (1) ──",
    "  2026-12-20 · t:x · Checked line by line against stock by reviewer.",
    "── linux address ──",
    "L\tUCharacterMovementComponent::GetLedgeMove\t0x25802d0",
  ].join("\n");
  const lines = portHeaderLines(show, "checked line by line by reviewer 2026-12-20");
  expect(lines[0]).toBe("// portmap UCharacterMovementComponent::GetLedgeMove | 3 raw lookups and 1 dossier views by 1 other agent(s)");
  expect(lines).toContain("// Rust ports: games/evolved/ark-movement/src/modes.rs:76  CharacterMovement::get_ledge_move");
  expect(lines).toContain("//   2026-12-20 · t:x · Checked line by line against stock by reviewer.");
  expect(lines).toContain("// movement checklist: checked line by line by reviewer 2026-12-20");
  expect(lines.at(-1)).toBe('// Learned something non-obvious about it? portmap note UCharacterMovementComponent::GetLedgeMove "<finding>"');
  expect(lines.every((l) => l.startsWith("//"))).toBe(true);
  expect(portHeaderLines("── notes: none yet ──\n")).toEqual([]);
});
