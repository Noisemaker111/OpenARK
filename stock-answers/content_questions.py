"""Questions about the things the cooked content is made of (engrams, colour sets and so on), for every entry of
`ark-server-list/content.tsv` of a kind: the list itself says whom to ask about.

Each question also notes which values of the thing ARK's function read (`Rows.reading`). Only a value that was read, in
answers that are all the same as ours, is proven; our side loads it from the cooked file with the server's own loader."""
import struct
from pathlib import Path

from cooked import class_package
from questions import dice, family

LIST = Path(__file__).parent.parent / "ark-server-list" / "content.tsv"


def listed(kind, native, mods=False):
    """Every thing of the list a player can reach, of one kind and C++ class; those of the mods our server runs too, when asked."""
    rows = (line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#"))
    return [r[1] for r in rows if r[0] == kind and r[2] == native and (mods or r[3] == "ARK") and not r[4]]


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


def name_number(text):
    """A class as a number both sides can work out: its name in small letters."""
    n = 0
    for c in text.rsplit("/", 1)[-1].rsplit(".", 1)[-1].lower().removesuffix("_c").encode():
        n = (n * 31 + c) % 1000003
    return float(n)


ENTRY = ["entry", "extent.x", "extent.y", "extent.z", "spread", "water", "deepest", "from_structures", "from_players", "from_tamed", "open_least", "open_most"]
PLACE = [1000.0, 2000.0, 3000.0]
MEMBER = ["came", "x", "y", "z", "as", "forced", "level", "scale", "offset_first", "colours"]


@family("spawns", "ANPCZoneManager::SpawnFromEntries")
def spawns(w, rows):
    """Which entry a zone picks, where it looks for room, and every creature it then spawns. The place itself is given."""
    a, function, kind, zone_kind = w.ark, "ANPCZoneManager::SpawnFromEntries", "UNPCSpawnEntriesContainer", "ANPCZoneManager"
    rows.head(function, ["seed", "wanted", "difficulty", "zone_level", "there", "nth", "at.x", "at.y", "at.z"], ENTRY + MEMBER)
    volume = a.alloc(0x800, note="spawn volume")
    a.write(volume + 0x488, struct.pack("<Q", a.alloc(0x800, note="its box")))
    real = lambda k: struct.unpack("<f", struct.pack("<I", a.arg(k) & 0xFFFFFFFF))[0]
    three = lambda at: list(struct.unpack("<3f", a.read(at, 12)))
    said = {}

    def place(a):
        said["where"] = [float(said["picked"]), *three(a.arg(2)), *(real(k) for k in range(5, 11)), real(12), real(13)]
        a.write(a.arg(3), struct.pack("<3f", *PLACE))
        return 1

    def spawn(a):
        cls, colours = a.arg(1), a.arg(11)
        said["came"].append([1.0, *three(a.arg(2)), name_number(a.class_names[cls]) if cls else 0.0, float(a.arg(3) & 0xFF != 0),
                             float(struct.unpack("<i", struct.pack("<I", a.arg(4) & 0xFFFFFFFF))[0]), real(5), float(a.arg(6) & 0xFF != 0), name_number(a.class_names[colours]) if colours else 0.0])
        return 0

    a.answer("ANPCZoneManager::GetValidSpawnPoint", place)
    a.answer("ANPCZoneManager::SpawnNPC", spawn)
    a.answer("ANPCZoneManager::GetNumberOfClassNPCTouching", lambda a: said["there"].get(a.arg(1), 0))
    a.hear("UVictoryCore::GetWeightedRandomIndex", lambda a: None, lambda _, number, word: said.update(picked=struct.unpack("<i", struct.pack("<I", word & 0xFFFFFFFF))[0]))
    # What the game's own table turns creatures into on every map is asked about by itself: here only the list has its say.
    at, size, *_ = a.layouts.field("UPrimalGameData", "GlobalNPCRandomSpawnClassWeights")
    a.write(w.data + at, bytes(size))

    def ask(package):
        props = w.cooked.defaults(package)
        for prop in props.values():
            if prop["name"] in ("NPCSpawnEntries", "NPCSpawnLimits"):
                for row in prop["value"]:
                    for c in [*row.get("NPCsToSpawn", []), row.get("NPCClass")]:
                        if class_package(c):
                            w.cooked.all_here(class_package(c))
        listing = w.made(kind, props)
        zone = w.made(zone_kind, {})
        for field in ("NPCSpawnEntries", "NPCSpawnLimits"):
            to, size, *_ = a.layouts.field(zone_kind, field)
            a.write(zone + to, a.read(listing + a.layouts.field(kind, field)[0], size))
        link = a.alloc(a.layouts.size("FLinkedZoneSpawnVolumeEntry"), "FLinkedZoneSpawnVolumeEntry")
        a.set(link, "FLinkedZoneSpawnVolumeEntry", "LinkedZoneSpawnVolume", volume)
        a.write(zone + a.layouts.field(zone_kind, "LinkedZoneSpawnVolumeEntries")[0], struct.pack("<Qii", link, 1, 1))
        entries, limits = (props.get((f, 0), {"value": []})["value"] for f in ("NPCSpawnEntries", "NPCSpawnLimits"))
        for row in limits:
            if class_package(row.get("NPCClass")):
                w.default_dino(class_package(row["NPCClass"]))
        for row in entries:
            if row.get("NPCsToSpawn") and class_package(row["NPCsToSpawn"][0]):
                w.default_dino(class_package(row["NPCsToSpawn"][0]))
        nothing = a.alloc(12, note="no place")
        again = a.between_questions(listing)
        with rows.reading(function, package, zone, zone_kind, only=("NPCSpawnEntries", "NPCSpawnLimits")):
            for seed in range(1, 1 + min(16, 4 + len(entries) // 2 + len(limits) // 2)):
                again()
                few = dice(seed * 7919, len(limits) + 3)
                wanted, hard, level = [3, 10, 25, 60][few[0] % 4], [1.0, 5.0, 0.5, 2.5][few[1] % 4], [0, 0, 1, 65][few[2] % 4]
                # A limited creature may fill its share of the zone or lack one.
                there = [k % (2 + wanted // 2) if seed % 3 else 0 for k in few[3:]]
                # A creature limited twice is counted once.
                first = {}
                there = [first.setdefault(class_package(r.get("NPCClass")), n) for r, n in zip(limits, there)]
                said.update(there={w.blueprint_class(class_package(r["NPCClass"])): n for r, n in zip(limits, there) if class_package(r.get("NPCClass"))}, came=[], where=None)
                a.set(zone, zone_kind, "UseDesiredNumberOfNPC", wanted)
                a.set(zone, zone_kind, "ForceOverrideNPCBaseLevel", level)
                a.set(w.mode, "AShooterGameMode", "DifficultyValue", hard)
                a.rolls[:] = dice(seed, 400)
                a.call(function, zone, 0, zone + a.layouts.field(zone_kind, "NPCSpawnEntries")[0], nothing, 0, -1000.0)
                for nth, member in enumerate([*said["came"], [0.0] * len(MEMBER)]):
                    rows.add(function, package, [seed, wanted, hard, level, ",".join(map(str, there)) or "none", nth, *PLACE], (said["where"] or [-1.0] + [0.0] * (len(ENTRY) - 1)) + member)
    rows.each(listed("spawn list", kind), ask)
