import { expect, test } from "bun:test";
import { activeCode, badOutcome, swapBytes } from "./swap-soak.ts";

test("the active code follows boot and every hot swap the loader logs", () => {
  const log = [
    "[+ 2251ms] loader: payload v1014 active (sha256 a61b2e826b0f, 101 hooks, tag=standard)",
    "[+ 9000ms] loader: hot-swapped payload v1014 -> v1015 (sha256 0123456789ab, 101 hooks, tag=standard) in 41.0 ms",
  ].join("\n");
  expect(activeCode(log)).toBe(1015);
  expect(activeCode("no loader lines")).toBeNull();
});

test("consecutive swaps never carry the same bytes", () => {
  const dll = Buffer.from("MZ payload");
  expect(swapBytes(dll, 0).equals(swapBytes(dll, 1))).toBe(false);
  expect(swapBytes(dll, 1).subarray(0, dll.length).equals(dll)).toBe(true);
  expect(swapBytes(dll, 2).equals(dll)).toBe(true);
});

test("a bad payload counts only when the loader failed it and rolled back", () => {
  const failed = "[+1] loader: hot-swap to v1016 FAILED (missing ark_payload_activate_v1); rolling back to v1016";
  const back = "[+2] loader: rollback to payload v1016 succeeded";
  expect(badOutcome("", 1016)).toBe("pending");
  expect(badOutcome(failed, 1016)).toBe("pending");
  expect(badOutcome(`${failed}\n${back}`, 1016)).toBe("rolled-back");
  expect(badOutcome("loader: hot-swapped payload v1016 -> v1016 (sha256 0123456789ab, 1 hooks", 1016)).toBe("no-rollback");
});
