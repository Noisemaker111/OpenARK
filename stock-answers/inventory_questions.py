"""What the inventories of the list put in themselves: their own sets rolled as a creature's death rolls them, and which
inventory a creature leaves when it dies, if any, and how good what is in it may be."""
import struct

from content_questions import GIVEN, LIST, CrateItems, default_object, listed, name_number
from cooked import apply, class_package
from engine_calls import construct
from questions import dice, family

BAG, DINO = "UPrimalInventoryComponent", "APrimalDinoCharacter"
ROLLED, DIES = f"{BAG}::GenerateCrateItems", f"{DINO}::PlayDying"
SETS = ("ItemSets", "AdditionalItemSets")
# A death hands over one number twice; the others are what the switches of a crate can ask for.
QUALITIES = ((1.0, 1.0), (1.5, 1.5), (4.75, 4.75), (0.5, 3.0))


@family("bags", ROLLED)
def bags(w, rows):
    """Asked like `loot`, with 0 for how many sets: as many, how and from which its own class says."""
    a = w.ark
    rows.head(ROLLED, ["seed", "sets", "worst", "best", "amount", "even", "nth"], ["count", "order", *GIVEN])
    crate = CrateItems(w)

    def ask(package):
        props = w.cooked.defaults(package)
        if not any(crate.sets_of(props, field) for field in SETS) and not props.get(("ItemSetsOverride", 0)):
            return
        crate.ready.clear()
        for field in SETS:
            crate.prepare(crate.sets_of(props, field))
        if instead := class_package(props.get(("ItemSetsOverride", 0), {"value": ""})["value"] or ""):
            crate.prepare(crate.sets_of(w.cooked.defaults(instead), "ItemSets"))
            default_object(w, "UPrimalSupplyCrateItemSets", instead)
        obj = default_object(w, BAG, package)
        again = a.between_questions(obj)
        with rows.reading(ROLLED, package, obj, BAG, marks=("bSetsRandomWithoutReplacement",)):
            for seed in range(1, 17):
                again()
                crate.fresh()
                worst, best = QUALITIES[seed % 4]
                a.rolls[:] = dice(seed, 30000)
                a.call(ROLLED, obj, worst, best, 1, 1.0, 1.0, 0.0)
                for nth, got in crate.answers():
                    rows.add(ROLLED, package, [seed, 0, worst, best, 1.0, 1.0, nth], got)

    try:
        for native in (BAG, f"{BAG}_Static"):
            rows.each(listed("inventory", native, mods=True), ask)
    finally:
        crate.done()


# Where `PlayDying` asks whether the creature has an inventory already, and where it goes on once it has one: between them it
# rolls whether there is one, picks its class, makes it and has it filled. The creature lies at 0x2e30 of its stack.
OF_DEATH = ("DeathInventoryTemplates", "DeathInventoryChanceToUse", "DeathInventoryQualityPerLevelMultiplier")
LOOT_FROM, LOOT_TO, SELF = 0x1405F8C85, 0x1405F8F58, 0x2E30


@family("deaths", DIES)
def deaths(w, rows):
    a, says = w.ark, {}
    rows.head(DIES, ["seed", "levels_gained"], ["filled", "as", "worst", "best"])
    bag = construct(a, BAG)
    a.answer("ConstructObject<UGeneratorModule>", lambda a: says.update(made=a.arg(0)) or bag)
    for told in ("AActor::AddOwnedComponent", "UActorComponent::RegisterComponent", f"{BAG}::InitializeInventory", "UPrimalCharacterStatusComponent::UpdateWeightStat"):
        a.answer(told, lambda a: None)
    a.answer(ROLLED, lambda a: says.update(filled=[1.0, name_number(a.class_names[says["made"]]), a.farg(1), a.farg(2)]) or 1)
    natives = sorted({line.split("\t")[2] for line in LIST.open() if line.startswith("creature\t")})

    # One body wears what each class says of its death: nothing else of it is asked.
    dino, status = w.creature("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP")
    plain = w.made(DINO, {})

    def ask(package):
        props = {(name, k): p for (name, k), p in w.cooked.defaults(package).items() if name in OF_DEATH}
        tables = props.get((OF_DEATH[0], 0), {"value": None})["value"] or {}
        for name in OF_DEATH:
            at, size, *_ = a.layouts.field(DINO, name)
            a.write(dino + at, a.read(plain + at, size))
        apply(a, dino, DINO, props)
        a.set(dino, DINO, "MyInventoryComponent", 0)
        # The table names Blueprints, of which only the class each makes matters.
        made = []
        for name in map(class_package, tables.get("AssociatedObjects", [])):
            one = construct(a, "UBlueprint")
            a.set(one, "UBlueprint", "GeneratedClass", w.blueprint_class(name))
            made.append(one)
        held = a.alloc(8 * max(len(made), 1), note="its death inventories")
        a.write(held, struct.pack(f"<{len(made)}Q", *made))
        at = dino + a.layouts.field(DINO, OF_DEATH[0])[0] + a.layouts.field("FWeightedObjectList", "AssociatedObjects")[0]
        a.write(at, struct.pack("<Qii", held if made else 0, len(made), len(made)))
        again = a.between_questions(dino)
        with rows.reading(DIES, package, dino, DINO, only=OF_DEATH):
            for seed in range(1, 13):
                again()
                says.clear()
                gained = (0, 7, 73)[seed % 3]
                a.set(status, "UPrimalCharacterStatusComponent", "ExtraCharacterLevel", gained)
                a.rolls[:] = dice(seed, 4)
                a.stretch(DIES, LOOT_FROM, LOOT_TO, {SELF: dino})
                rows.add(DIES, package, [seed, gained], says.get("filled", [0.0] * 4))

    creatures = [listed("creature", native, mods=True) for native in natives]
    w.cooked.read([p for some in creatures for p in some[::rows.some]])
    for some in creatures:
        rows.each(some, ask)
