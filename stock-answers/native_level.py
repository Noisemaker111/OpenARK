"""The level and clock shared with server questions, with unprovided fields left unreadable."""
import struct

from ark_image import BASE
from engine_calls import class_of, construct, register
from world import first_actor, make_level, set_world_time


class Level:
    def __init__(self, a):
        # This world is running. It is neither loading a save nor writing a package.
        for flag in ("GWorldIsLoadingSaveGame", "GWorldIsSaveGame", "GIsSavingPackage"):
            a.set_global(flag, bytes(1))
        world = self.world = a.alloc(a.layouts.size("UWorld"), "UWorld", zero=False)
        level = self.level = make_level(a, world, zero=False)
        for obj, kind in ((world, "UWorld"), (level, "ULevel")):
            a.write(obj, struct.pack("<Q", BASE + a.table_of(kind)))
            a.set(obj, kind, "Class", class_of(a, kind))
            register(a, obj)
        for field, value in (("PersistentLevel", level), ("CurrentLevel", level),
                             ("ObjectFlags", 0), ("Outer", 0), ("NetDriver", 0),
                             ("WorldType", a.layouts.enum("EWorldType::Type")["Game"])):
            a.set(world, "UWorld", field, value)
        a.set(world, "UWorld", "StreamingLevels", bytes(a.layouts.field("UWorld", "StreamingLevels")[1]))
        set_world_time(a, world)

        def place(at):
            a.set(at, "AActor", "Outer", level)

        settings = construct(a, "APrimalWorldSettings", before=place)
        first_actor(a, level, settings)
        offset, _, _, _, decl = a.layouts.field("ULevel", "Actors")
        a.set(level + offset, decl.removesuffix(" Actors"), "Owner", level)
        a.set(world, "UWorld", "bActorsInitialized", 1)
        a.set(world, "UWorld", "bBegunPlay", 1)
        state = construct(a, "AShooterGameState", before=place)
        a.set(state, "AShooterGameState", "NetworkTime", a.get(world, "UWorld", "TimeSeconds"))
        a.set(world, "UWorld", "GameState", state)
        instance = construct(a, "UShooterGameInstance")
        a.set(world, "UWorld", "OwningGameInstance", instance)
        self.objects = {world: ("world", "UWorld"), level: ("level", "ULevel"),
                        state: ("state", "AShooterGameState"), settings: ("settings", "APrimalWorldSettings"),
                        instance: ("instance", "UShooterGameInstance")}
        self.regions = [(p, a.layouts.size(t), label, t) for p, (label, t) in self.objects.items()]

    def place(self, a, kind, at):
        if kind == "AActor" or (0, "AActor") in a.layouts.of(kind)[2]:
            a.set(at, kind, "Outer", self.level)
