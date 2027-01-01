# Translating ARK behavior into Blood

Start with the original function behind a player action. Locate its caller, the state it reads and the consumer of its result. Choose the client or dedicated server from the original call path. A client request and an authoritative server decision usually have different owners.

| Original behavior | Where to work |
| --- | --- |
| Native code | Find the existing generated function. Reuse it or improve the [Blood translator](../stock-answers/native-lifter/main.blood) for the affected family. |
| Blueprint events | Execute the original cooked bytecode through [BPVM](blood-ark-bpvm.md). Repair shared opcodes, imports, native bindings and event dispatch. |
| Data and defaults | Read the corresponding cooked packages, class hierarchy, settings and overrides. Repair the reader once for all consumers. |
| Engine integration | Supply real runtime state and perform the original effects, including network, persistence and presentation. Keep game rules in the translated implementation. |

## Find the existing implementation

From the repository root, build the offline tool once per translator revision. Use a private directory for this batch.

```sh
work=$(mktemp -d) || exit 1
lifter="$work/native-lifter"
(cd stock-answers/native-lifter && blood build native_lifter.main --dev -o "$lifter") || exit 1
"$lifter" inventory client UPrimalItem::GetCraftingPercent
"$lifter" inventory server UPrimalItem::GetCraftingPercent
"$lifter" inventory client > "$work/client.tsv"
"$lifter" inventory server > "$work/server.tsv"
```

The optional filter is a case-sensitive substring of the original name. Without it the inventory covers both generations of annotated native functions on that side. Each row identifies the original name, body shape, Blood identifier and source location. Keep overloads and specialized receivers distinct. An absent row means the tool found no matching declaration in that format. Check aliases and runtime dispatch before declaring a gap.

- **inspect** means there are statements to review. Check inputs, branches, writes, return values and downstream effects against the original.
- **trace-only** means the body contains only unconditional call logging guarded by `heard.on`. A recorded collision query cannot calculate a floor distance. Follow the call into the real dependency.
- **empty** requires evidence that the original does nothing on all relevant paths.
- **stop** in a translation report names an unresolved input or operation. Group stops by cause and fix the shared decoder, type reader, emitter or runtime binding.

Trace both direct calls and dispatch by name. A comparison adapter alone cannot establish gameplay use. For crafting, search for `get_crafting_percent` outside the generated package, follow the owner inventory and world clock into the calculation, then follow its result into the actual tile and queue. Exercise a nonzero clock, boosted speed, refusal and rejoin. Never replace that method with a second UI formula.

## Translate a family

Use the same executable, matching PDB type dump and symbol export from the same build. Preserve the original input hashes. Keep the client and server files separate. The tool reads the executable as data. Never launch it.

Set `image`, `types`, `symbols` and `side` from the verified inputs for this assignment. The symbol TSV contains original name, relative virtual address, byte size and mangled name, plus virtual slot records. The target file accepts one unambiguous original name per line. For overloads and specialized receivers use the original tab-separated name, RVA and size, with an optional identifier for the output family. Addresses and sizes accept decimal or hexadecimal with a `0x` prefix. Prefer the whole affected list from discovery. This small example illustrates the format.

```sh
printf '%s\n' UPrimalItem::GetCraftingPercent UDataListEntryButton_PrimalItem::IsCraftingBarVisible > "$work/targets.tsv"
out=$(mktemp -d "$work/out.XXXXXXXX") || exit 1
"$lifter" translate --side "$side" "$image" "$types" "$symbols" "$work/targets.tsv" "$out" || exit 1
cat "$out/translation.tsv"
```

The report pairs each requested symbol with the family, shape and generated identifier or stop reason. A successful command can contain stops. The tool refuses a nonempty output directory. A subset emits its own types and dispatch table, so copying it over a full package would discard unrelated functions. Use a fresh output for each run. The former optional translation cache argument was removed because restoring a function without its type and parent declarations produced incomplete packages. Preserve the original generator, input set and receiver variants when regenerating a tracked family. Compare the complete inventory, signatures and bindings. Never hand-edit emitted files.

## Prove the player action

If the body is usable, connect its real input state, return value and side effects to the normal caller. When the translation is incomplete, repair the first unsupported operation for every affected symbol and regenerate. Code written by hand belongs in the reader, translator, VM and integration with the runtime. Do not implement a parallel game rule, invent missing state or consume comparison answers as input.

Compare the same original inputs, stopping cases and previously matching controls on the assigned revision. Include the first real consumer, rejection, mod overrides and rejoin where applicable. Record the revision, generated symbol, production caller, compared outputs and unresolved dependencies. Keep independent reference results and scoring separate. See [feature selection](scores.md#before-assigning-a-feature), [client](client-answers.md), [server](stock-answers.md) and [Blueprint comparisons](script-answers.md).
