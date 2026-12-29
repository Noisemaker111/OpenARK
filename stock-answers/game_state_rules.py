"""Generate the server's config transfers by running InitGameState on reflected inputs."""
from pathlib import Path
import struct

import ark_image as image
import cooked
import engine_calls
from native_questions import Ask, Program
from native_registry import Functions
from registry import text_functions
from setting_properties import checked_field, ini, registered

MODE, STATE = "AShooterGameMode", "AShooterGameState"
INIT = MODE + "::InitGameState"


def world():
    a = image.Ark()
    text_functions(a)
    a.native_registry = Functions(a)
    engine_calls.name_index(a, "None")
    ask = Ask(Program(a))
    level = ask.level
    # An empty persistent level before any players join, with native game data.
    a.set(level.world, "UWorld", "PlayerControllerList", bytes(a.layouts.field("UWorld", "PlayerControllerList")[1]))
    a.set(level.world, "UWorld", "WorldComposition", 0)
    a.set(level.level, "ULevel", "LevelScriptActor", 0)
    shared = engine_calls.construct(a, "UPrimalGlobals")
    a.set(shared, "UPrimalGlobals", "PrimalGameData", engine_calls.construct(a, "UPrimalGameData"))
    a.set(level.by_type["UShooterEngine"], "UEngine", "GameSingleton", shared)
    return ask


def properties(a):
    props = image.cached("server-setting-properties", registered)
    for key, source in sorted(props.items()):
        if not key.startswith(MODE.lower() + "::") or ini(source)[0] != "Game":
            continue
        target = props.get(STATE.lower() + "::" + key.partition("::")[2])
        if not target or not target["PropertyFlags"] & 32:
            continue
        name, origin = checked_field(a.layouts, MODE, source)
        other, dest = checked_field(a.layouts, STATE, target)
        if name != other or source["ArrayDim"] != 1 or target["ArrayDim"] != 1:
            continue
        src, dst = (p["kind"].removesuffix("Property") for p in (source, target))
        if src == dst == "Array" and all(f[-1].startswith("TArray<FString,") for f in (origin, dest)):
            yield name, src, dst, (["Rex_Character_BP_C", "Dodo_Character_BP_C"], ["Dodo_Character_BP_C"])
        elif src == dst == "Bool":
            yield name, src, dst, (True, False)
        elif src == dst and src in ("Int", "UInt32"):
            yield name, src, dst, (37, 0)
        elif src == "Float" and dst in ("Float", "Int"):
            yield name, src, dst, (3.75, -2.25, 0.0)


def transfers(ask):
    a, actors = ask.a, ask.level.by_type
    mode = actors[MODE]

    def read(owner, name, kind):
        if kind != "Array":
            return a.get(actors[owner], owner, name)
        at = actors[owner] + a.layouts.field(owner, name)[0]
        rows, count = struct.unpack("<Qi", a.read(at, 12))
        return [a.wide(a.u64(rows + j * 16)) for j in range(count)]

    def run(fields):
        ask.budget = 500000
        a.rolls = [16383] * 16
        return a.call(INIT, mode, observe=lambda _: {name: read(STATE, name, dst) for name, _, dst, _ in fields})

    fields = list(properties(a))
    default = run(fields)
    for row in fields:
        name, src, dst, cases = row
        before, client = read(MODE, name, src), read(STATE, name, dst)
        # The active event follows the configured list in the game state.
        tail = default[name] if name == "PreventDinoTameClassNames" else []
        if tail and (before or tail != ["None"]):
            raise ValueError("unexpected active event suffix")
        if (before + tail if src == "Array" else before) != default[name]:
            raise ValueError("not a direct default: " + name)
        try:
            for value in cases:
                cooked.put(a, mode, MODE, name, 0, value)
                observed = run([row])[name]
                expected = value + tail if src == "Array" else int(value) if dst == "Int" else value
                if observed != expected:
                    raise ValueError(f"not a direct copy: {name} {value} -> {observed}")
            yield name, src, dst, before, client
        finally:
            cooked.put(a, mode, MODE, name, 0, before)


# Already held by the spoiling and stack systems, or overridden by DefaultGame.ini.
SEPARATE = {"GlobalSpoilingTimeMultiplier", "ItemStackSizeMultiplier", "VivoxMinDistance"}
KINDS = {"Bool": "Flag", "Int": "Whole", "UInt32": "Unsigned", "Float": "Number", "Array": "Names"}


def generate():
    file = Path(__file__).resolve().parents[1] / "blood-ark-server/game_rules.blood"
    prefix, rest = file.read_text().split("    // Begin generated game-state transfers\n")
    _, suffix = rest.split("    // End generated game-state transfers\n")
    rows = []
    for name, src, dst, initial, client in transfers(world()):
        if name in SEPARATE:
            continue
        if src == "Array" and (initial or client):
            raise ValueError("nonempty class list default: " + name)
        # The mode default and config type come from declared_property at runtime.
        rows.append(f'    mode_rule(mut r, "{name}", .{KINDS[dst]}, {float(client or 0)}f32)')
    if not rows:
        raise ValueError("no game-state transfers")
    file.write_text(prefix + "    // Begin generated game-state transfers\n" + "\n".join(rows)
                    + "\n    // End generated game-state transfers\n" + suffix)
    print(len(rows), "game-state transfers")


if __name__ == "__main__":
    generate()
