---
name: movement-port
description: PAUSED Rust reference - brief templates for porting and independently checking stock ASE movement functions in ark-movement / ark-server. Don't hand out new Rust ports; for Blood movement work reuse the porting and review rules.
---

# Movement port briefs

> **Paused Rust.** `games/evolved/` (`ark-movement`, `ark-server`) is reference only: don't hand out new Rust ports. Movement work now happens in Blood (`blood-ark-core/movement.blood`, `blood-ark-server/`): decompile with `openark pdb server src <Class::Function>`, test with `blood-t3 <pkg> -- test`. The porting and independent-review rules below still apply; the `rust-loop`, `portmap` tag and `cargo` steps do not apply to Blood.

The movement scoreboard is `bun tools/openark.ts rust-loop port`: stock functions under the ServerMove RPCs copied into Rust and checked line by line by someone other than the porter. Replay differing replies (`stock-compare moves`) is the final gate only. Hand out work by subtree (`rust-loop port --subtree <Class::Function>`), never by first replay divergence.

## Porter brief (fill the brackets)

- Every owner is assigned directly by the lead, branches from origin/main and lands its own small slices by committing and running `door` from its worktree. Standalone slices (research, independent review) may go to helpers while the owner keeps building; the owner opens what they hand back before using it.

- Goal: make [function list] faithful line-by-line ports of the decompiled stock server. Exclusive edit paths: [files/functions]. Other workers own [areas]; report needs instead of editing them.
- First remove these review findings that stock lacks: [file:line + stock address + what to remove].
- Then port these missing stock branches: [list].
- Read stock with `bun tools/openark.ts pdb server src <Class::Function>`. Its header shows earlier portmap notes, linked Rust ports and checklist status; read them first. Use `pdb server disasm <addr>` when pseudo-C is ambiguous and `pdb server vtable UShooterCharacterMovement --slot 0xNNN` to name a virtual call.
- Record any non-obvious stock finding with `portmap note <Class::Function> "<finding>"` (PC-only; not through `compute`).
- Never add a condition, branch, clamp, tolerance, fallback or number the stock function lacks, even if a replay gets worse. Where stock needs data the server lacks, leave that branch documented as unported; don't substitute a default.
- Every Rust fn that ports a stock function carries a `/// Stock `Class::Function`` tag and its address. `portmap lint --changed --base origin/main` (in `bun tools/check.ts`, after landing) fails on untagged ports.
- Don't run `rust-loop port verify`; an independent reviewer records checks.
- Checks: `rust-loop check --crate ark-movement` and `--crate ark-server`, `cargo test --profile fast --manifest-path games/evolved/ark-server/Cargo.toml --no-run`, `bun test tools/server-ledger.test.ts`, then `stock-compare moves` (report numbers, never tune to them). `--profile fast`, no game/rig/server launches, no `git stash`, one slice per commit naming the stock function; land each slice yourself: commit, then `door` (exit 3 or 4 is a door bug, not your code).
- Report: per commit what changed; what stays unported and why; functions ready for an independent check; final replay numbers.

## Reviewer brief

- Read-only. Check [function list] at [branch/commit] against stock pseudo-C and disassembly, never against a replay score.
- PASS only when the Rust does what stock does branch for branch, with nothing added and nothing missing. A branch that needs data the server lacks is a FAIL.
- Output one line per function, `PASS <Class::Function> <rust file::fn>` or `FAIL <Class::Function> - <reason>`, then file:line + stock address details, plus any hunk that adds something stock lacks.
- Give the reviewer only the stock function names and the commit, never the writer's claim or report. A reviewer never edits a port it reviews, and the writer of a function never reviews it.
- The reviewer records each PASS itself with `rust-loop port verify <Class::Function> --by <reviewer> --note "<what was checked>"` (writes its own file under tools/movement-checks/ and the portmap note). Each FAIL lists exact file:line vs stock-address mismatches for a writer. Record other non-obvious findings with `portmap note`.
