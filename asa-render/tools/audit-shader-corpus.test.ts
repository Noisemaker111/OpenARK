// audit-shader-corpus.test.ts — Offline proof for the corpus aggregator:
// exact histogram math over a synthetic batch summary + atomic --out writes.

import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  aggregateCorpus,
  parseArgs,
  writeReportAtomic,
  type BatchSummaryLike,
} from "./audit-shader-corpus";

const SUMMARY: BatchSummaryLike = {
  backend: "vkd3d-proton/dxil-spirv-c",
  dxil_spirv_version: "1.0.0",
  binding_model: "direct",
  validate_requested: false,
  total: 4,
  translated: 3,
  failed: 1,
  validation_failed: 0,
  shaders: [
    {
      stage: "vertex",
      shader_model: "6.5",
      status: "ok",
      sha256: "aaa",
      push_constant_words: 4,
      bindings: [
        { vk_descriptor: "uniform_buffer", vk_set: 0, vk_binding: 0, class: "cbv", kind: "constant_buffer" },
        { vk_descriptor: "sampled_image", vk_set: 1000, vk_binding: 0, class: "srv", kind: "texture_2d" },
      ],
    },
    {
      stage: "pixel",
      shader_model: "6.5",
      status: "ok",
      sha256: "bbb",
      push_constant_words: 4,
      bindings: [
        { vk_descriptor: "uniform_buffer", vk_set: 0, vk_binding: 0, class: "cbv", kind: "constant_buffer" },
        { vk_descriptor: "storage_buffer", vk_set: 8, vk_binding: 1, class: "uav", kind: "structured_buffer", is_bindless_heap: true },
        { vk_descriptor: "push_constants", vk_set: 0, vk_binding: 0, class: "cbv", kind: "constant_buffer" },
      ],
    },
    {
      stage: "compute",
      shader_model: "6.5",
      status: "ok",
      sha256: "aaa",
      push_constant_words: 0,
      bindings: [],
    },
    {
      stage: null,
      shader_model: null,
      status: "translate_error",
      error: "dxil-spirv: unsupported opcode",
      bindings: [],
    },
  ],
};

describe("aggregateCorpus", () => {
  test("counts totals, stages, kinds, sets, push constants, and grouped errors exactly", () => {
    const audit = aggregateCorpus(SUMMARY);
    expect(audit.total_shaders).toBe(4);
    expect(audit.translated_ok).toBe(3);
    expect(audit.failed).toBe(1);
    expect(audit.unique_sha256).toBe(2);
    expect(audit.by_stage).toEqual({ compute: 1, pixel: 1, vertex: 1 });
    expect(audit.by_status).toEqual({ ok: 3, translate_error: 1 });
    expect(audit.descriptor_kind_counts).toEqual({
      push_constants: 1,
      sampled_image: 1,
      storage_buffer: 1,
      uniform_buffer: 2,
    });
    expect(audit.descriptor_sets_seen).toEqual([0, 8, 1000]);
    expect(audit.descriptor_set_shader_counts).toEqual({ "0": 2, "8": 1, "1000": 1 });
    expect(audit.max_descriptor_set).toBe(1000);
    expect(audit.shaders_using_set_ge_8).toBe(2);
    expect(audit.sets_ge_8_seen).toEqual([8, 1000]);
    expect(audit.max_descriptor_set_histogram).toEqual({ "(none)": 2, "8": 1, "1000": 1 });
    expect(audit.push_constant_words_histogram).toEqual({ "4": 2 });
    expect(audit.max_push_constant_words).toBe(4);
    expect(audit.shaders_with_push_constants).toBe(2);
    expect(audit.bindless_heap_bindings).toBe(1);
    expect(audit.unhandled_or_error_reasons).toEqual({
      "dxil-spirv: unsupported opcode": 1,
    });
  });

  test("empty summary aggregates to zeros/nulls without throwing", () => {
    const audit = aggregateCorpus({ total: 0, failed: 0, shaders: [] });
    expect(audit.total_shaders).toBe(0);
    expect(audit.max_descriptor_set).toBeNull();
    expect(audit.max_push_constant_words).toBeNull();
    expect(audit.descriptor_sets_seen).toEqual([]);
    expect(audit.descriptor_kind_counts).toEqual({});
  });
});

describe("writeReportAtomic + parseArgs", () => {
  test("writes nested --out atomically, overwrites, and leaves no tmp residue", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "audit-test-"));
    try {
      const out = path.join(dir, "deep", "nested", "report.json");
      writeReportAtomic(out, { v: 1 });
      expect(JSON.parse(readFileSync(out, "utf8"))).toEqual({ v: 1 });
      writeReportAtomic(out, { v: 2 });
      expect(JSON.parse(readFileSync(out, "utf8"))).toEqual({ v: 2 });
      const names = readdirSync(path.dirname(out));
      expect(names).toEqual(["report.json"]);
      expect(existsSync(out)).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("parseArgs handles space and = forms and rejects unknown flags", () => {
    const opts = parseArgs([
      "--capture", "C:\\cap",
      "--out=C:\\out.json",
      "--bindless",
      "--validate",
    ]);
    expect(opts.captureDir).toBe("C:\\cap");
    expect(opts.outPath).toBe("C:\\out.json");
    expect(opts.bindless).toBe(true);
    expect(opts.validate).toBe(true);
    expect(() => parseArgs(["--nope"])).toThrow("unknown flag");
  });
});
