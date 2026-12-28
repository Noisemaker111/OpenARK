import { expect, test } from "bun:test";
import { screenFeatures, type Element } from "./screens.ts";

const stock: Record<string, Element[]> = {
  "ShooterGame/Content/UI/Hud.uasset": [
    { name: "Root", kind: "CanvasPanel", parent: "", values: {} },
    { name: "Health", kind: "TextBlock", parent: "Root", values: { Text: "HEALTH", "Font.Size": 18, "Slot.LayoutData.Offsets.Left": 36.16, "ColorAndOpacity.SpecifiedColor.R": 1 } },
    { name: "Icon", kind: "Image", parent: "Root", values: { "Brush.ResourceObject": "/Game/UI/Heart.Heart", "Slot.LayoutData.Offsets.Left": 4 } },
  ],
};
const copy = () => structuredClone(stock) as Record<string, any[]>;
const missed = (said: Record<string, Element[]>) => screenFeatures(said, stock).filter((f) => !f.pass).map((f) => f.id);

test("a client that says nothing matches no screen and no value", () => {
  expect(missed({}).length).toBe(screenFeatures({}, stock).length);
});

test("ARK's own elements and values match, whatever the case of a file's name", () => {
  const said = copy();
  Object.values(said)[0]![2].values["Brush.ResourceObject"] = "/game/ui/heart.heart";
  expect(missed(said)).toEqual([]);
});

test("one wrong value is its own miss, and a missing or moved element is the screen's", () => {
  const wrong = copy();
  Object.values(wrong)[0]![2].values["Slot.LayoutData.Offsets.Left"] = 5;
  expect(missed(wrong)).toEqual(["elements.placed.LayoutData.Offsets"]);
  const moved = copy();
  Object.values(moved)[0]!.reverse();
  expect(missed(moved)).toEqual(["screens.Hud"]);
  const extra = copy();
  Object.values(extra)[0]!.push({ name: "Ours", kind: "Image", parent: "Root", values: {} });
  expect(missed(extra)).toEqual(["screens.Hud"]);
});
