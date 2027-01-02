"""One world for ARK's functions to run in: the game mode, the game's data and creatures, survivors and items, each made
by its own C++ constructor and given its cooked values."""
import re
import struct

from ark_image import BASE, Ark, Unanswered, UnmadeDefault
from blueprints import Blueprints
from cooked import CONTENT, Cooked, FROM_FILE, REFERENCE, apply, asset, class_package, package_file, put
from engine_calls import class_of, construct, engine_settings, has_interfaces, name_bytes, name_said, register

STATUS = "UPrimalCharacterStatusComponent"
DINO = "APrimalDinoCharacter"
GAME_DATA = "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP"
# A tamed creature's team is a tribe's or a survivor's own, which start here.
TRIBE_TEAM = 50000 + 1234567

STAT_NAMES = ["Health", "Stamina", "Torpidity", "Oxygen", "Food", "Water", "Temperature", "Weight", "MeleeDamageMultiplier", "SpeedMultiplier", "TemperatureFortitude", "CraftingSpeedMultiplier"]


def make_level(a, world, *, zero=True):
    level = a.alloc(a.layouts.size("ULevel"), "ULevel", zero=zero)
    a.set(level, "ULevel", "OwningWorld", world)
    a.set(level, "ULevel", "ObjectFlags", 0)
    a.set(level, "ULevel", "Outer", world)
    a.set_global("GWorld", struct.pack("<Q", world))
    return level


def set_world_time(a, world):
    """The shared offline world is a thousand seconds old, ticking 30 times a second."""
    for field, value in (("TimeSeconds", 1000.0), ("DeltaTimeSeconds", 1 / 30)):
        a.set(world, "UWorld", field, value)
    a.set(world, "UWorld", "FrameCounter", 30000)
    a.set_global("GFrameCounter", struct.pack("<Q", 30000))


def first_actor(a, level, settings):
    first = a.alloc(8, note="the actors of the level")
    a.write(first, struct.pack("<Q", settings))
    a.set(level, "ULevel", "Actors", struct.pack("<Qii", first, 1, 1))


def make_timers(a, world):
    timers = a.alloc(a.layouts.size("FTimerManager"), "FTimerManager")
    a.call("??0FTimerManager@@QEAA@XZ", timers)
    a.set(world, "UWorld", "TimerManager", timers)
    # UWorld constructs the embedded manager on zeroed UObject storage.
    # Its two sets need the constructor's free lists before the first actor tick.
    delays = world + a.layouts.field("UWorld", "LatentActionManager")[0]
    a.write(delays, bytes(a.layouts.size("FLatentActionManager")))
    a.call("??0FLatentActionManager@@QEAA@XZ", delays)
    return timers


class World:
    def __init__(self):
        a = self.ark = Ark()
        map_path = "/Game/Maps/TheIslandSubMaps/TheIsland"
        self.cooked, self.linked, self.tagged = Cooked(), set(), set()
        self.cooked_templates = {}
        self._building_construction = set()
        self._prepared_classes = set()
        self._cdo_building = set()
        a.make_construction = self.make_construction
        a.copy_cooked_part = self.copy_cooked_part
        a.make_default = self.make_default
        a.blueprint_class = self.blueprint_class
        self.blueprints = Blueprints(self)
        a.load_asset = self.loaded
        # What anything without its own material is drawn with: things to point at, since a server draws nothing.
        # Set before the game's data is laid on, since constructing a material reads what these default materials are.
        a.set_global("GDefaultMaterials", struct.pack("<4Q", *(asset(a, f"Material'/Engine/EngineMaterials/default {k}'") for k in range(4))))
        self.cooked.read([GAME_DATA])
        self.data = construct(a, "UPrimalGameData")
        apply(a, self.data, "UPrimalGameData", self.cooked.defaults(GAME_DATA))
        shared = a.alloc(a.layouts.size("UPrimalGlobals"), "UPrimalGlobals")
        a.set(shared, "UPrimalGlobals", "PrimalGameData", self.data)
        a.set(shared, "UPrimalGlobals", "PrimalGameDataOverride", 0)
        engine = a.alloc(a.layouts.size("UEngine"), "UEngine", zero=False)
        a.set(engine, "UEngine", "GameSingleton", shared)
        # A dedicated server shows no game and plays no sound.
        a.write(engine, struct.pack("<Q", BASE + a.by_mangled["??_7UShooterEngine@@6BUObject@@@"]))
        a.set(engine, "UEngine", "AudioDevice", 0)
        a.set(engine, "UEngine", "bUseSound", 0)
        a.set(engine, "UEngine", "ActiveMatinee", bytes(8))
        a.set(engine, "UEngine", "GameViewport", 0)
        a.set(engine, "UEngine", "DefaultDiffuseTexture", asset(a, "Texture2D'/Engine/EngineResources/DefaultTexture.DefaultTexture'"))
        a.set_global("GEngine", struct.pack("<Q", engine))
        # What a player chose on their own screen: a server has what the constructor leaves.
        a.set(engine, "UEngine", "GameUserSettings", construct(a, "UShooterGameUserSettings"))
        # A server nobody changed a setting of: the numbers the game mode's own constructor sets.
        self.mode = construct(a, "AShooterGameMode")
        # Nor is there a line in its settings files, so whoever asks for one keeps what they had.
        a.set_global("GConfig", struct.pack("<Q", a.alloc(8, note="the settings files")))
        a.set_global("GGameUserSettingsIni", bytes(16))
        for kind in ("Float", "Int", "Bool", "String", "Array"):
            a.answer(f"FConfigCacheIni::Get{kind}", lambda a: 0)
        a.set_global("GIsOfficialServer", b"\0")
        a.set_global("GIsGarbageCollecting", b"\0")
        a.set_global("GIsUnloadingWorld", b"\0")
        a.set_global("GUpdateStencilInfo", b"\0")
        a.make_new, a.is_actor = self.new, self.is_actor
        a.answer("UClass::GetDefaultObject", self._default_object)
        a.set_global("Internal::GObjInitialized", b"\1")
        a.set_global("ObjectRestoreAfterInitProps", bytes(8))
        a.set_global("`IPlatformFeaturesModule::Get'::`2'::StaticModule", bytes(8))
        a.set_global("`IPlatformFeaturesModule::GetSaveGameSystem'::`2'::`local static guard'", bytes(8))
        a.answer("FGenericSaveGameSystem::DoesSaveGameExist", lambda a: 0)
        a.answer("FGenericSaveGameSystem::LoadGame", lambda a: 0)
        a.answer("FGenericSaveGameSystem::SaveGame", lambda a: 0)
        a.set_global("GuidAnnotation", bytes(0xc0))
        transient = a.alloc(a.layouts.size("UPackage"), "UPackage", note="Transient")
        a.set(transient, "UObject", "Class", class_of(a, "UPackage"))
        a.set_global("GObjTransientPkg", struct.pack("<Q", transient))
        a.set_global("GUObjectAllocator", bytes(a.layouts.size("FUObjectAllocator")))
        # Minimal Slate singletons so UUserWidget::RemoveFromViewport / AddToViewport don't dereference null globals.
        slate_ref = a.alloc(24, note="slate shared ref controller")
        a.write(slate_ref, struct.pack("<iiQQ", 1, 1, 0, 0))
        null_widget = a.alloc(max(a.layouts.size("SNullWidget") if a.layouts.known("SNullWidget") else 0x200, 0x200), note="SNullWidget")
        a.set_global("SNullWidget::NullWidget", struct.pack("<QQ", null_widget, slate_ref))
        slate_app = a.alloc(max(a.layouts.size("FSlateApplication") if a.layouts.known("FSlateApplication") else 0x600, 0x600), note="FSlateApplication")
        a.set_global("FSlateApplication::CurrentApplication", struct.pack("<QQ", slate_app, slate_ref))
        # UObject::execLet assigns through None into a static zero-initialized scratch buffer
        # (`lea rax, [rip+disp32]`), only zeroing its first 16 bytes; zero the whole buffer
        # so struct copy ops (FSlateBrush, FSlateColor, FProgressBarStyle) never read unfilled .bss.
        let_rva, let_size, *_ = a.by_name["UObject::execLet"][0]
        let_code = a.read(BASE + let_rva, let_size)
        let_pos = let_code.rfind(b"\x48\x8d\x05")
        if let_pos >= 0:
            a.write(BASE + let_rva + let_pos + 7 + struct.unpack_from("<i", let_code, let_pos + 3)[0], bytes(1024))
        # What the game mode's start reads when no settings line names another.
        a.set_global("APrimalStructure::MaxStructuresToProcess", struct.pack("<i", 5000))
        # A loaded world belongs to its map package. GObjTransientPkg remains separate for unsaved objects.
        self.map_package = a.alloc(a.layouts.size("UPackage"), "UPackage", note=map_path)
        a.set(self.map_package, "UObject", "Class", class_of(a, "UPackage"))
        a.set(self.map_package, "UObject", "Name", name_bytes(a, map_path))
        self.world = a.alloc(a.layouts.size("UWorld"), "UWorld")
        a.set(self.world, "UObject", "Name", name_bytes(a, map_path.rsplit("/", 1)[-1]))
        a.set(self.world, "UWorld", "AuthorityGameMode", self.mode)
        a.write(self.world, struct.pack("<Q", BASE + a.by_mangled["??_7UWorld@@6BUObject@@@"]))
        # The part of the map every actor is in.
        self.level = make_level(a, self.world)
        # The switch translators test a build with, off unless the server is started with it.
        a.set_global("GTestLocalization", b"\0\0\0\0")
        # What translates is there before anybody asks, and has nothing to do: the server speaks English.
        a.set(a.call("FTextLocalizationManager::Get"), "FTextLocalizationManager", "bIsEnglish", 1)
        self.state = construct(a, "AShooterGameState")
        a.set(self.world, "UWorld", "GameState", self.state)
        a.set(self.world, "UWorld", "Class", class_of(a, "UWorld"))
        register(a, self.world)
        # Nobody is connected, so there is nobody to tell what a script tells the players.
        a.set(self.world, "UWorld", "NetDriver", 0)
        self.engine = engine
        self.viewport = construct(a, "UShooterGameViewportClient")
        a.set(self.viewport, "UGameViewportClient", "World", self.world)
        set_world_time(a, self.world)
        a.set(self.world, "UWorld", "bActorsInitialized", 1)
        a.set(self.world, "UWorld", "bBegunPlay", 1)
        a.set(self.world, "UWorld", "ParameterCollectionInstances", bytes(16))
        for field, value in (("Outer", self.map_package), ("ObjectFlags", 0), ("bIsRunningConstructionScript", 0), ("bStartup", 0), ("OnActorSpawned", bytes(a.layouts.field("UWorld", "OnActorSpawned")[1]))):
            a.set(self.world, "UWorld", field, value)
        # The game around the map, before a day has begun in it.
        a.set(self.world, "UWorld", "OwningGameInstance", construct(a, "UShooterGameInstance"))
        a.set(self.world, "UWorld", "PersistentLevel", self.level)
        a.set(self.world, "UWorld", "CurrentLevel", self.level)
        a.set(self.world, "UWorld", "WorldType", 1)  # a game's
        # The trees everything is looked up in by where it stands, empty.
        for field, of in (("InternalPrimitiveOctree", "UPrimitiveComponent *,FInternalPrimitiveOctreeSemantics"), ("InternalActorComponentOctree", "UActorComponent *,FInternalActorCompOctreeSemantics")):
            self._tree(field, 0, of)
        for k in range(19):
            self._tree("InternalSpecializedPrimitiveOctree", k, "UPrimitiveComponent *,FInternalPrimitiveOctreeSemantics")
        # What waits: timers and the scripts' own delays, none so far.
        make_timers(a, self.world)
        # The settings a map starts from. A map's own changes to them are not in any class.
        self.settings = construct(a, "APrimalWorldSettings")
        # The air of the whole map, which the world makes for itself where no volume says otherwise.
        self.physics = construct(a, "ADefaultPhysicsVolume")
        a.set(self.physics, "AActor", "Outer", self.level)
        a.set(self.world, "UWorld", "DefaultPhysicsVolume", self.physics)
        # A level's first actor is its settings.
        first_actor(a, self.level, self.settings)
        # What the server tells players the time is: its own.
        a.set(self.state, "AShooterGameState", "NetworkTime", 1000.0)
        for name in ("UWorld::GetWorldSettings", "AActor::GetWorldSettings"):
            a.answer(name, lambda a: self.settings)
        for name in ("AActor::ForceNetUpdate", "UPrimalCharacterStatusComponent::NetSyncMaxStatusValues", "UPrimalCharacterStatusComponent::ServerSyncReplicatedValues"):
            a.answer(name, lambda a: None)
        a.answer("AActor::ForceReplicateNow", self._replicated)
        a.answer("StaticLoadObject", self._load)
        # What is shown to a player belongs to the one world there is.
        a.answer("UUserWidget::GetWorld", lambda a: self.world)
        engine_settings(a)
        # Nobody plays at the server itself.
        a.answer_all("UEngine::GetFirstGamePlayer", lambda m: lambda a: 0)
        a.answer("UShooterGameViewportClient::GetGameWorld", lambda a: self.world)
        a.answer("AActor::GetWorld", lambda a: self.world)
        a.answer("UEngine::GetWorldFromContextObject", lambda a: self.world)
        a.answer("UVictoryCore::RandInt", lambda a: a.rolls.pop(0))
        a.answer("UObjectBaseUtility::GetName", self._name)
        # An item's number in the world decides nothing about it.
        a.answer("UPrimalItem::GenerateItemID", lambda a: None)

    def _replicated(self, a):
        """`ForceReplicateNow`: who is connected is told at once. Nobody is, so all that stays is when."""
        this = a.arg(0)
        if a.get(this, "AActor", "bReplicates"):
            a.set(this, "AActor", "LastActorForceReplicationTime", 1000.0)

    def _load(self, a):
        """`StaticLoadObject(Class, Outer, Name, …)` of a Blueprint or its class by path. A server has its files, so one that is not on
        this machine is an error, not nothing."""
        wanted, path = a.class_names[a.arg(0)], a.wide(a.arg(2))
        path = re.sub(r"^\w+'|'$", "", path)
        if not path:
            return 0
        package, _, name = path.partition(".")
        if wanted not in ("UBlueprint", "UClass", "UBlueprintGeneratedClass") or not package.startswith("/Game/") or not package_file(package).exists():
            raise Unanswered(f"{path} is loaded by name")
        whole = package.rsplit("/", 1)[-1]
        if wanted != "UBlueprint":
            return self.blueprint_class(package) if name.lower() == f"{whole}_C".lower() else 0
        if name and name.lower() != whole.lower():
            return 0
        made = a.alloc(a.layouts.size("UBlueprint"), "UBlueprint", note=f"the Blueprint {package}", zero=False)
        a.set(made, "UBlueprint", "Class", class_of(a, "UBlueprint"))
        a.set(made, "UBlueprint", "ObjectFlags", 0)
        a.set(made, "UBlueprint", "GeneratedClass", self.blueprint_class(package))
        return made

    def _tree(self, field, k, of):
        a = self.ark
        tree = a.alloc(a.layouts.size(f"TOctree<{of}>"), f"TOctree<{of}>")
        middle = a.alloc(12, note="the middle of the world")
        a.write(middle, bytes(12))
        # The general octree uses the component's first element id; each specialized one names its slot after it.
        bucket = 0 if field == "InternalPrimitiveOctree" else k + 1
        a.call(f"TOctree<{of}>::TOctree<{of}>", tree, middle, 2097152.0, bucket)
        a.write(self.world + a.layouts.field("UWorld", field)[0] + 8 * k, struct.pack("<Q", tree))

    def _name(self, a):
        """`GetName(Answer)`: the map's for the world, which some items look different on; a thing's begins with its class's."""
        obj = a.arg(0)
        if obj in a.class_names:
            name = a.class_names[obj]
            return self._text(a, name.rsplit("/", 1)[-1] + "_C" if "/" in name else name[1:])
        if obj in (self.world, self.map_package):
            return self._text(a, name_said(a, obj + a.layouts.field("UObject", "Name")[0]))
        cls = a.class_names.get(a.u64(obj + 0x10), "")
        text = cls.rsplit("/", 1)[-1] + ("_C_1" if cls.startswith("/Game/") else "_1")
        return self._text(a, text)

    def _text(self, a, text):
        chars = a.alloc(2 * len(text) + 2, note="text")
        a.write(chars, text.encode("utf-16-le") + b"\0\0")
        a.write(a.arg(1), struct.pack("<Qii", chars, len(text) + 1, len(text) + 1))
        return a.arg(1)

    def creatures(self):
        """Every creature Blueprint in the content with a status component of its own."""
        if not hasattr(self, "_creatures"):
            packages = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("*_Character_BP*.uasset"))
            self.cooked.read(packages)
            self.cooked.read([found for p in packages for found, _ in self.cooked.status_built(p)])
            names = {}
            for p in packages:
                if self.cooked.native(p) == "PrimalDinoCharacter" and self.cooked.status_part(p)[0]:
                    names.setdefault(p.rsplit("/", 1)[1], p)
            self._creatures = list(names.values())
        return self._creatures

    def items(self):
        """Every item Blueprint in the content whose C++ class is the plain item."""
        packages = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("PrimalItem*.uasset"))
        self.cooked.read(packages)
        return [p for p in packages if self.cooked.native(p) == "PrimalItem"]

    def structures(self):
        """Every structure an item builds."""
        items = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("PrimalItemStructure*.uasset"))
        self.cooked.read(items)
        built = {class_package(self.cooked.defaults(p).get(("StructureToBuild", 0), {"value": ""})["value"] or "") for p in items if self.cooked.native(p)}
        self.cooked.read(sorted(built - {""}))
        return sorted(built - {""})

    def item(self, package):
        """One item of a class, as `NewObject` leaves it: the class's own values and nothing rolled."""
        a = self.ark
        kind = self.blueprint_class(package)
        first = self.default_item(package)
        item = self.copy(self.item_kind(package), first)
        a.set(item, "UPrimalItem", "Class", kind)
        return item

    def default_item(self, package):
        """The class default object of an item class, which other items' functions read (a recipe's ingredients)."""
        a = self.ark
        kind = self.blueprint_class(package)
        first = self.made(self.item_kind(package), self.cooked.defaults(package))
        a.set(first, "UPrimalItem", "Class", kind)
        a.set(kind, "UClass", "ClassDefaultObject", first)
        return first

    def item_kind(self, package):
        """The C++ class an item is of: most are plain items, a dye, a radio and a guided missile have functions of their own."""
        self.cooked.read([package])
        return "U" + (self.cooked.native(package) or "PrimalItem")

    def default_dino(self, package):
        """The class default object of a creature, as far as others ask it for its name tag."""
        a, kind = self.ark, self.blueprint_class(package)
        if package not in self.tagged:
            obj = a.alloc(a.layouts.size(DINO), DINO, f"default {package}", zero=False, keep=True)
            tag = self.cooked.defaults(package).get(("DinoNameTag", 0))
            put(a, obj, DINO, "DinoNameTag", 0, tag["value"] if tag else "None")
            a.set(kind, "UClass", "ClassDefaultObject", obj)
            self.tagged.add(package)

    def blueprint_class(self, package):
        """The class of a Blueprint, with its parents up to the C++ class it extends."""
        a = self.ark
        if "/Script/" in package:
            name = re.search(r"/Script/\w+\.(\w+)", package)[1]
            return class_of(a, next(letter + name for letter in "UA" if a.layouts.known(letter + name)))
        if package in self.linked:
            return a.classes[package]
        self.linked.add(package)
        self.cooked.read([package])
        parent = self.cooked.parent(package)
        at = class_of(a, package)
        try:
            a.set(at, "UClass", "ClassFlags", self.blueprints.class_flags(package))
            has_interfaces(a, at, [(i, 0, 1) for i in self.blueprints.interfaces(package)])
        except Unanswered:
            pass  # Reading them is then the error.
        if parent:
            a.set(at, "UClass", "SuperStruct", self.blueprint_class(parent))
        elif native := self.cooked.native(package):
            letter = next((c for c in "UA" if (a.layouts.known(c + native))), None)
            if letter:
                a.set(at, "UClass", "SuperStruct", class_of(a, letter + native))
        self._generated_class_defaults(package, at)
        return at

    def _class_export(self, pkg, package):
        """The BlueprintGeneratedClass export of a cooked package."""
        exports = pkg.get("exports") or ()
        want = package.rsplit("/", 1)[-1].lower() + "_c"
        found = [e for e in exports if e["class"].endswith("BlueprintGeneratedClass")]
        return next((e for e in found if e["name"].lower() == want), found[0] if found else None)

    def _generated_class_defaults(self, package, at):
        """What UBlueprintGeneratedClass's constructor leaves, then the cooked class's own plain fields. The
        SimpleConstructionScript is built on first use from its real cooked exports."""
        a = self.ark
        if at in self._prepared_classes:
            return
        self._prepared_classes.add(at)
        for field in ("ReplicatedPropertiesInitialOnly", "DynamicBindingObjects", "ComponentTemplates", "Timelines"):
            a.set(at, "UBlueprintGeneratedClass", field, bytes(16))
        a.set(at, "UBlueprintGeneratedClass", "NumReplicatedProperties", 0)
        self.cooked.read([package])
        pkg = self.cooked.packages.get(package) or {}
        ce = self._class_export(pkg, package)
        if not ce:
            a.set(at, "UBlueprintGeneratedClass", "SimpleConstructionScript", 0)
            return
        props = {(p["name"], p["index"]): p for p in ce["props"]}
        if ("NumReplicatedProperties", 0) in props:
            put(a, at, "UBlueprintGeneratedClass", "NumReplicatedProperties", 0, props["NumReplicatedProperties", 0]["value"])
        if ("ReplicatedPropertiesInitialOnly", 0) in props:
            value = props[("ReplicatedPropertiesInitialOnly", 0)]["value"]
            if value:
                put(a, at, "UBlueprintGeneratedClass", "ReplicatedPropertiesInitialOnly", 0, value)
        for field in ("DynamicBindingObjects", "ComponentTemplates", "Timelines"):
            prop = props.get((field, 0))
            if prop and prop.get("value"):
                a.unfill(at + a.layouts.field("UBlueprintGeneratedClass", field)[0], 16)
        prop = props.get(("SimpleConstructionScript", 0))
        if not prop or prop.get("value") in (None, "", "None"):
            a.set(at, "UBlueprintGeneratedClass", "SimpleConstructionScript", 0)

    def _template_package(self, pkg, class_name):
        """The Blueprint class package a cooked component template's class names, if it is one."""
        if not class_name.endswith("_C"):
            return ""
        for r in pkg.get("refs") or ():
            if r.rstrip("'").endswith("." + class_name) and "/Game/" in r:
                found = class_package(r)
                if found:
                    return found
        return ""

    def make_construction(self, cls):
        """Build the real cooked SimpleConstructionScript, its nodes and component templates for a class before
        ARK's code reads them."""
        package = self.ark.class_names.get(cls, "")
        if not package.startswith("/") or cls in self._building_construction:
            return
        keep = self.ark.keeping
        self.ark.keeping = True
        self._building_construction.add(cls)
        try:
            self._materialize_construction(package, cls)
        finally:
            self._building_construction.discard(cls)
            self.ark.keeping = keep

    def _materialize_construction(self, package, cls):
        a, cooked = self.ark, self.cooked
        cooked.read([package])
        pkg = cooked.packages.get(package) or {}
        exports = pkg.get("exports") or ()
        by_name = {}
        for e in exports:
            by_name.setdefault(e["name"], e)
        ce = self._class_export(pkg, package)
        props = {(p["name"], p["index"]): p for p in ce["props"]} if ce else {}
        needed, queue = {}, []

        # A local export name may contain spaces. Match the complete cooked reference
        # before treating an arbitrary string ending in parentheses as an object.
        local = {f"{e['name']} ({e['class']})": (e["name"], e["class"]) for e in exports}

        def references(value):
            if isinstance(value, str):
                if value in local:
                    yield local[value]
                elif m := REFERENCE.fullmatch(value):
                    yield m[1], m[2]
            elif isinstance(value, list):
                for v in value:
                    yield from references(v)
            elif isinstance(value, dict):
                for v in value.values():
                    yield from references(v)

        def need(name, expected=None):
            if name in needed:
                return
            e = by_name.get(name)
            if not e:
                raise Unanswered(f"cooked object {name} named by {package}")
            if expected and e["class"] != expected:
                raise Unanswered(f"{name} is a {e['class']} not a {expected}")
            needed[name] = e
            queue.append(e)

        scs_prop = props.get(("SimpleConstructionScript", 0))
        if scs_prop and scs_prop.get("value") not in (None, "", "None"):
            m = REFERENCE.fullmatch(str(scs_prop["value"]))
            if not m:
                raise Unanswered(f"SimpleConstructionScript of {package} is {scs_prop['value']!r}")
            need(m[1], m[2])
        if ce:
            for prop in ce["props"]:
                if prop["name"] in ("ComponentTemplates", "Timelines"):
                    for name, expected in references(prop["value"]):
                        need(name, expected)
        while queue:
            e = queue.pop()
            for prop in e["props"]:
                for name, expected in references(prop["value"]):
                    if name in by_name:
                        need(name, expected)

        registry, meta = {}, {}
        for name, e in needed.items():
            c = e["class"]
            if c == "SimpleConstructionScript":
                kind, more, bp_pkg = "USimpleConstructionScript", 0, ""
                obj = construct(a, kind)
            elif c == "SCS_Node":
                kind, more, bp_pkg = "USCS_Node", 0, ""
                obj = construct(a, kind)
            else:
                bp_pkg = self._template_package(pkg, c)
                if bp_pkg:
                    cooked.read([bp_pkg])
                    kind = self.blueprints.native_class(cooked.native(bp_pkg))
                    more = self.blueprints.more(bp_pkg)
                    obj = construct(a, kind, more)
                    a.set(obj, kind, "Class", self.blueprint_class(bp_pkg))
                else:
                    kind = self.blueprints.native_class(c)
                    more = 0
                    obj = construct(a, kind)
                self.cooked_templates[obj] = (kind, a.layouts.size(kind) + more)
            registry[name] = obj
            meta[name] = kind, more, bp_pkg
        for name, e in needed.items():
            obj, (kind, more, bp_pkg) = registry[name], meta[name]
            outer_name = e.get("outer", "")
            outer = cls if ce and outer_name == ce["name"] else registry.get(outer_name, 0)
            a.set(obj, "UObject", "Outer", outer)
            a.write(obj + a.layouts.field("UObject", "Name")[0], name_bytes(a, name))

        missing = object()

        def resolve(value):
            if isinstance(value, str):
                if value in local:
                    return registry.get(local[value][0], missing)
                if REFERENCE.fullmatch(value):
                    return missing
                return value
            if isinstance(value, list):
                out = [resolve(v) for v in value]
                return missing if any(v is missing for v in out) else out
            if isinstance(value, dict):
                out = {k: resolve(v) for k, v in value.items()}
                return missing if any(v is missing for v in out.values()) else out
            return value

        def apply_exports(obj, kind, entries):
            fields = a.layouts.of(kind)[1]
            resolved = {}
            for key, prop in entries.items():
                value = resolve(prop["value"])
                if value is missing:
                    if key[0] in fields:
                        at, size, *_ = fields[key[0]]
                        a.unfill(obj + at, size)
                    continue
                resolved[key] = {**prop, "value": value}
            apply(a, obj, kind, resolved)

        for name, e in needed.items():
            obj, (kind, more, bp_pkg) = registry[name], meta[name]
            entries = {(p["name"], p["index"]): p for p in e["props"]}
            if bp_pkg:
                merged = dict(cooked.defaults(bp_pkg))
                merged.update(entries)
                apply_exports(obj, kind, merged)
                self.blueprints.fill(obj, bp_pkg, merged)
            else:
                apply_exports(obj, kind, entries)

        scs = None
        if scs_prop and scs_prop.get("value") not in (None, "", "None"):
            m = REFERENCE.fullmatch(str(scs_prop["value"]))
            scs = registry.get(m[1]) if m else None
        a.set(cls, "UBlueprintGeneratedClass", "SimpleConstructionScript", scs or 0)
        for field in ("ComponentTemplates", "Timelines"):
            prop = props.get((field, 0))
            if prop and prop["value"]:
                values = resolve(prop["value"])
                if values is missing:
                    raise Unanswered(f"unresolved {field} of {package}")
                put(a, cls, "UBlueprintGeneratedClass", field, 0, values)

    def copy_cooked_part(self, source, outer, name_at=0):
        """`StaticDuplicateObject` of a cooked component template onto the actor its construction script builds."""
        if source not in self.cooked_templates:
            raise Unanswered(f"a copy of {self.ark.label(source)}")
        a = self.ark
        kind, size = self.cooked_templates[source]
        obj = a.alloc(size, kind)
        a.uc.mem_write(obj, a.read(source, size))
        h = 0x20000000
        a.filled[obj - h:obj - h + size] = a.filled[source - h:source - h + size]
        register(a, obj)
        a.set(obj, "UObject", "Outer", outer)
        parent = kind
        while parent and parent != "UActorComponent":
            parent = next((base for offset, base in a.layouts.of(parent)[2] if offset == 0), None)
        if parent == "UActorComponent":
            # Its owner is found from where it now lies, not cached from the template.
            a.set(obj, kind, "bHasCachedOwner", 0)
            a.set(obj, kind, "CachedOwner", 0)
        if name_at:
            text = a.wide(name_at)
            if text:
                a.write(obj + a.layouts.field("UObject", "Name")[0], name_bytes(a, text))
        # As StaticConstructObject does after a component's constructor: its own PostInitProperties.
        a.call(a.u64(a.u64(obj) + 0x40), obj)
        return obj

    def make_default(self, cls):
        """A class's default object, as its own constructor and cooked values make one, or the error naming what is missing."""
        a = self.ark
        if cls not in a.class_names or cls in self._cdo_building:
            raise Unanswered("GetDefaultObject on unknown or recursive class")
        self._cdo_building.add(cls)
        try:
            cdo = self.new(cls)
        finally:
            self._cdo_building.discard(cls)
        a.set(cls, "UClass", "ClassDefaultObject", cdo)
        return cdo

    def loaded(self, kind, path, reference):
        """An asset as its class's constructor and then its own file leave it. What such a class keeps to itself, which no
        property of the file says, nobody knows."""
        a, package = self.ark, path.split(".")[0]
        if kind not in FROM_FILE or not package_file(package).exists():
            return 0
        self.cooked.read([package])
        exports = {f"{e['name']} ({e['class']})": e for e in self.cooked.packages[package]["exports"]}
        own = exports.get(f"{path.split('.')[-1]} ({kind})")
        if not own:
            return 0
        items = (
            list(exports.items())
            if kind in ("InterpData", "ParticleSystem", "BehaviorTree", "BlackboardData", "Material", "MaterialFunction")
            else [(f"{own['name']} ({kind})", own)]
        )
        # Export-local `name (class)` keys (no `'`) are scoped to this package, including
        # any inserted indirectly while `apply()` resolves sub-exports outside `made`.
        # Canonical `Kind'/Path.Name'` references stay cached in `a.assets` so shared
        # assets are constructed and registered once with one identity.
        def _is_local(k):
            return "'" not in k and " (" in k

        prev_locals = {k: v for k, v in a.assets.items() if _is_local(k)}
        keeping, made = a.keeping, {}
        a.keeping = True
        try:
            # What the file is made of names its other things: each is there before any is filled.
            for said, e in items:
                made[said] = a.assets[said] = construct(a, self.blueprints.native_class(e["class"]))
            if kind in ("Material", "MaterialFunction"):
                root = made[f"{own['name']} ({kind})"]
                for said, e in exports.items():
                    if e["outer"] == own["name"]:
                        a.set(made[said], "UObject", "Outer", root)
            for said, at in made.items():
                native = self.blueprints.native_class(exports[said]["class"])
                apply(a, at, native, {(p["name"], p["index"]): p for p in exports[said]["props"]})
                if native == "UBlackboardData" or native.startswith("UBlackboardKeyType"):
                    if native == "UBlackboardData" and not any(p["name"] == "Parent" for p in exports[said]["props"]):
                        a.set(at, "UBlackboardData", "Parent", 0)
                    continue
                if native == "UInterpData" and not any(p["name"] == "InterpGroups" for p in exports[said]["props"]):
                    a.set(at, "UInterpData", "InterpGroups", bytes(16))
                populated = set()
                if native == "UStaticMesh":
                    a.set(at, "UStaticMesh", "LinkedStaticMeshComponents", 0)
                    populated.add("LinkedStaticMeshComponents")
                    sm = exports[said].get("static_mesh")
                    if sm:
                        sm_fields = a.layouts.of("UStaticMesh")[1]
                        if "bounds" in sm and "ExtendedBounds" in sm_fields:
                            bd = sm["bounds"]
                            a.set(at, "UStaticMesh", "ExtendedBounds", struct.pack("<7f", *bd["origin"], *bd["extent"], bd["sphere_radius"]))
                            populated.add("ExtendedBounds")
                        if sm.get("lighting_guid") and len(sm["lighting_guid"]) == 32 and "LightingGuid" in sm_fields:
                            a.set(at, "UStaticMesh", "LightingGuid", bytes.fromhex(sm["lighting_guid"]))
                            populated.add("LightingGuid")
                known = {field for up in self.blueprints.native_chain(native) if up != "UObject" for field in self.blueprints.registered("UClass", up)} | {p["name"] for p in exports[said]["props"]} | populated
                for field, (place, size, bits, *_) in a.layouts.of(native)[1].items():
                    if field not in known and place >= a.layouts.size("UObject") and size > 0 and not bits:
                        a.unfill(at + place, size)
        except (Unanswered, KeyError) as e:
            a.why = e if isinstance(e, Unanswered) else Unanswered(repr(e)[:170])
            return 0
        finally:
            a.keeping = keeping
            for k in list(a.assets):
                if _is_local(k):
                    if k in prev_locals:
                        a.assets[k] = prev_locals[k]
                    else:
                        a.assets.pop(k, None)
        at = made[f"{own['name']} ({kind})"]
        a.noted[at] = f"asset {reference}"
        return at

    def _default_object(self, a):
        cls = a.arg(0)
        off = a.layouts.field("UClass", "ClassDefaultObject")[0]
        addr = cls + off
        h = 0x20000000
        if h <= addr < h + len(a.filled) and a.filled[addr - h]:
            cdo = a.u64(addr)
            if cdo and (cdo < h or a.filled[cdo - h]):
                return cdo
        if a.running:
            # An attempt that fails and starts over would free a default made inside it.
            # Let `call` make it between attempts, as it does for a direct read of the pointer.
            raise UnmadeDefault(cls, f"read of default {a.class_names.get(cls, cls)} by {a.where()}")
        return a.make_default(cls)

    def new(self, cls):
        """An object of any class, as ARK's own code makes one."""
        name = self.ark.class_names[cls]
        if name[0] != "/":
            return self.made(name, {})
        self.cooked.read([name])
        return self.thing(self.blueprints.native_class(self.cooked.native(name)), name)

    def is_actor(self, cls):
        name = self.ark.class_names[cls]
        return (name if name[0] != "/" else self.blueprints.native_class(self.cooked.native(name)))[0] == "A"

    def made(self, kind, props):
        """An object as its constructor and then its cooked values leave it."""
        obj = construct(self.ark, kind)
        if kind[0] == "A" and hasattr(self, "level"):
            self.ark.set(obj, kind, "Outer", self.level)
        apply(self.ark, obj, kind, props)
        return obj

    def thing(self, kind, package):
        """An object of a Blueprint class: its C++ part, its own variables, and what the class sets of both."""
        props = self.cooked.defaults(package)
        cls = self.blueprint_class(package)
        obj = construct(self.ark, kind, self.blueprints.more(package))
        apply(self.ark, obj, kind, props)
        self.ark.set(obj, kind, "Class", cls)
        if kind[0] == "A":
            self.ark.set(obj, kind, "Outer", self.level)
        self.blueprints.fill(obj, package, props)
        return obj

    def copy(self, kind, source):
        a = self.ark
        size = a.layouts.size(kind)
        obj = a.alloc(size, kind)
        a.uc.mem_write(obj, a.read(source, size))
        h = 0x20000000
        a.filled[obj - h:obj - h + size] = a.filled[source - h:source - h + size]
        register(a, obj)
        return obj

    def standing(self, kind, package):
        """A survivor or creature with a capsule and the part that moves it, which the ground is asked about."""
        a = self.ark
        who = self.thing(kind, package)
        capsule = self.made("UCapsuleComponent", self.cooked.part_defaults(package, "CapsuleComponent")[1])
        moves = a.get(who, kind, "CharacterMovement")
        moves_kind = a.class_names[a.u64(moves + 0x10)]
        apply(a, moves, moves_kind, self.cooked.part_defaults(package, "CharacterMovement")[1])
        for part in ("CapsuleComponent", "RootComponent"):
            a.set(who, kind, part, capsule)
        for field, value in (("UpdatedComponent", capsule), ("CharacterOwner", who), ("Outer", who)):
            a.set(moves, moves_kind, field, value)
        a.set(capsule, "UCapsuleComponent", "Outer", who)
        a.set(who, kind, "Role", 3)
        # A server draws nothing, so no animation of its body is playing.
        body = a.get(who, kind, "Mesh")
        a.set(body, "USkeletalMeshComponent", "bRecentlyRendered", 0)
        a.set(body, "USkeletalMeshComponent", "AnimScriptInstance", 0)
        # Someone is near enough for it to matter: a creature nobody is near leaves out its costly attacks.
        a.set(body, "USkeletalMeshComponent", "LastMeshGameplayRelevantTime", a.get(self.world, "UWorld", "TimeSeconds"))
        return who, capsule, moves, moves_kind

    def creature(self, package):
        """A creature and its status component, freshly spawned at level 1 and wild."""
        dino = self.made(DINO, self.cooked.defaults(package))
        self.ark.set(dino, DINO, "Class", self.blueprint_class(package))
        return dino, self.give_status(dino, package)

    def give_status(self, dino, package):
        """Makes a creature's status component as its class cooks it, at level 1."""
        a = self.ark
        part, props = self.cooked.status_part(package)
        first = self.made("UPrimalDinoStatusComponent", props)
        status = self.copy(STATUS, first)
        if part:  # One no Blueprint makes keeps the class its constructor gave it.
            kind = self.blueprint_class(part)
            a.set(kind, "UClass", "ClassDefaultObject", first)
            a.set(status, STATUS, "Class", kind)
        a.set(dino, DINO, "MyCharacterStatusComponent", status)
        for obj, k in ((status, STATUS),):
            a.set(obj, k, "CachedOwner", dino)
            a.set(obj, k, "bHasCachedOwner", 1)
            a.set(obj, k, "World", self.world)
        a.set(status, STATUS, "BaseCharacterLevel", 1)
        a.set(status, STATUS, "OriginalMaxTorpor", a.get(status, STATUS, "MaxStatusValues", 2))
        return status
