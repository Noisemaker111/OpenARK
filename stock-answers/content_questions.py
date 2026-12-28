"""Questions about the things the cooked content is made of (engrams, colour sets and so on), for every entry of
`ark-server-list/content.tsv` of a kind: the list itself says whom to ask about.

Each question also notes which values of the thing ARK's function read (`Rows.reading`). Only a value that was read, in
answers that are all the same as ours, is proven; our side loads it from the cooked file with the server's own loader."""
import struct
from pathlib import Path

from ark_image import Unanswered
from cooked import CONTENT, MODS, class_package, put
from engine_calls import class_of, construct
from questions import dice, family
from world import GAME_DATA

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


ASKED_FOR = "AShooterPlayerState::ServerRequestApplyEngramPoints_Implementation"
UNASKED = "AShooterPlayerState::ServerUnlockEngram"


@family("engrams", "UPrimalEngramEntry::MeetsEngramRequirements", ASKED_FOR, UNASKED)
def engrams(w, rows):
    a, kind, function = w.ark, "UPrimalEngramEntry", "UPrimalEngramEntry::MeetsEngramRequirements"
    rows.head(function, ["level", "free", "groups", "learned"], ["may"])
    rows.head(ASKED_FOR, ["level", "free", "groups", "learned"], ["learned", "left", "given"])
    rows.head(UNASKED, ["free"], ["left"])
    state = w.made("AShooterPlayerState", {})
    who = a.alloc(a.layouts.size("AShooterCharacter"), "AShooterCharacter", zero=False)
    a.set(who, "AShooterCharacter", "MyCharacterStatusComponent", who)
    has = {"level": 0, "learned": set()}
    a.answer("AShooterPlayerState::GetShooterController", lambda a: who)
    a.answer("AShooterPlayerController::GetPlayerCharacter", lambda a: who)
    a.answer("UPrimalCharacterStatusComponent::GetCharacterLevel", lambda a: has["level"])
    # Which items a survivor has learned is given to both sides.
    a.answer("AShooterPlayerState::HasEngram", lambda a: int(a.class_names.get(a.arg(1)) in has["learned"]))
    # The survivor who asks, on the server, whose game data lists the one engram asked about.
    a.set(state, "AShooterPlayerState", "Role", 3)
    a.set(state, "AShooterPlayerState", "MyPlayerData", 0)
    a.set(who, "AShooterCharacter", "MyInventoryComponent", who)
    listed_at = a.alloc(8, note="the list of engrams")
    a.set(w.data, "UPrimalGameData", "EngramBlueprintEntries", struct.pack("<Qii", listed_at, 1, 1))
    given = []
    a.answer("AShooterGameMode::IsEngramClassHidden", lambda a: 0)
    a.answer("AShooterPlayerState::AddEngramBlueprintToPlayerInventory", lambda a: given.append(a.arg(2)))
    for told in ("AShooterPlayerController::ClientNotifyUnlockedEngram", "AShooterPlayerController::ClientPlayLocalSound"):
        a.answer(told, lambda a: None)

    def item_of(package):
        return class_package(w.cooked.defaults(package).get(("BluePrintEntry", 0), {"value": ""})["value"] or "")

    # The engrams there are: those the game data lists, and those each mod's own adds or puts in another's place.
    data = [GAME_DATA, *(f"/Game/Mods/{name}/{file.stem}" for name, folder in MODS.items() for file in (CONTENT / "Mods" / folder).glob("PrimalGameData*.uasset"))]
    there = {class_package(c if isinstance(c, str) else c.get("ToClass", "")).lower() for of in data for (name, _), prop in w.cooked.defaults(of).items()
             if name in ("EngramBlueprintClasses", "AdditionalEngramBlueprintClasses", "Remap_Engrams") for c in prop["value"]}

    def ask(package):
        if package.lower() not in there:
            raise Unanswered("no game data lists it, so nobody can learn it")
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
        if not own:
            return
        a.write(listed_at, struct.pack("<Q", obj))
        item = w.blueprint_class(own)
        know = {name: (at, size) for name, (at, size, *_) in a.layouts.of("AShooterPlayerState")[1].items() if name in ("EngramItemBlueprints", "ServerEngramItemBlueprintsSet")}
        with rows.reading(ASKED_FOR, package, obj, kind, marks=("bCanBeManuallyUnlocked", "bGiveBlueprintToPlayerInventory", "bForceIsTekEngram")):
            for level_now, free, groups, learned in dict.fromkeys((*c[:3], tuple(c[3])) for c in cases[:5]):
                again()
                given.clear()
                has.update(level=level_now, learned=set(learned))
                for at, size in know.values():
                    a.write(state + at, bytes(size))
                a.set(state, "AShooterPlayerState", "FreeEngramPoints", free)
                a.set(w.settings, "APrimalWorldSettings", "ValidEngramGroupsBitMask", groups)
                a.call(ASKED_FOR, state, item)
                knows = a.i32(state + know["EngramItemBlueprints"][0] + 8)
                rows.add(ASKED_FOR, package, [level_now, free, groups, ",".join(learned) or "nothing"],
                         [float(knows > 0), float(a.get(state, "AShooterPlayerState", "FreeEngramPoints")), float(len(given))])
        # A boss gives one unasked, as a console command does. That costs its points too, whether there are any or not.
        with rows.reading(UNASKED, package, obj, kind):
            for free in dict.fromkeys((points + 500, points, points - 1, 0)):
                again()
                has.update(level=level, learned=set())
                for at, size in know.values():
                    a.write(state + at, bytes(size))
                a.set(state, "AShooterPlayerState", "FreeEngramPoints", free)
                a.call(UNASKED, state, item, 1, 1)
                rows.add(UNASKED, package, [free], [float(a.get(state, "AShooterPlayerState", "FreeEngramPoints"))])
    rows.each(listed("engram", kind, mods=True), ask)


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


GIVEN = ["came", "as", "quality", "least_random", "clamp", "blueprint", "ungrindable", "stat_clamps", "quantity"]
INVENTORY = "UPrimalInventoryComponent"


@family("loot", "UPrimalInventoryComponent::GenerateCrateItems")
def loot(w, rows):
    """Everything a crate that holds one set, or one list of sets, puts in itself: which items, how good, which as blueprints.
    What a new item then rolls for itself is `UPrimalItem::InitNewItem`, asked about by itself."""
    a, function = w.ark, "UPrimalInventoryComponent::GenerateCrateItems"
    rows.head(function, ["seed", "sets", "worst", "best", "amount", "even", "nth"], ["count", "order", *GIVEN])
    real = lambda k: struct.unpack("<f", struct.pack("<I", a.arg(k) & 0xFFFFFFFF))[0]
    given, made = [], {}

    def new_item(a):
        """`AddNewItem(Class, Inventory, .., Quality, .., MaxItemDifficultyClamp, .., MinRandomQuality, ..)` without an inventory."""
        cls = a.arg(0)
        if not cls:
            return 0  # An item the game no longer has.
        item = w.copy("UPrimalItem", a.get(cls, "UClass", "ClassDefaultObject"))
        made[item] = [name_number(a.class_names[cls]), real(4), real(11), real(8)]
        return item

    def info(a):
        made["last"] = a.arg(0)
        return a.arg(1)

    def add(a):
        item = made["last"]
        get = lambda field: float(a.get(item, "UPrimalItem", field))
        given.append([1.0, *made[item], get("bIsBlueprint"), get("bForcePreventGrinding"), get("ItemStatClampsMultiplier"), get("ItemQuantity")])
        return 0

    a.notes.append(given)
    a.answer("UActorComponent::GetWorld", lambda a: w.world)
    # The copy sets its two yes-or-no values one at a time in a word of new memory, whose other bits nobody uses.
    marks = a.layouts.field("FSupplyCrateItemEntry", "bForceBlueprint")[0]
    a.hear("??0FSupplyCrateItemEntry@@QEAA@AEBU0@@Z", lambda a: a.write(a.arg(0) + marks, bytes(4)), lambda *_: None)
    a.answer("UPrimalItem::AddNewItem", new_item)
    a.answer("UPrimalItem::ClampStats", lambda a: None)
    a.answer("UPrimalItem::GetItemNetInfo", info)
    a.answer("UPrimalInventoryComponent::AddItem", add)
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer("UVictoryCore::RandInt", lambda a: a.rolls.pop(0) % (a.arg(0) & 0xFFFFFFFF))
    ready = set()

    def sets_of(props, field):
        value = props.get((field, 0), {"value": []})["value"]
        return value if isinstance(value, list) else [value]

    def prepare(sets):
        for one in sets:
            for entry in one.get("ItemEntries", []):
                for item in filter(None, map(class_package, entry.get("Items", []))):
                    if item not in ready:
                        w.cooked.all_here(item)
                        w.default_item(item)
                        ready.add(item)
            if inner := class_package(one.get("ItemSetOverride")):
                w.cooked.all_here(inner)
                prepare(sets_of(w.cooked.defaults(inner), "ItemSet"))
                default_object(w, "UPrimalSupplyCrateItemSet", inner)

    def ask_of(kind, field):
        def ask(package):
            ready.clear()
            props = w.cooked.defaults(package)
            prepare(sets_of(props, field))
            obj = default_object(w, kind, package)
            box = w.made(INVENTORY, {})
            if kind.endswith("Sets"):
                a.set(box, INVENTORY, "ItemSetsOverride", w.blueprint_class(package))
            else:
                name = package.rsplit("/", 1)[1]
                put(a, box, INVENTORY, "ItemSets", 0, [{"ItemSetOverride": f"BlueprintGeneratedClass'{package}.{name}_C'"}])
            again = a.between_questions(obj)
            with rows.reading(function, package, obj, kind):
                for seed in range(1, 13):
                    again()
                    given.clear()
                    made.clear()
                    few = dice(seed * 7919, 4)
                    count, worst, best = 1 + few[0] % 3, [1.0, 0.5, 2.5][few[1] % 3], [1.0, 3.0, 0.75][few[2] % 3]
                    amount, even = [(1.0, 1.0), (1.0, 1.0), (2.5, 1.0), (1.0, 0.5)][few[3] % 4]
                    for name, value in (("MinItemSets", float(count)), ("MaxItemSets", float(count)), ("NumItemSetsPower", 1.0), ("bSetsRandomWithoutReplacement", seed % 2)):
                        a.set(box, INVENTORY, name, value)
                    a.rolls[:] = dice(seed, 30000)
                    a.call(function, box, worst, best, 1, amount, even, 0.0)
                    tell(package, [seed, count, worst, best, amount, even])
        return ask

    def tell(package, inputs):
        """Every item counts, by its place and its class; eight of them are looked at whole."""
        order = float(sum((n + 1) * int(one[1]) for n, one in enumerate(given)) % 1000003)
        for nth in sorted({k * max(len(given) - 1, 0) // 7 for k in range(8)}):
            rows.add(function, package, [*inputs, nth], [float(len(given)), order, *(given[nth] if given else [0.0] * len(GIVEN))])

    def bag_of(package):
        """An inventory that fills itself, by the sets and the numbers of its own class."""
        ready.clear()
        props = w.cooked.defaults(package)
        names = [class_package(props.get((f"{n}Override", 0), {"value": None})["value"]) for n in ("ItemSets", "AdditionalItemSets")]
        lists = [one for n in ("ItemSets", "AdditionalItemSets") for one in sets_of(props, n)]
        if not lists and not any(names):
            return
        prepare(lists)
        for listed_in in filter(None, names):
            w.cooked.all_here(listed_in)
            prepare(sets_of(w.cooked.defaults(listed_in), "ItemSets"))
            default_object(w, "UPrimalSupplyCrateItemSets", listed_in)
        box = default_object(w, INVENTORY, package)
        again = a.between_questions(box)
        with rows.reading(function, package, box, INVENTORY, marks=("bSetsRandomWithoutReplacement",)):
            for seed in range(1, 13):
                again()
                given.clear()
                made.clear()
                few = dice(seed * 7919, 4)
                worst, best = [1.0, 0.5, 2.5][few[1] % 3], [1.0, 3.0, 0.75][few[2] % 3]
                a.rolls[:] = dice(seed, 30000)
                a.call(function, box, worst, best, 1, 1.0, 1.0, 0.0)
                tell(package, [seed, "own", worst, best, 1.0, 1.0])

    try:
        rows.each(listed("loot", "UPrimalSupplyCrateItemSet"), ask_of("UPrimalSupplyCrateItemSet", "ItemSet"))
        rows.each(listed("loot", "UPrimalSupplyCrateItemSets"), ask_of("UPrimalSupplyCrateItemSets", "ItemSets"))
        rows.each(listed("inventory", INVENTORY, mods=True), bag_of)
    finally:
        a.answer("UVictoryCore::RandInt", lambda a: a.rolls.pop(0))


SURVIVOR = "AShooterCharacter"


@family("offers", "AShooterCharacter::ServerRequestHexagonTrade_Implementation")
def offers(w, rows):
    """What asking for an offer of the hexagon store comes to: the hexagons a survivor is left with, and what they are given.
    An offer that asks its own script whether, for how much or what is asked no further than ARK's code goes by itself."""
    a, function, kind = w.ark, "AShooterCharacter::ServerRequestHexagonTrade_Implementation", "UHexagonTradableOption"
    rows.head(function, ["has", "times", "price", "engrams_only"], ["left", "as", "many", "told"])
    who, player, bag, sky = (construct(a, k) for k in (SURVIVOR, "AShooterPlayerController", INVENTORY, "ADayCycleManager"))
    a.set(who, SURVIVOR, "Controller", player)
    a.set(who, SURVIVOR, "Role", 3)
    a.set(player, "AShooterPlayerController", "Pawn", who)
    said = {}

    def give(a):
        said["given"] = [name_number(a.class_names[a.arg(1)]), float(a.arg(2) & 0xFFFFFFFF)]
        return a.arg(2)

    a.answer("APrimalCharacter::GetPrimalCharMovementMode", lambda a: 1)
    a.answer("UPrimalGlobals::GetDayCycleManager", lambda a: sky)
    a.answer("AShooterCharacter::GetPlayerHexagonCount", lambda a: said["has"])
    a.answer("AShooterCharacter::SetPlayerHexagonCount", lambda a: said.update(left=struct.unpack("<i", struct.pack("<I", a.arg(1) & 0xFFFFFFFF))[0]))
    a.answer("AShooterPlayerController::GetPlayerInventory", lambda a: bag)
    a.answer("AShooterPlayerController::ClientServerNotificationSingle", lambda a: said.update(told=1.0))
    a.answer("UPrimalInventoryComponent::IncrementItemTemplateQuantity", give)
    # The game data's own offers follow the map's; the one asked about is the first.
    at, size, *_ = a.layouts.field("UPrimalGameData", "CoreTradableOptions")
    a.write(w.data + at, bytes(size))
    a.set(sky, "ADayCycleManager", "Class", class_of(a, "ADayCycleManager"))

    def ask(package):
        props = w.cooked.defaults(package)
        sells = class_package(props.get(("ItemClass", 0), {"value": ""})["value"])
        if sells:
            w.cooked.all_here(sells)
            w.default_item(sells)
        obj = default_object(w, kind, package)
        put(a, sky, "ADayCycleManager", "GenesisTradableOptions", 0, [f"BlueprintGeneratedClass'{package}.{package.rsplit('/', 1)[1]}_C'"])
        again = a.between_questions(obj)
        cost = props.get(("ItemCost", 0), {"value": 0})["value"]
        most = props.get(("MaxItemPurchaseTimes", 0), {"value": -1})["value"]
        with rows.reading(function, package, obj, kind, marks=("bOverrideTradeAction", "bUseBPAllowedToBePurchased", "bUseBPGetItemCost", "bIsEngramTradeOption")):
            for times in sorted({0, 1, 2, 7, max(most, 1), max(most, 1) + 1, 200000, 200001}):
                for price in (1.0, 0.5, 0.0):
                    for has in sorted({0, *(min(max(int(cost * times * price) - less, 0), 2000000000) for less in (0, 1)), 2000000}):
                        for only in (0, 1):
                            if price != 1.0 and (only or times > 2):
                                continue
                            again()
                            said.clear()
                            said.update(has=has, left=has, told=0.0, given=[0.0, 0.0])
                            a.set(w.state, "AShooterGameState", "HexagonCostMultiplier", price)
                            a.set(w.state, "AShooterGameState", "bHexStoreAllowOnlyEngramTradeOption", only)
                            a.call(function, who, 0, times)
                            rows.add(function, package, [has, times, price, only], [float(said["left"]), *said["given"], said["told"]])
    rows.each(listed("loot", kind), ask)
