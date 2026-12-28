"""What a hit on a tree, a rock, a bush or a body gives, for every harvesting component of the list: ARK takes the whole hit, picks
the rule for that kind of damage, works out how often it gives, and rolls what, how much and for how much experience."""
import struct

from ark_image import single
from content_questions import listed
from cooked import class_package
from questions import dice, family, text_number

KIND = "UPrimalHarvestingComponent"
NODE = "FAttachedInstancedHarvestingElement"
HIT = f"{NODE}::ReceiveComponentDamage"
STATUS = "UPrimalCharacterStatusComponent"
SURVIVOR = "AShooterCharacter"
MARKS = ("bIsSingleUnitHarvest", "bClampResourceHarvestDamage", "bUsableHarvesting")
# What a creature gets out of it for itself, which nobody here is.
HEALS = ("DinoHarvestGiveHealthAmount", "DinoHarvestGiveHealthSpeed", "TamedDinoHarvestGiveHealthMultiplier")
# Kinds of damage asked about everywhere, besides those the component itself names: a fist, a creature, a tool and an arrow.
EVERYWHERE = ("DmgType_Melee_Human", "DmgType_Melee_Dino_Herbivore", "DmgType_Melee_HighStoneDamage", "DmgType_ProjectileArrow")
# How hard each hit is, as a share of all the health there is.
HITS = (0.003, 0.13, 0.42, 1.7)


def passed(a, k):
    """A float handed over past the fourth argument, which is on the stack."""
    return struct.unpack("<f", struct.pack("<I", a.arg(k) & 0xFFFFFFFF))[0]


@family("harvest", HIT)
def harvest(w, rows):
    a = w.ark
    rows.head(HIT, ["by", "damage", "health", "waiting", "waiting_effect", "times", "seed"], ["given", "items", "quantity", "quality", "experience", "health", "waiting", "waiting_effect", "wear"])
    kinds = {p.rsplit("/", 1)[1]: p for native in ("UShooterDamageType", "UDamageType") for p in listed("damage type", native)}
    who = w.made(SURVIVOR, {})
    status = a.alloc(a.layouts.size(STATUS), STATUS)
    a.set(status, STATUS, "bAllowLevelUps", 1)
    bag = w.made("UPrimalInventoryComponent", {})
    for field, value in (("Role", 3), ("MyCharacterStatusComponent", status), ("MyInventoryComponent", bag)):
        a.set(who, SURVIVOR, field, value)
    plain = w.made("UPrimalItem", {})
    ground = w.made("AActor", {})
    # The tool in hand, which gives so many times as much and wears.
    tool = w.made("AShooterWeapon", {})
    more = a.layouts.field("AShooterWeapon", "WeaponConfig")[0] + a.layouts.field("FWeaponData", "HarvestResourceMultiplier")[0]
    got = {}
    a.answer("UPrimalInventoryComponent::GetCharacterStatusComponent", lambda a: status)
    a.answer(f"{STATUS}::AddExperience", lambda a: got.update(experience=single(got["experience"] + a.farg(1))))

    def new_item(a):
        got["offered"] = (a.class_names[a.arg(0)], passed(a, 4))
        return w.copy("UPrimalItem", plain)

    def told(a):
        got["item"] = a.arg(0)
        return a.arg(1)

    def taken(a):
        got["items"].append((*got["offered"], a.get(got["item"], "UPrimalItem", "ItemQuantity")))
        return got["item"]

    a.answer("UPrimalItem::AddNewItem", new_item)
    # How many one stack holds is the item's own, and asked of it elsewhere.
    a.answer("UPrimalItem::GetMaxItemQuantity", lambda a: 1 << 30)
    a.answer("UPrimalItem::GetItemNetInfo", told)
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer("UPrimalInventoryComponent::AddItem", taken)
    a.answer("FNotifyAddPassenger::Broadcast", lambda a: None)
    a.answer(f"{SURVIVOR}::GetCurrentWeapon", lambda a: tool)
    a.answer("AShooterWeapon::CosumeMeleeHitDurability", lambda a: got.update(wear=a.farg(1)))
    a.answer(f"{NODE}::GetWorld", lambda a: w.world)
    # What a script of the component or of the kind of damage changes is asked as that script: here each leaves things as they are.
    a.answer(f"{KIND}::BPRecieveComponentDamage", lambda a: None)
    a.answer(f"{KIND}::BPCustomHarvestResource", lambda a: a.arg(2))
    a.answer("UShooterDamageType::BPAdjustHarvestingDamage", lambda a: a.farg(2))
    a.answer("UShooterDamageType::BPAdjustDamage", lambda a: a.farg(2))

    def ask(package):
        props = w.cooked.defaults(package)
        obj = w.thing(KIND, package)
        a.set(obj, KIND, "World", w.world)
        a.set(obj, KIND, "Outer", ground)
        a.set(obj, KIND, "CachedOwner", ground)
        value = lambda name, otherwise=(): props.get((name, 0), {"value": otherwise})["value"]
        named = [class_package(r.get("DamageTypeParent") or "") for r in value("HarvestDamageTypeEntries")]
        for name in ("HarvestResourceEntries", "BaseHarvestResourceEntries"):
            named += [class_package(t or "") for e in value(name) for t in e.get("DamageTypeEntryValuesOverrides", [])]
        for name in ("HarvestResourceEntries", "BaseHarvestResourceEntries"):
            for e in value(name):
                if item := class_package(e.get("ResourceItem") or ""):
                    w.default_item(item)
        named += [kinds[k] for k in EVERYWHERE if k in kinds]
        full, known = a.get(obj, KIND, "MaxHarvestHealth"), {}
        node = a.alloc(a.layouts.size(NODE), NODE)
        event = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent")
        a.set(node, NODE, "ParentHarvestingComponent", obj)
        a.set(node, NODE, "MaxHarvestHealth", full)
        named = list(dict.fromkeys(n for n in named if n))
        for by in named:
            hurt_by(w, by, known)
        again = a.between_questions(obj)
        with rows.reading(HIT, package, obj, KIND, marks=MARKS, unsaid=HEALS):
            for k, by in enumerate(named):
                left, waiting, effect = full, 0.0, 0.0
                for n, share in enumerate(HITS):
                    again()
                    seed = 1 + n + 7 * k + 101 * (len(package) % 13)
                    a.rolls[:] = dice(seed, 40000)
                    got.update(items=[], experience=0.0, wear=0.0)
                    times = (1.0, 1.0, 2.5)[k % 3]
                    a.write(tool + more, struct.pack("<f", times))
                    a.set(node, NODE, "CurrentHarvestHealth", left)
                    a.set(node, NODE, "HarvestDamageCache", waiting)
                    a.set(node, NODE, "HarvestEffectivenessCache", effect)
                    a.set(event, "FDamageEvent", "DamageTypeClass", w.blueprint_class(by))
                    damage = share * full
                    a.call(HIT, node, damage, event, 0, who)
                    now = [a.get(node, NODE, f) for f in ("CurrentHarvestHealth", "HarvestDamageCache", "HarvestEffectivenessCache")]
                    items = got["items"]
                    rows.add(HIT, package, [by, damage, left, waiting, effect, times, seed],
                             [float(len(items)), text_number("|".join(i[0] for i in items).lower()), float(sum(i[2] for i in items)), float(sum(i[1] for i in items)), got["experience"], *now, got["wear"]])
                    left, waiting, effect = now
                    if left <= 0:
                        break
    rows.each(listed("harvest", KIND), ask)


def hurt_by(w, package, known):
    """The class default of a kind of damage, which is all there is of it."""
    a, cls = w.ark, w.blueprint_class(package)
    if package not in known:
        known[package] = w.thing(w.blueprints.native_class(w.cooked.native(package)), package)
    a.set(cls, "UClass", "ClassDefaultObject", known[package])
