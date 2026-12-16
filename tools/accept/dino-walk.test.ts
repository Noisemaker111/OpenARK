import { expect, test } from "bun:test";
import { parseWalk } from "./dino-walk.ts";

test("parseWalk reads the payload's walk-test lines", () => {
  const s = parseWalk([
    "[1.0] dino_collision: walk_test START near_dinos=8 (tamed=8 wild=0 weapon_proj_block_ok=8/8 core_block=8/8 tail_ignore=5/8) centroid=(1,2,3) player=(4,5,6)",
    "[13.0] dino_collision: walk_test tamed_min_center_cm Rex_Character_BP_C:312 Sauropod_Character_BP_C:455",
    "[13.0] dino_collision: walk_test DONE secs=12.0 walked_cm=2100 crossings=0 backward_snaps=3 client_adjust_count=0 big_ge3cm=0 total_disp_cm=0.0 max_disp_cm=0.0",
  ]);
  expect((s.start as Record<string, string>).core_block).toBe("8/8");
  expect((s.done as Record<string, string>).crossings).toBe("0");
  expect(s.tamed_min_center_cm).toEqual({ "0:Rex": 312, "1:Sauropod": 455 });
});
