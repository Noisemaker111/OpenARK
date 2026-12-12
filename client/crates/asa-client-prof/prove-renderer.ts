// Hidden TheIsland_WP renderer ingress A/B proof on an isolated ASA install.
// Thin CLI entrypoint + backwards-compatible re-export facade (Stage U2.4
// untangle): the implementation lives in cohesive domain modules under
// `prove-renderer/`, each <= 950 lines. Every symbol previously exported
// from this file remains importable from here unchanged.
export * from "./prove-renderer/types";
export * from "./prove-renderer/cli";
export * from "./prove-renderer/camera";
export * from "./prove-renderer/capture";
export * from "./prove-renderer/breadcrumb";
export * from "./prove-renderer/ladder";
export * from "./prove-renderer/receipt";
export * from "./prove-renderer/lint";
export * from "./prove-renderer/launch";
export * from "./prove-renderer/runner";

import { Failure } from "../../../asa-render/lib/run";
import { PROVE_RENDERER_USAGE } from "./prove-renderer/cli";
import {
  click, getUser32, hiddenClientWindow, inspectLayout, screenshot, windowOp,
  type WindowCommand,
} from "./prove-renderer/launch";
import { runProveRendererMain } from "./prove-renderer/runner";

if (import.meta.main && process.argv[2] === "--close-run") {
  await windowOp(Number(process.argv[3]), "close");
} else if (import.meta.main && process.argv[2] === "--inspect-layout") {
  inspectLayout();
} else if (import.meta.main && process.argv[2] === "--window-op") {
  const hwnd = hiddenClientWindow(Number(process.argv[3]));
  if (!hwnd) throw new Failure("no hidden ASA window");
  switch (process.argv[4] as WindowCommand) {
    case "create": click(hwnd, 0.87, 0.89); break;
    case "spawn": click(hwnd, 0.87, 0.9); break;
    case "screenshot": screenshot(hwnd, process.argv[5]!); break;
    case "close": getUser32().symbols.PostMessageW(hwnd, 0x0010, 0n, 0n); break;
    default: throw new Failure("unknown window command");
  }
} else if (import.meta.main && (process.argv.includes("--help") || process.argv.includes("-h"))) {
  // Outside `main()`: usage is a read-only exit-0 path with no postcondition to verify.
  console.log(PROVE_RENDERER_USAGE);
} else if (import.meta.main) await runProveRendererMain();
