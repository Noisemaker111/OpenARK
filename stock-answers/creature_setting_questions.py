"""What a creature's settings class (`UPrimalDinoSettings`) makes of it: what it eats and in which order, how it forgets who
fed it, and what each kind of damage does to it. Every settings class of the list is given to the same creature, so an
answer can only differ by the settings; `Rows.reading` notes which of their values ARK's function read."""
import struct

from cooked import class_package
from content_questions import default_object, listed, name_number
from damage_questions import HITS, HURT, SAID, Hit, adjusters, line_of, told_apart
from ground import Ground
from nearby import Nearby
from place_questions import Body
from questions import family
from target_questions import PLAYER_TEAM, cast, wild_team
from world import DINO

KIND = "UPrimalDinoSettings"
WEARER = "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"
EATS, CHOOSES, FORGETS = "APrimalDinoCharacter::ConsumeInventoryFoodItem", "APrimalDinoCharacter::GetBestInventoryFoodItem", "APrimalDinoCharacter::UpdateWakingTame"
FOOD_LISTS = ("FoodEffectivenessMultipliers", "ExtraFoodEffectivenessMultipliers")
HEALTH, FOOD = 0, 4


def all_settings():
    return listed("creature settings", KIND)


def value_of(w, package, field, otherwise):
    return w.cooked.defaults(package).get((field, 0), {"value": otherwise})["value"] or otherwise


def gives(w, item, status):
    """What eating an item adds to a status value, by its cooked list."""
    return next((v.get("BaseAmountToAdd", 0.0) for v in value_of(w, item, "UseItemAddCharacterStatusValues", []) if v.get("StatusValueType", "").endswith("::" + status)), 0.0)


@family("diets", EATS, CHOOSES, FORGETS)
def diets(w, rows):
    """An item of every kind the settings tell apart is eaten; then all of them lie in its bag, and what it takes first,
    second and so on is asked: `tame` as one that sleeps does, by what it is worth to the tame, `eat` as a tame does."""
    a = w.ark
    rows.head(EATS, ["item"], ["food", "health", "affinity"])
    rows.head(CHOOSES, ["how", "nth"], ["item"])
    rows.head(FORGETS, ["affinity", "needed", "seconds"], ["affinity"])
    added = {}

    def adds(a):
        added[a.arg(1) & 0xFF] = a.farg(2)
        return 0

    a.answer("UPrimalCharacterStatusComponent::ModifyCurrentStatusValue", adds)
    for name in ("APrimalDinoCharacter::BPUntamedConsumeFoodItem", "APrimalDinoCharacter::AddDinoToActiveTamingArray", "UPrimalInventoryComponent::InventoryRefresh"):
        a.answer(name, lambda a: 0)
    settings = all_settings()
    w.cooked.read(settings)
    # An item as its settings see it: its class and parents, its groups, and what it gives.
    seen = {p: (set(w.cooked.chain(p)), value_of(w, p, "ExtraItemCategoryFlags", 0), gives(w, p, "Food"), gives(w, p, "Health"), value_of(w, p, "GlobalTameAffinityMultiplier", 1.0),
                value_of(w, p, "MyItemType", ""), value_of(w, p, "MyConsumableType", "")) for p in w.items()}

    def row_for(listed_rows, item):
        parents, groups, *_ = seen[item]
        return next((k for k, r in enumerate(listed_rows) if groups & (r.get("FoodItemCategory") or 0) or class_package(r.get("FoodItemParent") or "") in parents), None)

    def ask(package):
        lists = [value_of(w, package, name, []) for name in FOOD_LISTS]
        kinds = {}
        for item, how in seen.items():
            base = row_for(lists[0], item)
            kinds.setdefault((base, row_for(lists[1], item), *how[2:]) if base is not None else None, item)
        foods = list(kinds.values())
        given = default_object(w, KIND, package)
        dino, status = w.creature(WEARER)
        a.set(dino, DINO, "MyDinoSettingsCDO", given)
        out = a.alloc(16, note="what it is told")
        again = a.between_questions(given)

        def eating():
            for food in foods:
                again()
                added.clear()
                a.write(out, bytes(16))
                a.call(EATS, dino, w.item(food), out, 1, out + 8, 1.0, 0)
                rows.add(EATS, package, [food], [added.get(FOOD, 0.0), added.get(HEALTH, 0.0), a.f32(out)])

        def choosing():
            for how, worth, worst in (("tame", 1, 0), ("eat", 0, 1)):
                again()
                rows.given(f"bag {package}", ",".join(foods))
                bag = w.made("UPrimalInventoryComponent", {})
                a.set(dino, DINO, "MyInventoryComponent", bag)
                left = {w.item(food): food for food in foods}
                inside = a.alloc(8 * len(left), note="what is in it")
                for nth in range(len(left) + 1):
                    a.write(inside, struct.pack(f"<{len(left)}Q", *left))
                    a.set(bag, "UPrimalInventoryComponent", "InventoryItems", struct.pack("<Qii", inside, len(left), len(left)))
                    a.rolls[:] = [0] * 4
                    taken = a.call(CHOOSES, dino, out, worth, 0, 0, worst)
                    rows.add(CHOOSES, package, [how, nth], [name_number(left[taken]) if taken else -1.0])
                    if not taken:
                        break
                    del left[taken]

        def forgetting():
            for has, needs, seconds in ((500.0, 1000.0, 1.0), (500.0, 20000.0, 1.0), (500.0, 1000.0, 0.25)):
                again()
                a.set(status, "UPrimalCharacterStatusComponent", "CurrentStatusValues", 0.0, FOOD)
                a.set(dino, DINO, "CurrentTameAffinity", has)
                a.set(dino, DINO, "RequiredTameAffinity", needs)
                a.call(FORGETS, dino, seconds)
                rows.add(FORGETS, package, [has, needs, seconds], [a.get(dino, DINO, "CurrentTameAffinity")])

        for name, part in ((EATS, eating), (CHOOSES, choosing), (FORGETS, forgetting)):
            with rows.reading(name, package, given, KIND):
                rows.part(name, part)

    rows.each(settings, ask)


@family("hides", HURT)
def hides(w, rows):
    """What is left of 100 damage of each kind the settings tell apart, from everyone they tell apart."""
    a = w.ark
    rows.head(HURT, ["type", "attacker", "attacker_tamed", "tamed", "damage", "same_team", *SAID], ["damage"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    others, as_they_were = cast(w, ground, Nearby(w), ["Player", "Rex"])
    wild_rex = a.get(others["Rex"].who, DINO, "TargetingTeam")
    hit = Hit(w, rows)

    def alone(a):
        a.write(a.arg(1), bytes(16))
        return 0

    a.answer("UVictoryCore::OverlappingActors", alone)
    line = line_of(w, WEARER)

    def ask(package):
        as_they_were()
        start = a.top
        theirs_and_own = adjusters(w, WEARER, package)
        given = default_object(w, KIND, package)
        victim = Body(w, ground, DINO, WEARER)
        w.give_status(victim.who, WEARER)
        a.set(victim.who, DINO, "MyDinoSettingsCDO", given)
        team = wild_team(w, victim.who)
        victim.put(0.0, 0.0, 0.0)
        alone_with_it = a.between_questions(start, as_they_were)

        def of(kind):
            hit.with_type(kind)
            fresh = a.between_questions(start, as_they_were)
            parents, _, marks = hit.types[kind]
            for who, theirs, its in HITS if marks or any(row[2] and row[0] in parents for row in theirs_and_own) else HITS[:1]:
                a.set(victim.who, DINO, "TargetingTeam", PLAYER_TEAM if its else team)
                attacker = others.get(who)
                if who == "Rex":
                    a.set(attacker.who, DINO, "TargetingTeam", PLAYER_TEAM + 1 if theirs else wild_rex)
                left = hit.left(HURT, victim.who, attacker)
                same = int(attacker is not None and a.get(attacker.who, attacker.kind, "TargetingTeam") == a.get(victim.who, DINO, "TargetingTeam"))
                rows.add(HURT, package, [kind, who, theirs, its, 100.0, same, *hit.said()], [left])
                fresh()

        with rows.reading(HURT, package, given, KIND):
            for kind in told_apart(hit.types, theirs_and_own, line):
                rows.part(kind, lambda: of(kind))
                alone_with_it()

    rows.each(all_settings(), ask)
