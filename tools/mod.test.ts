import { describe, expect, test } from "bun:test";
import { catalogTexturePaths, parseModArgs, parsePreviewLines, textureFiles } from "./mod.ts";

describe("openark mod", () => {
  test("reads every preview line, including the one libtest glues to its test name", () => {
    const out = [
      "running 1 test",
      "test preview::scenes::tests::render_scenes ... PREVIEW wheel-commands C:\\a b\\wheel-commands.png ms=210 textures=46/60 text=system-ttf",
      "PREVIEW widgets C:\\a b\\widgets.png ms=90 textures=46/60 text=none\r",
      "ok",
    ].join("\n");
    expect(parsePreviewLines(out)).toEqual([
      { scene: "wheel-commands", png: "C:\\a b\\wheel-commands.png", ms: 210, textures: "46/60", text: "system-ttf" },
      { scene: "widgets", png: "C:\\a b\\widgets.png", ms: 90, textures: "46/60", text: "none" },
    ]);
  });

  test("parses the scene filter apart from flag values", () => {
    expect(parseModArgs(["ui", "--out", "shots", "wheel", "--backdrop", "bg.png"])).toMatchObject({ sub: "ui", filter: "wheel", out: "shots", backdrop: "bg.png", crate: "ark-ui" });
    expect(parseModArgs(["check", "summon", "--crate", "livemods"])).toMatchObject({ sub: "check", filter: "summon", crate: "livemods", api: false });
    expect(parseModArgs(["check", "--api"])).toMatchObject({ sub: "check", filter: "", api: true });
    expect(parseModArgs([]).sub).toBe("help");
    expect(() => parseModArgs(["check", "--crate", "payload"])).toThrow();
  });

  test("maps catalog texture paths to their uasset and preview PNG names", () => {
    const src = `Self::A => "/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal",\n Self::B => "/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal", "not/a/path"`;
    expect(catalogTexturePaths(src)).toEqual(["/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal"]);
    expect(textureFiles("/Game/PrimalEarth/UI/Inventory/Textures/FullBgAnim/Big_Background.Big_Background")).toEqual({
      rel: "PrimalEarth/UI/Inventory/Textures/FullBgAnim/Big_Background.uasset",
      png: "Big_Background.png",
    });
  });
});
