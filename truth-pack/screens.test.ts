import { expect, test } from "bun:test";
import { placeFeatures, screenFeatures, type Element, type Places } from "./screens.ts";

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

const HUD = "ShooterGame/Content/UI/Hud.uasset";
const held: Record<string, Element[]> = { [HUD]: [["Root", "CanvasPanel", ""], ["Row", "HorizontalBox", "Root"], ["Health", "TextBlock", "Row"], ["Hidden", "TextBlock", "Row"], ["Folded", "VerticalBox", "Root"], ["Line", "TextBlock", "Folded"]].map(([name, kind, parent]) => ({ name: name!, kind: kind!, parent: parent!, values: {} })) };
const places: Record<string, Places> = { [HUD]: { Root: [0, 0, 1920, 1080], Row: [100, 50, 300, 20], Health: [110, 50, 100, 20], Hidden: null, Folded: null, Line: null } };
const misplaced = (ours: Places) => placeFeatures({ [HUD]: ours }, places, held).filter((f) => !f.pass).map((f) => f.id);

test("a client that says no place matches none, and a panel ARK leaves out is not asked about", () => {
  expect(placeFeatures({}, places, held).map((f) => [f.id, f.pass])).toEqual([["placed.Hud.the glass", false], ["placed.Hud.CanvasPanel", false], ["placed.Hud.HorizontalBox", false]]);
});

test("ARK's own places match, and a panel in the wrong place is one miss with all it holds moved along", () => {
  expect(misplaced(places[HUD]!)).toEqual([]);
  expect(misplaced({ ...places[HUD]!, Row: [130, 50, 300, 20], Health: [140, 50, 100, 20] })).toEqual(["placed.Hud.CanvasPanel"]);
});

test("the wrong size, the wrong place in its row, and showing what ARK leaves out are the row's miss", () => {
  for (const wrong of [{ Health: [110, 50, 101, 20] }, { Health: [111, 50, 100, 20] }, { Health: [Number.NaN, 50, 100, 20] }, { Hidden: [210, 50, 100, 20] }]) expect(misplaced({ ...places[HUD]!, ...wrong })).toEqual(["placed.Hud.HorizontalBox"]);
});
