# Client answers

The launcher sources each family in `client-answers/setup/*.sh` with `phase=ask` or `phase=compare` and the arguments for that phase.

Our client checked against ARK's own functions. The real function of `ShooterGame.exe` is run on an input in an emulator,
its answer is written down, and the Blood function that does the same job is given the same input. No game, window,
graphics card or recording is involved.

```
The comparison command is its own entry, `blood_ark_client_stock.main`, in the client package; the game client entry no longer links `stock_answers.blood`, so ordinary client builds do not compile the lifted functions package. `tools/client-answers.sh`, `truth-pack/score.ts`, and `tools/prove-player-copy.sh` build that entry for comparisons.

bash tools/client-answers.sh                                   # every function
bash tools/client-answers.sh FLinearColor::ToFColor            # one, by its name or a part of it
```

It prints the inputs where ours differs from ARK, with both answers, and names the file with all of them. Family setup fetches the game files a comparison needs. After the first build only what you changed is built.

Run `bash tools/answer-families.sh` for the current table of families, functions and question counts, or `bash tools/answer-families.sh stock` for the server. [Family notes](client-answers/) explain how each comparison works.

## To close an open client function

Use the shared reader below for every open native function. Find the first operation it cannot read, teach it that operation
for every function, then regenerate all families together. Compare the generated Blood against the existing native questions.
Count a list entry once, only when every question agrees and the entry was previously open. A body the reader finished can
still differ from ARK. `answer_like_ark` may only call code the client runs. Leave the answer sheets and the comparison
rules unchanged. Drawing and playback use the client's own design.

## Functions made from ARK's machine code

`blood-ark-client/functions/` holds functions nobody writes by hand: getters, setters, constructors and small rules, each on a
struct with the fields it touches. The pure-Blood `stock-answers/native-lifter/` binary reads each function's x86-64 machine code
whole (every branch, loop, vtable dispatch, and inlined callee) and writes typed Blood directly:

```sh
(cd stock-answers/native-lifter && blood build native_lifter.main --release -o /var/tmp/stock-answers/native-lifter)
/var/tmp/stock-answers/native-lifter translate ShooterGame.exe client-types.txt client-syms.tsv client-targets.tsv blood-ark-client/functions
```

The command automatically fetches and caches [`Noisemaker111/blood-re`](https://github.com/Noisemaker111/blood-re)
(pinned at `BLOOD_RE_REV` in `stock-answers/ark_image.py`) into `STOCK_ANSWERS_CACHE/blood-re-<sha>` and builds
its small Blood program `native-inputs/` on first use. It reads answer
headers directly from the frame files and walks the stock inventory in order, keeping duplicate names. The reader decodes instructions lazily through Capstone's `cs_disasm_iter` into one reused C `_cs_insn` buffer,
skipping Capstone's per-instruction Python wrapper and detail copies. It binds immutable `bytes` buffers directly via
`PyBytes_AsString` (falling back to a single per-function copy for other buffer types), skips already-visited block
destinations before decoding and stops before unpacking fallthrough hits, reads the actual mnemonic bytes for every
instruction and interns by exact string only (never keying by Capstone `id`/`prefix`, which alias distinct mnemonics
such as `cmpsb`/`cmpleps`/`cmpless`/`cmplesd` and `xacquire`/`xrelease`), caches 4-byte prefix bytes by their exact
32-bit value, and unpacks x86-64 operand fields directly after validating ctypes ABI field offsets, widths, and
signedness without per-instruction generator yields in `Reader.ways()`. A branch ends the block before the rest of the function is decoded. A retained
instruction holds its address, size, mnemonic, prefix and operand fields, including the segment, base, index, scale and
displacement of a memory operand. Blocks share the register name lookup. They can be revisited without holding Capstone’s
full instruction and detail buffers.
The compiled Blood library `native-flow/` from [`Noisemaker111/blood-re`](https://github.com/Noisemaker111/blood-re)
computes which blocks every route passes through,
from the entry and back from all exits, using one bit per block and count-bucketed immediate post-dominator lookup
for branch joins and loop checks. `Ways.__init__()` builds the CSR adjacency arrays directly in a single pass with a
fast path for single-block functions. The same library exports `ark_refs` to scan executable bytes for RIP-relative
data references in native code instead of a Python loop. Alongside it, the in-repo compiled Blood library
`stock-answers/native-lifter/` (auto-built and content-hashed into `STOCK_ANSWERS_CACHE/native-lifter-<hash>.so` via
`ark_image.native_lifter()`, with its `.blood` sources included in `reader_fingerprint()`) accelerates PDB type-dump
parsing (`ark_parse_type`), batch template-key normalization (`ark_template_keys`), batch layout-alias normalization
(`ark_layout_keys`), and pure-Blood x86-64 block decoding (`ark_decode_block`/`ark_decode_stream`, with Capstone fallback for rare opcodes), and houses the pure-Blood symbolic lifter modules (`expr.blood`, `writer.blood`, `x86.blood`, `pe.blood`, `cfg.blood`, `places.blood`, `symbols.blood`, `loops.blood`, `state.blood`, `reader.blood`, `emit.blood`, `made.blood`, `cache.blood`, and standalone CLI `main.blood`); `Ark.answer_all()` narrows prefix-anchored regexes by binary search over sorted symbol names,
`Program.signatures`/`Program.private` load lazily (and pre-warm before fork), and `Reader.__init__` combines its symbol
scans and reuses `Ark.sorted`.
The symbolic evaluation and source generation still run for every selected function. For batches over 40 functions,
`parallel_meanings()` checks an automatic content-addressed `MeaningCache` (`image.KEEP/meanings-<fp>.pkl`, keyed by
`reader_fingerprint()` over the reader/emitter Python sources, `BLOOD_RE_REV`, target binary/PDB identity, and
`(name, receiver, self_arg)`) and computes `reader.meaning()` only for uncached functions—inline for up to 40 misses,
or across up to 4 forked workers pulling 16-item chunks dynamically (with `gc.collect()`/`gc.freeze()` before fork, `gc.disable()` inside workers and the
ordered pass, and `reader.bodies.clear()` every 150 items)—appending new entries under `flock`. A full hit skips
`native_flow()` and forking completely. It also accepts `(key, name, receiver, self_arg)` task tuples and `with_state=True` so `server_class_methods.py` shares the same worker pool and cache. The parent then
re-interns each unpickled `Node` DAG via `register_nodes()`, ensures `self.places.of(owner_kind)` is populated before
checking union faces, and runs `Function()`/`bind()` sequentially in original order (rolling back `names`, `classes`,
`symbols`, `methods`, `fields`, `types`, and `rdata_tables` on refusal) so generated output stays byte-identical.
In symbolic evaluation, `join()` skips `ite()`/`initial()`/`unwritten()` on identical entries without allocating merged
dicts, `merge()` avoids copying dicts on empty or single-key joins, `const()` and `node()` avoid `STRICT`/generator
overhead while respecting `Node.made` resets, `Places.parts()` uses precompiled regexes and `max_hi` overlap tracking,
`pieces()` jumps straight to the first overlapping leaf with `bisect_right`, `latest_put()` indexes instead of slicing
`told[:i]` and caches `has_put()` checks, `add_fact()`/`given_facts()`/`same_as()` skip extra set allocations on the
common path, `Reader.step()` avoids lambda allocations on integer/stack/logic instructions, and `Reader.vector()` uses
precomputed lookup dicts instead of per-instruction regexes. In `native_blood.py`, `snake()` and `camel()` use precompiled regexes with `lru_cache`, `Function.write()` walks `todo` with
`collections.deque`, checks `type(x) is Node` in DAG walks, and precomputes `base_cands` and `elem_by_base` once per function instead of rescanning `order` on every block, and `register_nodes()` skips primitives. `write_package()` skips rewriting unchanged generated `.blood` files so Blood's source index stays warm.
In `tools/client-answers.sh`, `CLIENT_ANSWERS_FILES` expands glob patterns (such as `native-*.tsv`) against
`client-answers/answers/` and hashes `client_inputs()` once before checking the build cache. In
`stock-answers/native_effects.py`, `answers()` decodes 16-bit words via `array("H")` and `test_native_effects.py`
encodes each row once across mutations.

The words are parts of `ark-client-list/stock.tsv`; one run writes the whole folder, so name every part that is in it. It takes
the functions ARK has answered. `--why` counts what stopped the others and `--only TEXT` prints some without writing
(summarizing refusals instead of dumping the raw dict when more than 20 stop, or when `--why` already printed the summary). A function
it cannot read whole is left out, never guessed. A check that ends ARK when it fails is taken as held.
A direct load whose address is provably in the unmapped null page also ends that branch. A choice between
addresses is still read as a choice. A function with no returning path is left out.

The client and server generators sort the full binding names, including overload numbers, into a shared
index format. Each frame looks up its group by binary search before decoding arguments. If a name appears
in more than one family, the first family keeps it. An unknown name still has no answer.

For wide formatting calls with a variable number of arguments, the reader uses the caller's argument slots and
a literal format in read-only memory. It accounts for the receiver, hidden return pointer, widths and precisions
passed as arguments, and C integer and floating-point promotions. A dynamic format, unsupported conversion or
missing terminator leaves the call open. Resolving a signature still requires reading the called code and its
runtime library calls before the reader can emit Blood.

When multiple functions share one body, the reader compares their physical argument slots with the same
declaration rules as the native questions. A receiver and an output pointer can occupy the same slot. It keeps
their storage identity. An extra register can be shown as unused only if every path replaces it or returns before
reading it. A body that only returns the second register identifies that input directly.

What cannot be read, and why, is kept outside git for as long as the reader's files are what they are. A run that was cut off (all
parts take more than five minutes the first time) goes on from there when it is started again.

Before emitting the defaults for `ArkProgram`, the client reader initializes the same offline level as the native
questions. This supplies values set during world creation, including the clock's seconds per cycle. It runs after
symbolic reading so the question hooks do not change which machine instructions the reader sees.

What a function reads beyond its own fields comes in as arguments:

- A list is a `Vec` in the struct that holds it. A loop over it is a loop in Blood; one whose rounds are known is written out.
- Objects that point at each other, such as a class and the class it is made from, are a `Map` by address (`every_u_class`).
- The program's globals are fields of `ArkProgram`. When there is no usable public declaration, the reader looks up
  file and function statics by address in the PDB's data records. The type must cover the entire read without crossing
  another declaration. Two statics with the same spelling at different addresses have separate fields.
- The name table and collision profile startup flags come from the same initialized engine as the questions.
  These single bytes have no declaration in the PDB. The reader leaves neighboring bytes alone.
- A name or a class of the program's own has a fixed number, listed in `things.blood`.
- What it writes into a thing some pointer leads to goes into that same `Vec` or `Map`, which is then handed in `mut`.

A function that only starts one of the game's script events is read through `ProcessEvent`: the words the event is handed are laid
out as ARK lays them out, and what the event hands back is a new unknown each time. A native event runs the function behind it.
What a function can only tell at start-up (a static it sets the first time) is found by running the code that sets it.

An object is often of a class below the one its pointer is declared with. The reader takes it for the class the code makes sure of
(a cast, a weak pointer's own type) or calls a function of; past the end of the declared class, for the one class below that has
something there. Where two would do, the function is left out.

Two things the machine code cannot say are taken as given, and `/// Holds where ...` above a function names the one it leans on:
a virtual call goes to the version of the class its pointer names, and a function's statics are already set up. A caller that has
an object of a class made from that one must ask that class's version instead. An entry past a list's end reads as nothing. `stock_answers.blood` asks `asked_shaders.answer` for asset-backed shader map lookups, then `blood_ark_functions.answer` (the real machine-code lifter), then the BPVM script host for PDB-backed `exec`/`exec-static` bindings. A new owner adds
a line there.

## Asking functions by name in bulk

With the executable and symbols in place (openark pdb client src FLinearColor::ToFColor), the demangler uses `llvm-undname` when present or automatically builds and caches `stock-answers/undname` (`msvc-demangler`, matching `llvm-undname` flags) in `~/.cache/openark/openark-undname` — no `apt-get install llvm` required.
The client and server use the same asker, emulator, PDB layouts and constructors. The first pass builds a local call graph
and decodes the signatures. For a function without a usable decorated name, the asker reads the private
procedure and type records in the PDB. Both the name and the address have to agree. Missing and ambiguous
types are reported against the function that needs them. Later passes reuse both indexes. Run from the repository root.

```
mkdir -p /var/tmp/native/answers /var/tmp/native/diffs
bash tools/native-answers.sh client /var/tmp/native/answers/batch.tsv --limit 1500
(cd blood-ark-client && blood build --dev -o /var/tmp/native/client)
/var/tmp/native/client stock-answers /var/tmp/native/answers /var/tmp/native/diffs
```

Use `--batch path/to/sheet.tsv` to re-ask the same set of functions in one fresh emulator. Only the headers
choose the functions. The asker derives every input again and reports names outside the selected list.
Keep the output separate until the complete sheet has been checked. The order matters for object indices
and delegate counters, which are inputs to each question.

The client walks distinct function names on the player-facing list, excluding packages, wire records, shaders and the
separate cloud and sky libraries (pass `--family "call it answers"` to include client RPC bodies and their
`_Implementation` entries). To cover the clouds family, run the same tool on both library images
with their local symbol files. The files come from the sky step in tools/ark-client-list.sh.

```
bash tools/native-answers.sh clouds /var/tmp/clouds.tsv --listed
bash tools/native-answers.sh sky /var/tmp/sky.tsv --listed
```

The list uses one family for both. The full namespace selects the PDB body and the sheet uses the list's
shorter name. The asker follows linker jumps and uses each object's virtual tables to select the receiver.
A nonzero offset appears as .ReceiverOffset in the frame. Constructors build atmospheric lookup tables
before the first question, loading sibling Simul libraries (`SimulBase_MD`, `SimulMeta_MD`, `SimulMath_MD`,
`SimulGeometry_MD`, `SimulCrossPlatform_MD`, `SimulTerrain_MD`, `SimulSky_MD`) via `beside()` with CRT
scalar math services and empty MSVC STL tag globals. The shared asker checks the MSVC symbols for public,
protected and private default constructors, and for standalone Simul libraries also resolves a unique
non-copy constructor taking simple string, scalar, or constructible peer-pointer arguments (or a unique
all-scalar constructor such as `vec4`). A class needing constructor arguments that the asker cannot supply
stays open.

A direct answer header owns a name. Seeing it called from a different subject
does not replace its direct questions. The server uses its own list with the same command and server in
place of client. Use --filter for part of a name. Use --listed to recheck the whole player list, including
functions with earlier answers. Successful questions run twice with different contents in unused registers, arithmetic flags
and the stack area around the call. The instruction pointer must reach the return address with the stack
pointer just past it. A stopped emulation cannot supply an answer even when the output register holds a value.
Each emulator caches its two initial CPU contexts. Heap and global
writes are still tracked and rolled back separately on every call. The inputs, effects and path through the function must be identical.
A difference means the frame was incomplete. It cannot be published. Add --program to search beyond the list and to include functions
already covered by other sheets. Where several functions share an address, the receiver's type, base classes and embedded fields can
identify the callee. A remaining ambiguity, an assertion in the game, a missing type or a value the emulator
cannot read stops that input. The report groups failures by the last attempted receiver or sample. The asker takes turns across list families, starting with the leaves with most distinct callers
in each. Repeat --family to select several families. Use --overloads to ask only overloaded names.
A %! line says exactly what stopped one. A %? line lists conditional edges no successful run took as offsets within
the function, from the end of the jump to the next instruction. The two coverage counts here are entry plus edges.
No coverage claim is made about untried inputs.

Both programs build their class and function tables using their own registration code. The local cache
holds registration metadata. The asker builds the watched maps again with the program's insertion routine.
A class receiver identifies its registered class. Name arguments include real methods alongside misses.
Function lookup and event dispatch run in the image, including events without script bodies. Event calls
carry the named parameters from the PDB when the program hands the dispatcher a parameter block.
Registration also supplies the property chain, including offsets, flags and links for output parameters.
For arrays it links the inner property to the array that owns it. They share a name, so the inner
property has an extra `.Inner` in the trace. Struct parameters share one registered layout per type,
with parent links, declared fields and the program's C++ copy operations. The cache keeps indices
for these relationships. The asker rebuilds the pointers in its own heap before dispatch. An absent
layout or an unfilled field cannot stand in for an empty struct.
The dispatcher's guarded name initializer runs once outside each question. The event depth starts at zero
and must come back to zero. A frame's fresh local storage is distinct from the event's input parameters.
For a void event the engine passes its all-ones return offset relative to the original parameter block.
The trace records `@no result;` only when the live frame, registered node, offset and actual dispatch
destination agree. With parameters, the innermost live ProcessEvent must name the same function, and
both its argument block and the frame’s locals must fit the registered size on the stack.
A parameterless event requires null locals. Other unknown pointers still fail.
The nullptr_t type accepts only null. A restrict qualifier does not change pointer storage.
The asker reads the stored bits of const and volatile members using their underlying type.
Qualifiers inside template arguments remain part of the layout name.
Unfilled metadata, missing layouts and reads of uninitialized arguments fail the question.
The native asker checks all four property list heads during class registration. A populated
head remains unreadable until the corresponding list has been reconstructed.

For a virtual call the asker reads the slot number from the instruction and checks the live object's
table against the register and actual destination. It reads both single and overloaded method declarations
from the CodeView field lists. Only a matching slot, class, method name and signature can resolve an
ambiguous destination. A disagreement leaves the input unanswered.

For a method called inside another method the asker also tracks the caller's receiver on the live stack.
When the linker merged several callers, only a subobject that every PDB layout puts at the observed offset
can identify the next method. This includes the allocator inside an array on the stack.
For a pointer into a registered class's function map the class layout supplies the receiver
directly. Only addresses inside the map qualify. This identifies the function lookup and its
inline storage even when the caller could belong to several unrelated classes.
Private PDB signatures can also identify a single matching method when the public symbol is missing.
The demangler also reads decorated names in the public name column. A template can refer to
a local type whose spelling includes its enclosing procedure's argument list. The signature
parser keeps that procedure's name and reads the arguments of the outer function separately.
The receiver may be a field of a surrounding object in the level. A conversion such as an enum wrapper
is selected by the wrapper's type, including the namespace of the enum. Returning or reusing
the stack slot discards that evidence. Folded names with the same argument layout share one trace entry marked folded.
For signatures with only addresses in their x64 input slots, the trace compares storage identities.
A hidden result pointer can occupy the same slot as a constructor's receiver. Every alias must
have a known signature. Calls with event parameters or frame results still require their exact types.
When only some aliases have a trailing pointer, a full-width read in the first block establishes
a live address slot. Otherwise the path must discard its register before reading it. An uncertain
stack argument always stops the question. The caller can pass a small class indirectly when it
takes the address of its stack copy. A scalar slot still holding an address can only be omitted
when the executed path proves it unused. If any alias declares a slot as a Boolean, integer or
enum, even a pointer-width read cannot prove the slot holds an address. The emulator must
prove the register and all its saved copies unused. The static reader still requires all pointers.
A leaf that only copies
its pointer input or a name's low word to the result records that single live input. A forwarding entry
block that adjusts only the stack and receiver supplies no further register arguments beyond its own
signature. The trace marks an unused slot with ~. When the two scratch runs disagree on effects,
the asker repeats both under a byte-level watch. A scalar can be absent when its register dies
without a read or its stack slot still holds untouched scratch. A stale full-width image or stack
pointer in a 32-bit integer slot also requires the watch. Any read of the watched bytes before
they are overwritten, including a read by an emulator service, rejects the trial. Both runs
must agree on the inputs, effects and executed edges.
A shared body that only returns, clears the result or loads an immediate has no live inputs.
Its trace names the folded group with empty parentheses. That says nothing about the formal argument
counts of its aliases. A leaf copying only the second register into the result records a skipped
first slot followed by the pointer identity or the 32 bits read. A callback parameter retains its
return and argument types from CodeView. A member callback also carries the declaring class and
the PDB representation for single or multiple inheritance. Virtual dispatch thunks sharing one
name have a stable one-based selector within that name.

The existing object registry supplies the object array itself. Calling its constructor again would
clear the global chunk that every weak reference uses. A temporary allocation freed before the call
returns stays in the trace through its free. Its discarded contents are private. The asker rejects
a second free, a subsequent write or a return pointing into released storage. A write to a uniquely
named scalar global records its value before and after the call using the PDB type and width.
For split stores the asker reassembles the final value only when every byte of one typed
variable was written. A gap, overlapping declaration, unknown payload or opaque field stops
the question. Private variables with repeated names use their one-based position in the sorted
PDB data records for this build. The frame uses `.global.staticN` for their fields and
`@staticN+offset;` for their addresses. Pointer values keep their storage identity.

Only a default allocator on the outer array qualifies it for the short array header. An inline
allocator can itself contain a default allocator. The PDB gives the size of the entire inline array.
The asker resolves template types in receivers, arguments, return values and calls from the same PDB.
An exact name wins. Otherwise, differences in punctuation spacing or the list's use of underscores
for spaces must identify a single type with one layout. Qualifiers and spaces between words remain
significant. The asker checks the entire storage of an empty inline array. When a field selects an
element of a fixed array by a shift and addition,
the scale must agree with the PDB element stride before the array count limits the generated indices.
If constructing an extra pointer argument fails, the asker keeps a completed call with a null argument.
When the function requires the object, the construction error still explains why it cannot be asked.
Only pointers actually passed to the current call affect object numbering. Two slots pointing to the
same class default share one identity and one set of fields. A pointer to an object already provided by
the level uses that object when the declared type matches. Its real time and game time agree in this
unpaused world.
An object pointer passed through without reading its contents is written as `@arg0;` for the first
argument, and similarly for later arguments. When the function touches its fields the argument is
written as `(@UClassName Field=value,...)`. The leading @ distinguishes the referenced object from
a struct by value. Forwarding this object uses the same argument identity.

Alongside null pointers the asker tries the receiver or its class when the types fit, and separate storage for
small values and structures. As with references, those inputs carry the initial value and any changed value
is part of the answer. It varies scalar references and numeric members too. A comparison with a floating constant
gets neighbours of the same precision as the instruction. A missing enum width or conflicting results from the same input stop that sample.
If a scalar argument register still holds a pointer or an enum value outside its declarations,
the asker follows the actual path through the callee. A full overwrite or return before any use
proves the register dead. The compiler can first save the register in its own x64 home slot.
The asker checks the destination and width of the store, then watches every saved byte. The
program must overwrite them all before reading them, leaving for an external service or finishing
the question. Only then can the trace show ~ in that position. An unresolved transfer with a live
register, a load of even one saved byte or a save to another slot stops the sample.

Some variadic helpers have no usable signature. If the entire executed body only saves x64
argument registers to their own home slots and returns, the trace keeps the call with no live
arguments. A load, branch, other store or result calculation still needs a signature.

For wide printf calls, the asker and reader share the parser for promoted argument types.
The complete format must be in read-only storage. Doubles in the first four slots must
agree in both register banks. The shared CRT table keys a reply by the format, buffer size
and argument values, including string contents. It supports ASCII strings, decimal and hex
integers and finite fixed-point numbers. Truncation, overlap, unknown storage and unsupported
conversions stop the question. Format bytes stay local.

An unnamed read-only reference appears as `@constantN;`. Its number is the one-based position
in the sorted set of distinct read-only addresses referenced relative to the instruction pointer
by procedures in this build. The private index comes from the unmodified image. Only initialized,
non-executable, read-only section bytes qualify as sources for a memory copy. Neither the index
nor the bytes are part of the answer.

An allocation that survives the call can appear in its trace even if the function returns void.
When the virtual table and allocation size identify a complete layout, the answer includes the
new object's table and named fields. Every store must be accounted for, and all matching layouts
must describe the same fields and values. An unresolved write still stops the question.

For strings, names and arrays the asker also tries a short package name, its path and an object path.
Pass --skeleton with a local cooked skeleton from tools/pose-files.sh to include the first three bone
transforms, individually and as growing arrays. The game supplies their names, rotations, positions and
scales. This input is optional. It never fetches a file. A name-table index in an FName receiver is represented
by the actual name so it is independent of registration order. Bounded, initialized heap contents are compared
both before and after the call. A reference to unknown memory is still a miss. Static numeric constants are
initialized by the executable outside the argument arena before a question is retried.

For Slate widgets, give the client asker the private Engine directory from the Steam depot.

```
bash tools/native-answers.sh client /var/tmp/slate.tsv --slate "$ARK_DIR/Engine" --family screen --family widget --family HUD
```

The client runs FCoreStyle::ResetToDefault before constructing widgets. It checks the local Engine
directories and the regular Roboto font. The emulated name table also exposes each interned name to
code that reads the engine's name pool directly. File queries are available only during startup.
The style copies some obsolete brush fields before initializing them, so the asker starts a fresh
image twice, filling startup allocations first with zero and then with 0xa5. Both passes must visit the
same functions in order. For each name, all overloads must agree on inputs, results, calls, writes,
branch coverage and failure reasons. A difference replaces the entire group with a `%!` reason.
The rate printed for each pass excludes the other pass.

For methods that require the application itself, pass the private Windows depot root as well.

```
bash tools/native-answers.sh client /var/tmp/app.tsv --slate "$ARK_DIR/Engine" --application "$ARK_DIR" --batch client-answers/answers/native-application.tsv
```

The asker reads the MobileSlateUI settings from Engine/Config/BaseEngine.ini,
ShooterGame/Config/DefaultEngine.ini and Engine/Config/Windows/WindowsEngine.ini in order.
It writes and reads back each setting through the client's config cache. The client's module manager
loads InputCore and the registered key initializers run with a US keyboard and no user shortcuts.
FSlateApplication::Create runs until the Windows icon request. Both application pointers must
identify the same object and owner. A press and release of the client's default key set both interaction
times from its clock. The asker restores the temporary settings and platform replies before the first
question. No window, platform application or renderer is created. Methods that still need those
services stay open.

For a client using American English, `--icu` after `--application` runs the same text-library startup
as the script asker. Point `ARK_CONTENT` at the private ShooterGame/Content directory. Its sibling
engine depot must have the ICU files listed in `stock-answers/text_library.py`. The initialized
library and break iterator manager must both be present. The startup file and locale replies are
removed before measurements. Functions requiring additional imports still report what was missing.
Re-ask the entire sheet to reproduce object indices and shared reference counts. Constructing a
different set of receivers can change those inputs.

```
ARK_CONTENT="$ARK_DIR/ShooterGame/Content" bash tools/native-answers.sh client /var/tmp/text.tsv --linked --icu --slate "$ARK_DIR/Engine" --application "$ARK_DIR" --batch client-answers/answers/native-language.tsv
```

Widget references borrow the client's own SNullWidget::NullWidget. Its shared owner, weak reference
and virtual table must agree. For a widget passed by value, AsShared must return a second reference
and increment its owner's count. The emulator restores the count after each question.
Where the symbols give a Slate declaration with no required arguments, the client builds the
receiver through MakeTDecl and its own default arguments. The resulting widget must still own
a valid reference after the declaration is destroyed.
Paint arguments start with that parent, the application's hit-test grid,
no previous hit and an empty clipping rectangle for empty geometry. The frame includes any observed
fields on the widget, reference controller, grid and clipping rectangle. These questions check the
function's effects before a window opens. They do not establish what a populated window draws.

Use `--null-rhi` to ask drawing commands with ARK's built-in headless graphics module.

```
bash tools/native-answers.sh client /var/tmp/graphics.tsv --null-rhi --family drawing
```

The client initializes the two immediate command lists. Its own module factory creates NullDrv.
During InitNullRHI the loader supplies that module by name, with an empty list of render resources.
The module lookup is restored before asking any question. The driver supplies the device context
shown as `@graphics;`. An answer checks the command, its changed fields and the calls it makes.
It makes no claim about pixels or what a physical graphics card would do.

For a command passed by base pointer, the template argument and the PDB base offsets must agree
on the concrete payload. Numeric fields include indices as well as floating-point values.
A secondary virtual table identifies its base interface by the decorated table symbol. If the
linker kept a different overload at the same address, the trace can use the interface declaration
when the live table, destination, method name and unique slot agree.

The client and server also share a standalone world with one persistent level and the server asker's clock.
The level owns its actor array. Its first entry is the game's own world settings. ARK constructs those settings,
the game state and the game instance. Ordinary actors have the level as their outer object. Class defaults
remain unplaced. The frame names these objects, records the fields touched on each (for example
.level.OwningWorld), and compares any writes. Blood binds those names to its own world, game state, settings, game instance and level, assigns
each object's starting fields and clocks, and checks each for writes after dispatch. It uses the class-default
flag to keep defaults out of the level. An unspecified world field fails the emulator input. This covers the
standalone case with no streaming levels, network driver, active save load or package write. It does not exercise a loaded map.

Pass `--components` on either side to run the actual constructors of actor components.
For a placed actor, the allocation, class, owner and layout must agree before a part gets
a name. A reference such as `@part2;` always points to the same component in that frame.
The frame supplies its class and the fields ARK used. The Blood interpreter binds the class
before resolving pointers, then compares the component's writes alongside the actor's.
Numbers are local to the actor and its construction order. A class default gets no placed parts.
Building all components gets the same instruction block budget as constructing the initial level.
The measured call keeps its own smaller limit. If construction fails, the emulator rolls back its
writes, including any static initialization guard set before the value was ready.

Use `--materials` with a private Windows depot root for the default materials. The client or server
program supplies the configuration keys in material domain order. The loader reads BaseEngine,
DefaultEngine and WindowsEngine in order and requires a single matching top-level Material export
in each configured package. It reserves the objects together because their constructors consult the
same table. It runs the program's table initializer and each material constructor, then applies the
cooked values. The final domain and the pointer in every slot must match. A frame that names a
default material includes its class and domain, even if it only returns its address. For a linked
material field the asker tries each cooked default in turn. It restores the original link after each
sample and keeps distinct inputs even when a getter returns the same value. This supplies
the default objects, leaving resource compilation and unavailable expression data open.

```
bash tools/native-answers.sh client /var/tmp/materials.tsv --linked --materials "$ARK_DIR" --null-rhi --slate "$ARK_DIR/Engine" --application "$ARK_DIR" --batch client-answers/answers/native-materials.tsv
```

On either list, `--linked` retries an unsuccessful call when the receiver read an empty object
pointer. The full eight bytes must name one field in its PDB layout. The asker uses an existing
object of that type in the level or runs the declared concrete class's constructor. It checks the
registered class before connecting the field. The same rule can follow the next object's reads,
up to six links. The frame identifies each additional object by `@peer0;`, `@peer1;` and so on,
including its class and the fields read or written. Multiple references to one object share its
identity. The comparer binds these objects before resolving references and watches their writes.
The asker removes all temporary links even when the call fails. It leaves class defaults alone.
These are constructed inputs. They do not establish what a particular saved game contains.
A Boolean argument register may still contain a pointer from an earlier call. The tracer checks
whether the caller wrote the low byte. Otherwise the callee must demonstrably discard the register
and any saved copies before the trace may report the unused slot as `~`.

```
bash tools/native-answers.sh client /var/tmp/linked.tsv --linked --slate "$ARK_DIR/Engine" --application "$ARK_DIR" --batch client-answers/answers/native-linked.tsv
```

With `--linked`, a read or write can also lead to an object already allocated before the call.
After rollback the asker checks the allocation size and its virtual table against the PDB. A known
constructor type must agree with both. Otherwise exactly one complete layout must fit. For a
registered object its class must also agree. The asker repeats the question with that object
named from the start, using `@peerN;` for registered objects and `@indirectN;` with a named
virtual table for other C++ objects. It records the original fields and changes separately.
An ambiguous type, an access across the allocation boundary, unnamed field bytes or a partially
initialized field still stops the question. Each replay can add up to 16 existing objects.

```
bash tools/native-answers.sh client /var/tmp/objects.tsv --components --linked --materials "$ARK_DIR" --null-rhi --slate "$ARK_DIR/Engine" --application "$ARK_DIR" --batch client-answers/answers/native-indirect.tsv
```

Before asking measured questions, the shared harness also warms ARK's one-time guarded local static math and query constants (`FWindowsPlatformMath::InvSqrt`, `VectorNormalizeRotator`, `FTransform::GetRelativeTransform`, `FCollisionObjectQueryParams::IsValidObjectQuery`) and process-wide empty container globals (`FPackageName::TotalConversionMod`, `FPackageName::ActiveMods`, `actorCrossThreadProperties`) by invoking ARK's own real functions and dynamic initializers once at startup. With `--null-rhi`, `native_graphics.py` additionally zero-initializes the single-threaded RHI globals (`GRenderingThread`, `GRHIThread`, `RenderThreadSublistDispatchTask`, `GMinClipZ`, `GRHISupportsRHIThread`) and runs ARK's own dynamic initializers for `GWhiteTexture`, `GWhiteTextureCube`, and `GRenderTargetPool`.

```
ARK_CONTENT="$ARK_DIR/ShooterGame/Content" bash tools/native-answers.sh client /var/tmp/startup.tsv --components --linked --materials "$ARK_DIR" --null-rhi --slate "$ARK_DIR/Engine" --application "$ARK_DIR" --icu --batch client-answers/answers/native-startup.tsv
```

ARK also constructs the engine, game mode, user settings and timer manager. Its own world-context
creation and assignment routines connect the engine to this world and game instance. On the client,
a constructed viewport client points to that same world. The client also runs the text localization
manager's getter and checks that it installed its result in the same zero-initialized slot it read.
The server has no viewport. The comparer tracks
the fields on each object separately. The world alone supplies no renderer, graphics card or operating-system replies.

The offline world has only the game thread. There is no separate rendering or RHI thread.
ARK's own thread tests decide how a caller proceeds. When every attempted input stops at the same
uninitialized global, the asker rolls back the temporary inputs and invokes the emulator's startup
logic. A read inside a named global may run its initializer only within the PDB extent of that global.
This can establish a constant, a static initialization guard or a variable used and set only
by that procedure. A read with no such evidence still fails.

Heap calls go through the emulator's existing allocator. The PDB's FMalloc method declarations must agree
with the live receiver and table slot before the asker records the arguments. An unsupported alignment
or unknown allocation stops the input. If the call grows an array field, its contents, capacity and storage
identity are read while the allocation is still live and compared with the field after rollback.
The same comparison applies when a function reads a container header and writes its elements
without changing the header. A returned object allocated during the call keeps the identity
seen in the trace. Its output includes the virtual table and the initialized fields written,
such as `.object1.IndexBuffer`. The table, allocation size and declared base must agree.
When several types share that table, every compatible layout must describe the same written
fields and values. Unknown stores and partially initialized fields stop the question.
The execution budget bounds the entire call tree. Long serializers keep every nested call
through the final return, including calls beyond the previous limit of 128.

When a Blood native forwards a reference, use host.native_arg_ref(args, source, slot) or
host.native_field_ref(id, field, offset, slot) while preparing the next call. Both return the actual value.
The source index and destination slot start at zero and exclude the receiver. The offset comes from the
field's PDB layout. The watcher carries the source through nested calls and checks the value at dispatch.
Equal copies alone never establish an alias. A changed value or a missing source invalidates the trace.

A void pointer can still have a fixed range of bytes. In a straight-line leaf the asker follows its argument
register through copies and stack slots. If the function addresses one contiguous range at constant offsets,
only that range is initialized. The frame holds its offset and byte values before and after. An indexed access
or a call cannot supply a fixed range this way.

An overloaded name keeps a single sheet. Each signature has its own entry and edges. In the input, ^2 after
the binding selects the second distinct body in ascending (RVA, size, decorated name) order for that build.
The Blood reader removes that selector and calls the implementation by the key Class::Method#2. It never
guesses a short script name for an overload. A missing signature has a %! reason, and #2:entry in the %?
line if another signature answered. Count the name once, and report a match only on the inputs asked.

The frame... column carries a length and pairs of bytes, low byte first, through the existing numeric sheet. An input
starts with its binding, then arguments and .field=value entries separated by |. Values use the script comparer's
notation, including the raw bits of a float. The output starts with the return (- for void), then changes in fields and
reference arguments, then calls in execution order. For a large structure passed by reference, the frame
contains the named fields the emulator saw it read or write. A type with no fields in the frame means the
function never touched the contents of that argument. A reference to a field with no layout stays unanswered. Each >name(...) holds the callee's actual register and stack arguments,
including this and any hidden return buffer. Compiler stack checks run in the original image too. The stack probe
takes its size in RAX. The cookie check must receive the image's own cookie, recorded by symbol only. Both remain in the raw trace and the strict tally. Pointer values name objects and offsets. Fields come from the PDB, and
the constructor or the program's identity constant supplies initial values where available. If a native object
cannot answer as an ordinary instance, the asker also tries its class default. The class points to it before
ARK's constructor runs, with the public and class-default flags set from the PDB. This tests what an unplaced
default can do. It does not establish what a spawned actor does in a level. A failed attempt on each receiver
keeps both reasons. Each input starts with the previous call's writes undone. Blood only receives the input. A PDB exec binding lets it ask the client's actual Blueprint native dispatcher by name and class.
Other methods are missing until a Blood implementation can be called by name. The same answer on every row is a
match on those questions. A missing row is never a match. Keep raw symbols, game files and code local. Publish the
numeric sheets in a separate answers change. Keep diagnostics local. For a new batch, remove the %! lines with
`sed '/^%! /d' /var/tmp/native/answers/batch.tsv > client-answers/answers/native-batch.tsv`. Run the Blood comparer
with the same folder first and check the new sheet with `bun test client-answers/answers.test.ts`.

## Comparing visible effects

The local check and the independent blanked check use the same Blood library in `blood-ark-client/compare`, run by its command-line entry point in `blood-ark-client/compare-cli`.
The independent check gives the client only questions, then sends unequal native frames to the judge in its own
checkout. The client still writes its full trace. The local summary reports both strict matches and matches by
effect across completely answered functions. A changed rule can move that second number without adding code.

Returns and writes are exact. Visible calls keep their order, arguments and pointer aliases. A stack temporary
can move, but two references to one temporary must still refer to one. Script dispatch, imports, unknown calls,
calls with anonymous objects or null pointers, and helpers that might write to the caller stay visible.
Compiler stack checks and calls proven to use only private scratch space may disappear. The anonymous marker
from inlining a shared body can consume only a proven private folded call.

Run `stock-answers/native_effects.py` with the native asker's Python environment to regenerate
`client-answers/private-calls.tsv`. It walks every path through every body behind each observed label,
including overloads, linker aliases and direct callees. It rejects uncertain instructions, unresolved branches,
indirect calls and stores outside the helper's own stack space. No proof transfers from the client to a sky DLL.
The file contains only labels from the published answers. `stock-answers/test_native_effects.py` checks the proof
rules and deliberately corrupts returns, writes, event calls, arguments and imports across the answer sheets.

## Native inputs from the global shader cache

The first global shader map receiver loads the private SM5 cache used by the particle reader. ARK's static
initializers register the types. Its SerializeInline reads the cache through the mesh reader's archive, rewound
whenever a global needs initialization. The map key must agree with the loaded shader's type. The input names
the cache and the return names the actual shader. The engine still checks the shader on lookup. A missing cache,
unregistered type, bad link or write into the map cannot produce a passing lookup. Only names and numeric frames
go in answer sheets. The shader cache and compiled shader bytes stay local.

## To add a family with its own world

Add a `@family` to `client-answers/ask.py`, or a `<subject>_questions.py` beside it (it is found by itself), run `bash tools/client-answers.sh ask <family>`, and add the
family implementation in its own Blood source file. The dispatcher calls each family in name order. The emulator is the server's (`stock-answers/`, `docs/stock-answers.md`): a call or a value
nobody filled in is an error with its name, never a guess. Asking fetches nothing: it needs the client program and its
symbols, which `openark pdb client src <any function>` puts in place. The sky and the clouds are libraries of their
own (trueSKY, `SimulSky_MD.dll` and `SimulClouds_MD.dll`): their families are in `sky_questions.py` and
`clouds_questions.py`, `ask sky [family]` and `ask clouds [family]` ask them, and `bash tools/ark-client-list.sh` puts them
in place. The clouds' calls of trueSKY's maths library run that library's own code (`beside` in `sky_libraries.py`), so a
third one is loaded the same way. Sibling Simul DLL exports registered by `beside` (`beside_handlers`) are kept
direct during measured questions rather than intercepted as external OS calls, `SimulBase_MD`'s zero-initialized
profiling pointers (`profilingInterface`, `gpuProfilingInterface`) are marked initialized, Simul constructors receive
a 12M block budget (allowing `simul::clouds::Environment` to build its atmospheric tables), and `native_outside.py`
handles deterministic ASCII `strcmp`/`_stricmp` with the same bounded, sign-only replay rules as wide comparisons. The game's own sky sequences they are asked with are fetched the first time. Those files never go in git, and neither
do bytes of the game's animations: `packed_keys` makes tracks up in each of ARK's formats. An input called `track...` is
all the numbers that follow, the track's own 32-bit words.

## What a verdict says

`client-answers/verdicts.tsv` (not in git) has a line for each number of each function: how many answers are the same,
differ or could not be asked, and how many of the function's basic blocks the questions went through. A function without
differences is exact on what was asked and no more. `blood run ark-client-list -- match` counts it as exact.
The client-list publication joins exact non-script keys to these figures in a separate `coverage.json`, counting
`basicBlocks` and native frame `entryPlusEdges` independently, not as one total. Reached below total is partial on the
asked inputs, not wrong; conflicting or missing figures are excluded and reported as unknown.

A line whose first word is a package (`/Game/...`) is one of the game's own files, and its second the function whose answers
are about it. That compares one part of the file, not the file: `ark-client-list/parts/` names every
part there is for each kind (when an animation's moments come, how its bones move), with the functions that compare it, or none
when nothing asks it yet. A file is exact only when all its parts were compared; until then the list says "compared in part",
and under the totals how many files each part was compared for. Asking something new of a kind of file adds its function to the row there: kind, a second kind or `-`, the part, and the functions that prove it. The first kind that fits wins, in the order of the file names.

### Outside calls

During a question the import table is shared by every function on both lists. Its private file is
`outside.json` in the stock answers cache. The first run saves the game's emulated thread ID and a sequence of
dice from the existing item questions. These describe the offline world. There is no capture of a player's devices.
An import with no observation, different arguments or an exhausted sequence stops that input and names the missing call.

The import jump and a direct call to its target use the same table. Every query on the sole emulated
game thread sees its recorded ID. This applies only to a single ID matching the live thread global.
For deterministic math, character case and classification the table records the existing emulator's
reply once per argument tuple. Floating inputs and outputs are keyed by their bits, including the
sign of zero. These are the emulator's runtime services. A measurement on another machine could
produce different last bits. A supplied recording takes precedence.

The construction clock and the unpaused world cover the same interval. The performance counter can
replay that one offline observation per question. A different output pointer does not restart the clock.
The random stream is finite too. On the sole game thread a critical section can be entered only if
construction initialized it in the same live allocation. Releasing a lock that is not held, reusing
its address after rollback or returning with the lock held stops the question.

For the deterministic memory operations
memcpy, memmove, memset and strncpy the table records the existing emulator runtime's output on first use in a batch.
For strncpy the source must terminate inside the checked range and the bytes read must not overlap
the destination. Padding after the terminator is irrelevant to the replay key.
It replays only for the same operation, length and source bytes or fill byte. The trace includes argument
identities and lengths. Source and destination contents stay private, and a heap access must stay within
allocated storage. Device and operating system calls still require their own observations.

The same table handles wcsncpy, wcslen, wcsstr, wcsncmp and _wcsnicmp by UTF-16 code unit.
A reply depends on the operation, count and units consumed. A substring match replays as an
offset in the current input. Copies check both extents, refuse overlap and zero-pad short inputs.
Reads stop at the terminator or count, and a comparison stops on the first unequal unit.
The service refuses uninitialized heap reads, operations over 32,768 units and non-ASCII
case folding. The second register and stack trial also changes the magnitude of a nonzero
comparison result while preserving its sign. A change of path or observable effect rejects the input.

Each JSON row has a `name` (DLL!symbol), its argument `types`, `args` in frame notation and an ordered `replies`
array. Each reply has an integer `value` (raw bits for an `xmm` result) and optionally `writes`, triples of argument
index, offset and hex bytes written through the pointer. The cursor starts over for every question. A frame gives
both sides the outside reply as an input starting with ! and checks which calls actually happened, in order.
Blood consumes the recorded dice. A private watch on the host records nested native dispatches with their
receivers and arguments before the called function changes them. Random draws enter the same list when
they happen. The comparison includes their order. Internal Blood calls that never pass through the native host
are not visible to this watch. Services it cannot consume are reported missing. Clock, Steam and graphics
calls still need observations. Keep private observations and any data they may contain off GitHub.
