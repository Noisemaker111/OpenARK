"""Questions about the things the cooked content is made of (engrams, colour sets and so on), for every entry of
`ark-server-list/content.tsv` of a kind: the list itself says whom to ask about.

Each question also notes which values of the thing ARK's function read (`Rows.reading`). Only a value that was read, in
answers that are all the same as ours, is proven; our side loads it from the cooked file with the server's own loader."""
import struct
from pathlib import Path

from cooked import class_package
from questions import family

LIST = Path(__file__).parent.parent / "ark-server-list" / "content.tsv"


def listed(kind, native="", origin="ARK"):
    """Every thing of the list a player can reach, of one kind and, when given, one C++ class."""
    rows = (line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#"))
    return [r[1] for r in rows if r[0] == kind and native in ("", r[2]) and r[3] == origin and not r[4]]


def default_object(w, kind, package):
    """The class default object of a Blueprint, which is all there ever is of such a thing."""
    a = w.ark
    obj = w.made(kind, w.cooked.defaults(package))
    cls = w.blueprint_class(package)
    a.set(obj, kind, "Class", cls)
    a.set(cls, "UClass", "ClassDefaultObject", obj)
    return obj


@family("colours", "UPrimalColorSet::GetRandomColorDefinitionIndex")
def colours(w, rows):
    a, kind, function = w.ark, "UPrimalColorSet", "UPrimalColorSet::GetRandomColorDefinitionIndex"
    rows.head(function, ["part", "level", "rolled"], ["colour"])

    def ask(package):
        props = w.cooked.defaults(package)
        obj = default_object(w, kind, package)
        again = a.between_questions(obj)
        limits = {1}
        for (name, _), prop in props.items():
            if name == "ColorSetDefinitions":
                for field in ("MinLevel", "MaxLevel"):
                    for at in prop["value"].get(field, []):
                        limits |= {int(at), int(at) - 1, int(at) + 1}
        with rows.reading(function, package, obj, kind):
            for part in range(6):
                count = max(1, len(props.get(("ColorSetDefinitions", part), {"value": {}})["value"].get("ColorEntryNames", [])))
                rolls = sorted({0, 32767, *((2 * k + 1) * 32767 // (2 * count) for k in range(count))})
                for level in sorted(x for x in limits if x >= 0):
                    for roll in rolls if level == 1 else rolls[::3]:
                        again()
                        a.rolls[:] = [roll]
                        got = a.call(function, obj, part, level)
                        rows.add(function, package, [part, level, roll], [float(struct.unpack("<i", struct.pack("<I", got & 0xFFFFFFFF))[0])])
    rows.each(listed("creature settings", kind), ask)


@family("engrams", "UPrimalEngramEntry::MeetsEngramRequirements")
def engrams(w, rows):
    a, kind, function = w.ark, "UPrimalEngramEntry", "UPrimalEngramEntry::MeetsEngramRequirements"
    rows.head(function, ["level", "free", "groups", "learned"], ["may"])
    state = a.alloc(a.layouts.size("AShooterPlayerState"), "AShooterPlayerState", zero=False)
    who = a.alloc(a.layouts.size("AShooterCharacter"), "AShooterCharacter", zero=False)
    a.set(who, "AShooterCharacter", "MyCharacterStatusComponent", who)
    has = {"level": 0, "learned": set()}
    a.answer("AShooterPlayerState::GetShooterController", lambda a: who)
    a.answer("AShooterPlayerController::GetPlayerCharacter", lambda a: who)
    a.answer("UPrimalCharacterStatusComponent::GetCharacterLevel", lambda a: has["level"])
    # Which items a survivor has learned is given to both sides.
    a.answer("AShooterPlayerState::HasEngram", lambda a: int(a.class_names.get(a.arg(1)) in has["learned"]))

    def item_of(package):
        return class_package(w.cooked.defaults(package).get(("BluePrintEntry", 0), {"value": ""})["value"] or "")

    def ask(package):
        props = w.cooked.defaults(package)
        value = lambda name, otherwise: props.get((name, 0), {"value": otherwise})["value"]
        sets = [[class_package(e) for e in s.get("EngramEntries", []) if class_package(e)] for s in value("EngramRequirementSets", [])]
        for needed in {e for s in sets for e in s}:
            default_object(w, kind, needed)
        obj = default_object(w, kind, package)
        again = a.between_questions(obj)
        own, points, level = item_of(package), a.get(obj, kind, "RequiredEngramPoints"), a.get(obj, kind, "RequiredCharacterLevel")
        wholes = [[item_of(e) for e in s] for s in sets]
        every = sorted({i for s in wholes for i in s} - {""})
        cases = [(level, points, 0, every), (level - 1, points, 0, every), (level, points - 1, 0, every), (level + 50, points + 500, 0, every),
                 (level, points, 0, [*every, own]), (level, points, 0, [])]
        cases += [(level, points, 0, sorted(set(s) - {""})) for s in wholes]
        cases += [(level, points, 0, sorted(set(s) - {"", gone})) for s in wholes for gone in s if gone]
        # Each kind of map: the groups of engrams that exist on it.
        cases += [(level, points, 1 << bit, every) for bit in range(1, 9)]
        with rows.reading(function, package, obj, kind, marks=("bForceIsTekEngram",)):
            for level_now, free, groups, learned in dict.fromkeys((*c[:3], tuple(c[3])) for c in cases):
                again()
                has.update(level=level_now, learned=set(learned))
                a.set(state, "AShooterPlayerState", "FreeEngramPoints", free)
                a.set(w.settings, "APrimalWorldSettings", "ValidEngramGroupsBitMask", groups)
                got = a.call(function, obj, state, 0, 0) & 0xFF
                rows.add(function, package, [level_now, free, groups, ",".join(learned) or "nothing"], [float(got != 0)])
    rows.each(listed("engram", kind), ask)


@family("buffs", "APrimalBuff::GetBuffType_Implementation")
def buff_types(w, rows):
    """Good, bad or neither, for every buff there is. One whose script says so is asked through its script."""
    a, function = w.ark, "APrimalBuff::GetBuffType_Implementation"
    rows.head(function, ["asked"], ["type"])

    def ask(package):
        w.blueprint_class(package)
        kind = "A" + w.cooked.native(package)
        scripted = w.cooked.defaults(package).get(("bOverrideBuffType", 0), {"value": False})["value"]
        obj = w.thing(kind, package) if scripted else default_object(w, kind, package)
        with rows.reading(function, package, obj, kind, marks=("bOverrideBuffType",)):
            got = a.call(function, obj)
        rows.add(function, package, ["now"], [float(struct.unpack("<i", struct.pack("<I", got & 0xFFFFFFFF))[0])])
    rows.each(listed("buff"), ask)
