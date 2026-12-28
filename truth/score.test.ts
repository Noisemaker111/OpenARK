import { expect, test } from "bun:test";
import { scenesOf } from "./score.ts";

const features = ["answers ServerCraftItem (station)", "answers ServerStartFire (crossbow)", "answers ServerStartFire (boss)", "answers ServerStartFire (walk)"];
const scenes = ["boss", "crafting", "crossbow", "station", "tame", "walk"];
const picks = (diff: string) => scenesOf(diff, features, scenes);

test("a change is played in the scenes its functions and changed lines name", () => {
  expect(picks("@@ -4 +4 @@ fn ArkServer.step_craft_queue(\n+    let n = 1")).toEqual(["crafting"]);
  expect(picks("@@ -4 +4 @@ fn f(\n-    if tamed { x }\n+    if taming { y }")).toEqual(["tame"]);
  expect(picks('@@ -4 +4 @@ fn f(\n+    "ServerCraftItem" => g()')).toEqual(["crafting", "station"]);
});

test("a request many scenes send, or no name at all, is played in the plain walk", () => {
  expect(picks('@@ -4 +4 @@ fn f(\n+    "ServerStartFire" => g()')).toEqual(["walk"]);
});
