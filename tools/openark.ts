#!/usr/bin/env bun
// openark.ts — Run the shared OpenARK CLI from the repository root.
import { main } from "../asa-render/tools/openark.ts";

process.exit(await main(process.argv.slice(2)));
