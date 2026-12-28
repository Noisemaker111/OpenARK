"""The body: what a second does to a creature's health, stamina, torpor and food, and what each food is worth to a tame."""
from cooked import class_package
from questions import family
from world import DINO, STATUS, TRIBE_TEAM

COMPONENT = "UPrimalCharacterStatusComponent"
UPDATE = "APrimalDinoCharacter::UpdateStatusComponent"
STATE = "FPrimalCharacterStatusStateDefinition"
# (how, tamed, starving, hurt and tired, how grown up).
SCENES = [("awake", 0, 0, 1, 1.0), ("awake", 1, 0, 1, 1.0), ("awake", 1, 0, 0, 1.0), ("asleep", 0, 0, 1, 1.0), ("asleep", 1, 0, 1, 1.0), ("awake", 1, 1, 1, 1.0), ("asleep", 0, 1, 1, 1.0), ("awake", 1, 0, 0, 0.25), ("awake", 1, 1, 0, 0.25), ("waking", 0, 0, 1, 1.0)]
RATES = ["RecoveryRateStatusValue", "TimeToRecoverAfterDecreaseStatusValue", "RecoveryRateIsPercent"]
ONCE = ["BaseFoodConsumptionRate", "ProneWaterFoodConsumptionMultiplier", "KnockedOutTorpidityRecoveryRateMultiplier", "DinoTamedAdultConsumingFoodRateMultiplier", "ExtraFoodConsumptionMultiplier",
        "FoodConsumptionMultiplier", "WakingTameFoodConsumptionRateMultiplier", "StarvationHealthConsumptionRate", "StarvationTorpidityIncreaseRate", "TheMaxTorporIncreasePerBaseLevel",
        "bNoStaminaRecoveryWhenStarving", "BabyDinoConsumingFoodRateMultiplier", "ExtraBabyDinoConsumingFoodRateMultiplier", "BabyDinoStarvationHealthDecreaseRateMultiplier",
        "StaminaRecoveryDecreaseFoodMultiplier", "HealthRecoveryDecreaseFoodMultiplier", "StarvationTorpidityMultuplier", "BabyMaxHealthPercent", "bInfiniteFood", "bInfiniteStats"]
BODY = ["bCanBeTorpid", "bAlwaysSetTamingTeamOnItemAdd", "bTickStatusComponent", "bForceNoCharacterStatusComponentTick"]


def states(w):
    """How the component says it is knocked out or starving: which value, and the threshold it is past."""
    a = w.ark
    kinds, size = a.layouts.enum("EPrimalCharacterStatusState::Type"), a.layouts.size(STATE)
    first = w.data + a.layouts.field("UPrimalGameData", "StatusStateDefinitions")[0]
    return {name: (a.get(first + kinds[name] * size, STATE, "StatusValueType"), a.get(first + kinds[name] * size, STATE, "StatusValueThresholdIndex")) for name in ("KnockedOut", "Starvation")}


@family("status", UPDATE)
def status(w, rows):
    """A second in the life of every creature at level 30: half fed, and at half of everything else or at all of it."""
    a = w.ark
    rows.head(UPDATE, ["how", "tamed", "starving", "hurt", "age", "level", *(f"max.{n}" for n in ("Health", "Stamina", "Torpidity", "Food"))], [f"change.{n}" for n in ("Health", "Stamina", "Torpidity", "Food")])
    known = states(w)
    # What it leaves behind is a thing in the world, not a change to its body.
    a.answer("APrimalDinoCharacter::Poop", lambda a: 0)
    # There is no water here.
    a.answer("APrimalCharacter::IsSubmerged", lambda a: 0)

    def one(package):
        for how, tamed, starving, hurt, age in SCENES:
            dino, status = w.creature(package)
            a.set(a.get(dino, DINO, "Mesh"), "USkeletalMeshComponent", "AnimScriptInstance", 0)
            if (how, tamed, starving, hurt, age) == SCENES[0]:
                said = [f"{f}={','.join(repr(a.get(status, STATUS, f, i)) for i in range(12))}" for f in RATES]
                rows.given(f"body {package}", " ".join([*said, *(f"{f}={a.get(status, STATUS, f)!r}" for f in ONCE), *(f"{f}={a.get(dino, DINO, f)!r}" for f in BODY)]))
            a.set(status, STATUS, "BaseCharacterLevel", 30)
            grown = a.get(status, STATUS, "MaxStatusValues", 2) * (1 + 29 * a.get(status, STATUS, "TheMaxTorporIncreasePerBaseLevel"))
            a.set(status, STATUS, "MaxStatusValues", grown, 2)
            a.set(dino, DINO, "TargetingTeam", TRIBE_TEAM if tamed else 0)
            a.set(dino, DINO, "bIsSleeping", how == "asleep")
            a.set(dino, DINO, "bIsWakingTame", how == "waking")
            a.set(dino, DINO, "bIsBaby", age < 1)
            a.set(dino, DINO, "BabyAge", age)
            # What BeginPlay makes of the component of a creature that can be somebody's: hunger, tiring and the rest are on.
            for bit in ("bRegistered", "bConsumeFoodAutomatically", "bRunningConsumesStamina", "bWalkingConsumesStamina", "bUseStatusSpeedModifiers"):
                a.set(status, STATUS, bit, 1)
            a.set(status, STATUS, "MaxStatusValueToAutoUpdate", 4)
            most = [a.get(status, STATUS, "MaxStatusValues", i) for i in range(12)]
            for i in range(12):
                a.set(status, STATUS, "CurrentStatusValues", most[i] / 2 if hurt or i == 4 else 0.0 if i == 2 else most[i], i)
            if starving:
                a.set(status, STATUS, "CurrentStatusValues", 0.0, 4)
            for name, on in (("KnockedOut", how == "asleep"), ("Starvation", starving)):
                value, threshold = known[name]
                a.set(status, STATUS, "CurrentStatusStates", threshold if on else 0, value)
            a.set(status, STATUS, "LastReplicatedCurrentStatusValuesTime", a.get(w.world, "UWorld", "TimeSeconds"))
            before = [a.get(status, STATUS, "CurrentStatusValues", i) for i in range(12)]
            # The dice only say whether it leaves something behind.
            a.rolls[:] = [16384] * 8
            a.call(UPDATE, dino, 1.0)
            after = [a.get(status, STATUS, "CurrentStatusValues", i) for i in range(12)]
            counted = (0, 1, 2, 4)
            rows.add(UPDATE, package, [how, tamed, starving, hurt, age, 30, *(most[i] for i in counted)], [after[i] - before[i] for i in counted])

    rows.each(w.creatures(), one)


@family("food", "APrimalDinoCharacter::GetAffinityIncreaseForFoodItem")
def food(w, rows):
    """What one unit of each food is worth to a tame, for one creature of every set of food rules."""
    a = w.ark
    rows.head("APrimalDinoCharacter::GetAffinityIncreaseForFoodItem", ["food"], ["affinity"])
    ate = lambda p: next((v.get("BaseAmountToAdd", 0.0) for v in w.cooked.defaults(p).get(("UseItemAddCharacterStatusValues", 0), {"value": []})["value"] if v.get("StatusValueType", "").endswith("::Food")), 0.0)
    foods = [p for p in w.items() if ate(p) > 0]
    eaters = {}
    for p in w.creatures():
        rules = class_package(w.cooked.defaults(p).get(("DinoSettingsClass", 0), {"value": ""})["value"])
        if rules:
            eaters.setdefault(rules, p)
    w.cooked.read(list(eaters))

    def family_of(package):
        while package:
            yield package
            package = w.cooked.parent(package)

    # Rules go by class, family and kind: of the foods no rule names that are alike in all of these, one is asked about.
    named = {class_package(r.get("FoodItemParent") or "") for p in eaters for f in ("FoodEffectivenessMultipliers", "ExtraFoodEffectivenessMultipliers") for r in w.cooked.defaults(p).get((f, 0), {"value": []})["value"]}
    alike = {}
    for p in foods:
        said = w.cooked.defaults(p)
        alike.setdefault(p if p in named else (w.cooked.parent(p), ate(p), *(str(said.get((f, 0))) for f in ("GlobalTameAffinityMultiplier", "ExtraItemCategoryFlags"))), p)
    foods = list(alike.values())
    for p in foods:
        first = w.default_item(p)
        rows.given(f"food {p}", f"{','.join(family_of(p))} food={ate(p)!r} affinity={a.get(first, 'UPrimalItem', 'GlobalTameAffinityMultiplier')!r} kinds={a.get(first, 'UPrimalItem', 'ExtraItemCategoryFlags')}")

    def one(rules):
        dino = w.made(DINO, w.cooked.defaults(eaters[rules]))
        a.set(dino, DINO, "MyDinoSettingsCDO", w.made("UPrimalDinoSettings", w.cooked.defaults(rules)))
        for which in ("FoodEffectivenessMultipliers", "ExtraFoodEffectivenessMultipliers"):
            each = w.cooked.defaults(rules).get((which, 0), {"value": []})["value"]
            rows.given(f"{which} {eaters[rules]}", " ".join(f"{class_package(r.get('FoodItemParent') or '') or '-'},{r.get('FoodItemCategory', 0)},{r.get('FoodEffectivenessMultiplier', 0.0)!r},{r.get('AffinityEffectivenessMultiplier', 0.0)!r},{r.get('AffinityOverride', 0.0)!r}" for r in each))
        for food in foods:
            mark = a.mark()
            rows.add("APrimalDinoCharacter::GetAffinityIncreaseForFoodItem", eaters[rules], [food], [a.call("APrimalDinoCharacter::GetAffinityIncreaseForFoodItem", dino, w.item(food), returns="float")])
            a.release(mark)

    rows.each(list(eaters), one)
