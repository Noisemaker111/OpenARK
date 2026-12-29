"""What every structure is by its class, asked of ARK's own code: the health and the look it starts with, its name, which of
its parts take an item's colours, when it has decayed, whether it may be taken back and as what, what tearing it down
gives, and what is left where one is broken."""
import struct

from ark_image import BASE, Unanswered
from content_questions import LIST
from cooked import class_package
from engine_calls import construct, weak
from item_questions import ITEM
from questions import family, text_number

STRUCTURE, TARGET = "APrimalStructure", "APrimalTargetableActor"
STANDS, NAME, PAINTS = f"{TARGET}::PostInitializeComponents", f"{STRUCTURE}::GetDescriptiveName", f"{STRUCTURE}::ServerRequestUseItemWithActor"
BEGINS, BREAKS, DECAYS = f"{STRUCTURE}::BeginPlay", f"{TARGET}::PlayDying", f"{STRUCTURE}::GetStructureDemolishTime"
FRESH, ALLOWED, TAKEN, TORN = f"{STRUCTURE}::CanPickupStructureFromRecentPlacement", f"{STRUCTURE}::AllowPickupForItem", f"{STRUCTURE}::PickupStructure", f"{STRUCTURE}::Demolish"
SETTINGS, MODE, STATE, HARVEST = "UPrimalStructureSettings", "AShooterGameMode", "AShooterGameState", "UPrimalHarvestingComponent"
PLAYER, BODY, SURVIVOR, BAG = "AShooterPlayerController", "AShooterCharacter", "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest", "UPrimalInventoryComponent"
TEAM = 50000 + 1234567
# Where a structure's list of virtual functions has `AllowPickupForItem`.
MAY_TAKE_UP = 0xC68
PLAIN, SILENT = "UDamageType", "USilentDamageType"


def every_structure():
    """Every structure of the list a player can reach, of whatever C++ class, those of the mods too."""
    rows = (line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#"))
    return [(r[1], r[2]) for r in rows if r[0] == "structure" and r[2].startswith(STRUCTURE) and not r[4]]


@family("structure_is", STANDS, NAME, PAINTS, BEGINS, BREAKS, DECAYS, FRESH, ALLOWED, TAKEN, TORN)
def structure_is(w, rows):
    a = w.ark
    rows.head(STANDS, [], ["health", "most", "settings"])
    rows.head(NAME, [], ["name"])
    rows.head(PAINTS, ["part"], ["colour"])
    rows.head(BEGINS, ["owner"], ["look", "goes"])
    rows.head(BREAKS, ["by"], ["leaves"])
    rows.head(DECAYS, ["times"], ["seconds"])
    rows.head(FRESH, ["how"], ["may"])
    rows.head(ALLOWED, ["how"], ["may"])
    rows.head(TAKEN, ["how"], ["gives", "goes"])
    rows.head(TORN, ["health", "whose"], ["gives", "breaks", "goes"])
    a.set_global("GWorldIsSaveGame", b"\0")
    told = {}
    names = lambda c: a.class_names.get(c, "") if c else ""

    # The engine's part of standing up, and what is asked with the scripts or the ground.
    for name in ("AActor::PostInitializeComponents", "AActor::BeginPlay", f"{STRUCTURE}::ApplyScale", f"{STRUCTURE}::SetLinkedIDs", f"{STRUCTURE}::ApplyLinkedIDs", f"{STRUCTURE}::SetHarvestingActive",
                 f"{STRUCTURE}::BPOnDemolish", f"{STRUCTURE}::BPOnStructurePickup", f"{STRUCTURE}::BPApplyCustomDurabilityOnPickup", "UGameplayStatics::PlaySoundAtLocation", "FItemNetInfo::~FItemNetInfo"):
        a.answer(name, lambda a: None)
    # A script that is asked whether it may be taken says no.
    a.answer(f"{STRUCTURE}::BPAllowPickupGiveItem", lambda a: 0)
    # Who may open one, and who may wake in one, are questions of their own: here they are given.
    now = {"opens": 1, "wakes": 1}
    a.answer_all(r"APrimalStructure\w*::AllowStructureAccess", lambda m: lambda a: now["opens"])
    a.answer("APrimalStructureBed::AllowSpawnForPlayer", lambda a: now["wakes"])
    a.answer("AActor::IsInGameplayWorld", lambda a: 1)
    a.answer(f"{STRUCTURE}::Die", lambda a: told.update(breaks=1.0) or 1)
    a.answer("AActor::Destroy", lambda a: told.update(goes=1.0) or 1)
    a.answer("UVictoryCore::ServerCheckMeshingOnActor", lambda a: 1)  # It is not in one.
    a.answer_all(r"FTimerManager::Internal(?:Set|Clear)Timer\w*", lambda m: lambda a: None)
    a.answer("AShooterGameMode::AreTribesAllied", lambda a: 0)

    def spawned(a):
        told["leaves"] = names(a.arg(1))
        return 0
    a.answer("UWorld::SpawnActor", spawned)

    body, _, _, _ = w.standing(BODY, SURVIVOR)
    bag, player = construct(a, BAG), construct(a, PLAYER)
    a.set(body, BODY, "MyInventoryComponent", bag)
    a.set(body, BODY, "Controller", player)
    a.set(player, PLAYER, "Pawn", body)
    a.set(body, BODY, "LinkedPlayerDataID", 7)
    a.set(player, PLAYER, "TargetingTeam", TEAM)
    a.set(player, PLAYER, "PlayerState", construct(a, "AShooterPlayerState"))
    a.set(body, BODY, "TargetingTeam", TEAM)
    a.answer(f"{PLAYER}::GetPlayerCharacter", lambda a: body)
    a.answer(f"{BAG}::IsAtMaxInventoryItems", lambda a: 0)
    a.answer("APrimalCharacter::PlayAnimEx", lambda a: 0.0)

    def handed(a):
        told["gives"].append((names(a.arg(0)), 1))
        return 0

    def adds(a):
        count = struct.unpack("<i", struct.pack("<I", a.arg(2) & 0xFFFFFFFF))[0]
        if count:
            told["gives"].append((names(a.arg(1)), count))
        return 1
    a.answer("UPrimalItem::AddNewItem", handed)
    a.answer(f"{BAG}::IncrementItemTemplateQuantity", adds)
    a.set(w.world, "UWorld", "GameState", w.state)

    # A loaded brush, whose own colour is the one it paints with.
    paint = construct(a, ITEM)
    a.set(paint, ITEM, "ItemColorID", 11)
    a.set(paint, ITEM, "WeaponTemplate", w.blueprint_class("/Script/x.ShooterWeapon"))
    a.set(paint, ITEM, "UseDecreaseDurability", 1.0)
    a.answer(f"{PLAYER}::AllowTribeGroupPermission", lambda a: 1)
    # Whoever paints stands where it stands.
    a.answer("AActor::GetActorBounds", lambda a: [a.write(a.arg(k), bytes(12)) for k in (2, 3)] and None)
    a.answer("UPrimalItem::AddItemDurability", lambda a: None)
    blow = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent")
    a.write(blow, struct.pack("<Q", BASE + a.by_mangled["??_7FDamageEvent@@6B@"]))
    kinds = {"nothing": 0}
    for how, kind in (("plain", PLAIN), ("silent", SILENT)):
        kinds[how] = w.blueprint_class(f"/Script/x.{kind[1:]}")
        a.set(kinds[how], "UClass", "ClassDefaultObject", w.made(kind, {}))
    shared = a.keep(paint)

    everything = every_structure()
    w.cooked.read([p for p, _ in everything])

    def one(about):
        package, native = about
        defaults = w.cooked.defaults(package)
        said = lambda name: class_package(defaults.get((name, 0), {"value": ""})["value"] or "")
        thing = w.thing(native, package)
        a.set(w.blueprint_class(package), "UClass", "ClassDefaultObject", thing)
        a.set(thing, native, "Role", 3)
        root = a.get(thing, native, "RootComponent")
        if root:
            a.set(root, "USceneComponent", "bIgnoreParentTransformUpdate", 0)
            a.set(root, "USceneComponent", "ComponentToWorld", bytes(48))
        rules = said("StructureSettingsClass")
        if rules:
            first = w.thing(SETTINGS, rules)
            a.set(w.blueprint_class(rules), "UClass", "ClassDefaultObject", first)
            a.set(thing, native, "MyStructureSettingsCDO", first)
        placed_by = said("ConsumesPrimalItem")
        if placed_by:
            w.default_item(placed_by)
            for need in w.cooked.defaults(placed_by).get(("BaseCraftingResourceRequirements", 0), {"value": None})["value"] or []:
                of = class_package((need.get("ResourceItemType") or {}).get("value", "") if isinstance(need.get("ResourceItemType"), dict) else need.get("ResourceItemType") or "")
                if of:
                    w.default_item(of)
        again = a.between_questions(thing, shared)

        def ask(function, inputs, call, marks=(), unsaid=(), by=None):
            def asked():
                again()
                told.clear()
                told.update(gives=[], goes=0.0, leaves="")
                by() if by else None
                with rows.reading(function, package, thing, native, marks=marks, unsaid=("TargetingTeam", *unsaid)):
                    out = call()
                rows.add(function, package, inputs, out)
            rows.part(f"{function.split('::')[1]} {' '.join(map(str, inputs))}", asked)

        def stands():
            a.call(STANDS, thing)
            cdo = a.get(thing, native, "MyStructureSettingsCDO")
            cls = a.u64(cdo + 0x10) if cdo else 0
            return [a.get(thing, native, "Health"), a.get(thing, native, "MaxHealth"), text_number(names(cls).lower())]
        ask(STANDS, [], stands, marks={"bUseHarvestingComponent"}, by=lambda: a.set(thing, native, "MyStructureSettingsCDO", 0))

        def name():
            said = a.alloc(16, note="its name")
            a.call(NAME, thing, said)
            return [text_number(a.wide(a.u64(said)) if a.i32(said + 8) else "")]
        ask(NAME, [], name)

        def painted(part):
            a.call(PAINTS, thing, player, paint, part)
            return [float(a.get(thing, native, "StructureColors", part))]
        for part in range(6):
            ask(PAINTS, [part], lambda: painted(part), marks={"bAllowStructureColors"}, by=lambda: a.set(thing, native, "TargetingTeam", TEAM))

        def begins():
            a.call(BEGINS, thing)
            return [float(a.get(thing, native, "CurrentVariant")), told["goes"]]
        for owner, team in (("nobody", 0), ("tribe", TEAM)):
            ask(BEGINS, [owner], begins, marks={"bPreventDefaultVariant", "bDeprecateStructure"},
                unsaid=("Health", "MaxHealth", "CustomTag", "bIsFenceFoundation", "bIsSPlusStructure", "bAttachToStaticMeshSocket", "bIsFoundation", "bOnlyFoundationIfSnappedToFoundation"), by=lambda: a.set(thing, native, "TargetingTeam", team))

        for how, kind in kinds.items():
            def breaks():
                a.set(blow, "FDamageEvent", "DamageTypeClass", kind)
                a.call(BREAKS, thing, 100.0, blow, 0, 0)
                return [text_number(told["leaves"].lower())]
            ask(BREAKS, [how], breaks, marks={"bIgnoreDestructionEffects", "bDestructionActorTemplateServerOnly"}, unsaid=("DestroyedMesh", "DeathSound", "Variants", "LifeSpanAfterDeath"))

        for times in (1.0, 2.5):
            ask(DECAYS, [times], lambda: [a.call(DECAYS, thing, returns="float")], by=lambda: a.set(w.state, STATE, "PvEStructureDecayPeriodMultiplier", times))

        def fresh(how):
            a.set(thing, native, "MaxHealth", 100.0)
            a.set(thing, native, "Health", 50.0 if how == "damaged" else 100.0)
            a.set(thing, native, "PickupAllowedBeforeNetworkTime", 900.0 if how == "late" else 1010.0)
            a.set(w.state, STATE, "bAlwaysAllowStructurePickup", int(how == "always"))
            a.set(w.state, STATE, "StructurePickupTimeAfterPlacement", 0.0 if how == "never" else 30.0)
        for how in ("fresh", "damaged", "late", "always", "never"):
            ask(FRESH, [how], lambda: [float(a.call(FRESH, thing) & 0xFF)], marks={"bUsesHealth", "bAllowPickingUpStructureAfterPlacement"}, unsaid=("Health", "MaxHealth"), by=lambda: fresh(how))

        def said_gives():
            return text_number("|".join(f"{n.lower()}*{k}" for n, k in told["gives"]))

        def taken(how):
            pick(how)
            a.call(TAKEN, thing, a.call(FRESH, thing) & 0xFF, player)
            return [said_gives(), told["goes"]]

        def pick(how):
            fresh("late" if how in ("old", "shut") else how)
            now.update(opens=how != "shut", wakes=how != "not_theirs")
            if how == "in_use" and native.startswith(f"{STRUCTURE}Seating"):
                a.set(thing, native, "SeatedCharacter", weak(a, body))
            elif how == "in_use":
                a.set(thing, native, "CurrentTrapState", 1)
            a.set(thing, native, "TargetingTeam", TEAM + (how == "others"))
            a.set(thing, native, "OwningPlayerID", a.get(body, BODY, "LinkedPlayerDataID"))
        ways = ["fresh", "old", "damaged", "others", "shut"]
        if native == f"{STRUCTURE}Bed":
            ways.append("not_theirs")
        if native.startswith((f"{STRUCTURE}Seating", f"{STRUCTURE}BearTrap")):
            ways.append("in_use")

        def may():
            # Beds, doors, seats and traps have a function of their own for it.
            mine = a.u64(a.u64(thing) + MAY_TAKE_UP)
            assert a.name_of(mine).endswith("::AllowPickupForItem"), a.name_of(mine)
            return [float(a.call(mine, thing, player) & 0xFF)]
        for how in ways:
            ask(ALLOWED, [how], may, marks={"bPickupGiveItemRequiresAccess", "bUseBPAllowPickupGiveItem", "bAllowPickingUpStructureAfterPlacement", "bUsesHealth"}, unsaid=("Health", "MaxHealth"), by=lambda: pick(how))
        for how in ("fresh", "old"):
            ask(TAKEN, [how], lambda: taken(how), unsaid=("Health", "MaxHealth"))

        def torn():
            a.call(TORN, thing, player, body)
            return [said_gives(), told.get("breaks", 0.0), told["goes"]]

        def hurt(health, whose):
            a.set(thing, native, "MaxHealth", 100.0)
            a.set(thing, native, "Health", health)
            a.set(thing, native, "TargetingTeam", TEAM + (whose == "other"))
        for health, whose in ((100.0, "own"), (37.0, "own"), (100.0, "other")):
            ask(TORN, [health, whose], torn, marks={"bDemolishJustDestroy"}, unsaid=("Health", "MaxHealth"), by=lambda: hurt(health, whose))

    rows.each(everything, one)
