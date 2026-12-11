#!/usr/bin/env bun
// openark.ts — Compatibility entry point for existing engine-directory callers.
import { main } from "../../tools/openark.ts";

process.exit(await main(process.argv.slice(2)));
