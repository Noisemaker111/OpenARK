#!/usr/bin/env bash
# Compatibility shim forwarding to the typed Bun runtime (tools/bench/winclient.ts).
exec bun "$(dirname "$0")/winclient.ts" "$@"
