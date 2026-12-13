// Offline tests for `tools/symbols.ts`: runtime-built (`format!`) symbol names fail, marked lines pass.
import { describe, expect, test } from "bun:test";
import { payloadFiles, templateNames } from "./symbols.ts";

describe("symbol name scan", () => {
  test("the payload source names no symbol through a format! template", () => {
    expect(templateNames(payloadFiles())).toEqual([]);
  });

  test("flags the old runtime-built hotbar and click names, not marked lines or plain names", () => {
    const text = [
      'format!("??$OnUseItemSlot@$0{n}@@AShooterPlayerController@@QEAAXXZ")',
      'p.click.starts_with(&format!("?ClickedButton@U{}@@", p.native))',
      'format!("??$OnUseItemSlot@$0{n}@@AShooterPlayerController@@QEAAXXZ") // not-a-symbol',
      'const SYM_HIDE: &str = "?HideChatBox@AShooterHUD@@QEAAXXZ";',
      'format!("{}: {}", a, b)',
    ].join("\n");
    expect(templateNames([{ path: "src/a.rs", text }])).toEqual([
      "src/a.rs:1 ??$OnUseItemSlot@$0{n}@@AShooterPlayerController@@QEAAXXZ",
      "src/a.rs:2 ?ClickedButton@U{}@@",
    ]);
  });
});
