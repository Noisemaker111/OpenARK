"""What ARK's client is asked about everything the game does with a sound: an actor or a script holds one in its hand, plays
it, fades it, moves it, sets its numbers and lets it go (`UAudioComponent`), or it is played somewhere and forgotten
(`UGameplayStatics`). Every function has sessions of its own, in which it is called more than the others, and after each frame
both sides say which sounds are held, which play, and with what every voice plays."""
import random
import struct

from ark_image import BASE, Unanswered
from ask import family, floats
from engine_calls import construct, name_bytes, register
from player_questions import SoundCard
from sound_questions import ATTENUATION, DICE, Cooked, attenuation, c_rolls, graph, play, told

# What is called, in the order both sides number it.
CALLS = ["UAudioComponent::Play", "UAudioComponent::FadeIn", "UAudioComponent::FadeOut", "UAudioComponent::AdjustVolume", "UAudioComponent::Stop",
         "UAudioComponent::SetFloatParameter", "UAudioComponent::SetBoolParameter", "UAudioComponent::SetIntParameter", "UAudioComponent::SetWaveParameter",
         "UAudioComponent::SetVolumeMultiplier", "UAudioComponent::SetPitchMultiplier", "UAudioComponent::OnUpdateTransform", "UAudioComponent::AdjustAttenuation",
         "UAudioComponent::SetSound", "UAudioComponent::Activate", "UAudioComponent::Deactivate", "UAudioComponent::OnUnregister",
         "UGameplayStatics::PlaySoundAtLocation", "UGameplayStatics::PlaySoundAttached"]
NUMBERS = ["VolumeMultiplier", "VolumeModulationMin", "VolumeModulationMax", "PitchMultiplier", "PitchModulationMin", "PitchModulationMax", "HighFrequencyGainMultiplier"]
FLAGS = ["bAllowSpatialization", "bIsUISound", "bShouldRemainActiveIfDropped", "bAlwaysPlay", "bIsMusic", "bCenterChannelOnly", "bEQFilterApplied", "bReverb", "bAutoDestroy", "bStopWhenOwnerDestroyed"]
TURNS = [(0.0, 0.0, 0.0, 1.0), (0.0, 0.0, 0.6, 0.8), (0.0, 0.6, 0.0, 0.8), (0.48, 0.0, 0.64, 0.6)]


@family("calls")
def sound_calls(a, s):
    for name in CALLS:
        s.function(name, "session...", "held...")
    files, card = Cooked(), SoundCard(a)
    # How a sound is heard through walls and doors is asked by itself.
    a.answer("FActiveSound::HandleInteriorVolumes", lambda a: 0)

    # The engine and its world, as far as sounds ask for them.
    engine, world = a.alloc(a.layouts.size("UEngine"), "UEngine", keep=True), a.alloc(a.layouts.size("UWorld"), "UWorld", keep=True)
    table = a.alloc(0x800, keep=True)
    a.handlers["GEngine->GetAudioDevice"], a.handlers["GEngine->UseSound"] = lambda a: card.device, lambda a: 1
    a.write(table + 0x340, struct.pack("<Q", a._slot("GEngine->GetAudioDevice")))
    a.write(table + 0x378, struct.pack("<Q", a._slot("GEngine->UseSound")))
    a.write(engine, struct.pack("<Q", table))
    a.set_global("GEngine", struct.pack("<Q", engine))
    a.write(world, struct.pack("<Q", BASE + a.rva("??_7UWorld@@6BUObject@@@")))
    a.set(world, "UWorld", "bAllowAudioPlayback", 1)
    a.set_global("GWorld", struct.pack("<Q", world))
    a.set_global("GObjTransientPkg", struct.pack("<Q", 0))
    # The list of all objects is one piece.
    a.set(BASE + a.rva("GUObjectArray") + a.layouts.field("FUObjectArray", "ObjObjects")[0], "FChunkedFixedUObjectArray", "NumChunks", 1)

    def failed(a):
        raise Unanswered(f"ARK's own check: {a.text(a.arg(0))} at line {a.arg(2)} of {a.text(a.arg(1))}")
    a.answer("FDebug::AssertFailed", failed)

    # What a component does besides sounding: it is made, put somewhere and taken away.
    now = {}
    place_of = a.layouts.field("UAudioComponent", "ComponentToWorld")[0]

    def put(c, at, turn=TURNS[0]):
        a.write(c + place_of, struct.pack("<12f", *turn, *at, 0, 1, 1, 1, 0))
    a.answer("ConstructObject<UAudioComponent>", lambda a: now["next"])
    a.answer("USceneComponent::SetWorldLocation", lambda a: put(a.arg(0), struct.unpack("<3f", a.read(a.arg(1), 12))))
    a.answer("USceneComponent::SetRelativeLocationAndRotation",
             lambda a: put(a.arg(0), [p + q for p, q in zip(now["on"], struct.unpack("<3f", a.read(a.arg(1), 12)))], struct.unpack("<4f", a.read(a.arg(2), 16))))
    a.answer("USceneComponent::AttachTo", lambda a: 0)
    a.answer("UActorComponent::RegisterComponentWithWorld", lambda a: a.set(a.arg(0), "UAudioComponent", "World", world))
    destroy = a.names[a.u64(a.u64(construct(a, "UAudioComponent")) + 0x388) - BASE]
    a.answer(destroy, lambda a: now["gone"].add(a.arg(0)))
    # Everybody wants to know when a sound is over.
    a.answer("TMulticastScriptDelegate<FWeakObjectPtr>::IsBound", lambda a: 1)
    a.answer("TMulticastScriptDelegate<FWeakObjectPtr>::ProcessMulticastDelegate<UObject>", lambda a: now["over"].append(a.arg(0)))

    def ask(q):
        name, subject, cues, r = q
        single = lambda v: struct.unpack("<f", struct.pack("<f", v))[0]
        some = lambda lo, hi: single(r.uniform(lo, hi))
        register(a, world)
        game = int(r.random() < 0.85)
        a.set(world, "UWorld", "WorldType", 1 if game else 2)
        channels, seeds, params = r.choice([3, 8, 32]), [r.randrange(1 << 20), r.randrange(1 << 15)], []
        numbers, made, lasting = [game, channels, *seeds, len(cues)], [], {}
        for cue_name, props, parts in cues:
            cue, waves, _, _, _, listener, place, _, settings, asked = play(a, files, cue_name, props, parts, 0, params)
            frames = [r.randint(2, 14) for _ in waves]
            lasting.update({w: n for (_, w), n in zip(waves, frames)})
            a.set(cue, "USoundCue", "Duration", 0.0)
            most = r.choice([16, 0, 2])
            a.set(cue, "USoundCue", "MaxConcurrentPlayCount", most)
            asset = a.get(cue, "USoundCue", "AttenuationSettings")
            its = attenuation(a, asset + a.layouts.field("USoundAttenuation", "Attenuation")[0]) if asset else None
            numbers += [len(waves), most, *([1, *its] if its else [0]), *frames, *(a.get(w, "USoundWave", "Duration") for _, w in waves), *asked]
            made.append((cue, settings, place))
        a.write(DICE, struct.pack("<I", seeds[0]))
        a.rolls = c_rolls(seeds[1], 6000)
        card.fresh(channels, listener)
        card.frames = lasting
        owner = construct(a, "AActor")
        wave_list = list(lasting)

        def somewhere():
            """Next to the listener, further off, or where nobody hears it."""
            far = r.choice([0.0, 150.0, 700.0, 2500.0, 5000.0, 40000.0])
            return [single(listener[0] + far), single(listener[1] + far * r.choice([-1, 0, 0.5])), single(listener[2] + r.choice([0, 80.0]))]

        def falloff(at):
            """Made-up settings: what each cue has of its own is asked with the cues."""
            of = {"bAttenuate": int(r.random() < 0.85), "bSpatialize": int(r.random() < 0.7), "bAttenuateWithLPF": int(r.random() < 0.4), "DistanceAlgorithm": r.randrange(5), "AttenuationShape": r.randrange(4),
                  "dBAttenuationAtMax": -60.0, "OmniRadius": r.choice([0.0, 200.0]), "ConeOffset": 0.0, "FalloffDistance": some(400, 6000), "LPFRadiusMin": some(100, 2000), "LPFRadiusMax": some(2500, 6000)}
            for k, v in of.items():
                a.set(at, "FAttenuationSettings", k, v)
            size = [some(300, 900), some(40, 250), some(40, 250)]
            a.write(at + a.layouts.field("FAttenuationSettings", "AttenuationShapeExtents")[0], struct.pack("<3f", *size))
            return attenuation(a, at)

        def asset():
            """Settings of their own for a call, or none."""
            if r.random() < 0.55:
                return 0, [0]
            obj = construct(a, "USoundAttenuation")
            return obj, [1, *falloff(obj + a.layouts.field("USoundAttenuation", "Attenuation")[0])]

        held = []
        now.update(gone=set(), over=[])

        def component(ready):
            c = construct(a, "UAudioComponent")
            a.set(c, "UAudioComponent", "World", world)
            a.set(c, "UAudioComponent", "bRegistered", 1)
            a.set(c, "UAudioComponent", "bHasCachedOwner", 1)
            a.set(c, "UAudioComponent", "CachedOwner", owner)
            if not ready:
                return c
            cue, kind = r.randrange(len(made)), r.choice([0, 0, 1, 2])
            a.set(c, "UAudioComponent", "Sound", made[cue][0])
            of_other = r.randrange(len(made)) if r.random() < 0.25 else -1
            if of_other >= 0:
                other = a.get(made[of_other][0], "USoundCue", "SoundClassObject")
                a.set(c, "UAudioComponent", "SoundClassOverride", other)
                of_other = of_other if other else -1
            lo, mid = r.choice([(1.0, 1.0), (0.75, 1.25)]), r.choice([(1.0, 1.0), (0.9, 1.1)])
            for field, v in zip(NUMBERS, (r.choice([1.0, 0.6]), *lo, r.choice([1.0, 1.2]), *mid, r.choice([1.0, 0.5]))):
                a.set(c, "UAudioComponent", field, v)
            for field, often in zip(FLAGS, (0.8, 0.2, 0.3, 0.2, 0.2, 0.2, 0.2, 0.3, 0.2, 0.6)):
                a.set(c, "UAudioComponent", field, int(r.random() < often))
            its = [0]
            if kind == 1:
                obj, its = 0, [0]
                while not obj:
                    obj, its = asset()
                a.set(c, "UAudioComponent", "AttenuationSettings", obj)
            if kind == 2:
                a.set(c, "UAudioComponent", "bOverrideAttenuation", 1)
                its = [1, *falloff(c + a.layouts.field("UAudioComponent", "AttenuationOverrides")[0])]
            at, turn = somewhere(), r.choice(TURNS)
            put(c, at, turn)
            held.append(c)
            return [cue, of_other, *(a.get(c, "UAudioComponent", f) for f in NUMBERS), *(a.get(c, "UAudioComponent", f) for f in FLAGS), *its, *at, *map(single, turn)]
        rows = [component(True) for _ in range(5)]
        numbers += [len(rows), *(v for row in rows for v in row)]

        def one(call):
            """Calls it and gives its numbers; nothing when there is nobody to call it on."""
            living = [n for n, c in enumerate(held) if c and c not in now["gone"]]
            if CALLS[call].startswith("UGame"):
                cue, volume, pitch, start, anyway, at = r.randrange(len(made)), r.choice([1.0, 0.5]), r.choice([1.0, 0.8]), r.choice([0.0, 0.0, 0.4, -1.0]), int(r.random() < 0.3), somewhere()
                obj, its = asset()
                if CALLS[call].endswith("Location"):
                    a.call(CALLS[call], owner_of_world, made[cue][0], floats(a, *at), volume, pitch, start, obj, anyway)
                    return [cue, volume, pitch, start, anyway, *its, *at]
                on, first, kind = a.alloc(a.layouts.size("USceneComponent"), "USceneComponent"), int(r.random() < 0.3), r.randrange(2)
                a.write(on, a.read(a_scene, 8))
                a.set(on, "USceneComponent", "World", world)
                a.set(on, "USceneComponent", "bHasCachedOwner", 1)
                a.set(on, "USceneComponent", "bAttachedSoundsForceHighPriority", first)
                # Where it hangs: at the place itself or at so much from what it hangs on.
                now["on"] = at if kind == 1 else [single(v - 60.0) for v in at]
                a.write(on + place_of, struct.pack("<12f", 0, 0, 0, 1, *now["on"], 0, 1, 1, 1, 0))
                from_there = at if kind == 1 else [60.0, 60.0, 60.0]
                now["next"] = component(False)
                with_owner = int(r.random() < 0.6)
                got = a.call(CALLS[call], made[cue][0], on, 0, floats(a, *from_there), kind, with_owner, volume, pitch, start, obj, anyway)
                held.append(got)
                ends = [single(p + q) for p, q in zip(now["on"], from_there)] if kind == 0 else at
                return [cue, volume, pitch, start, int(anyway or first), *its, *(at if kind == 1 else now["on"]), with_owner, *ends]
            if not living:
                return None
            n = r.choice(living)
            c = held[n]
            short = CALLS[call].split("::")[1]
            over, level, start = r.choice([0.0, 0.2, 0.9]), r.choice([0.0, 0.3, 1.0]), r.choice([0.0, 0.0, 0.3])
            if short == "Play":
                given = [start]
            elif short == "FadeIn":
                given = [over, level, start]
            elif short in ("FadeOut", "AdjustVolume"):
                given = [over, level]
            elif short in ("SetVolumeMultiplier", "SetPitchMultiplier"):
                given = [r.choice([1.0, 0.7, 1.3])]
            elif short.endswith("Parameter"):
                if not params:
                    return None
                p = r.randrange(len(params))
                v = {"F": some(0, 1.2), "B": r.randrange(2), "I": r.randrange(5), "W": 0}[short[3]]
                a.call(CALLS[call], c, struct.unpack("<q", name_bytes(a, params[p]))[0], v)
                return [n, p, v]
            elif short == "OnUpdateTransform":
                at, turn = somewhere(), r.choice(TURNS)
                put(c, at, turn)
                a.call(CALLS[call], c, 1)
                return [n, *at, *map(single, turn)]
            elif short == "AdjustAttenuation":
                block = a.alloc(a.layouts.size("FAttenuationSettings"), "FAttenuationSettings")
                its = falloff(block)
                a.call(CALLS[call], c, block)
                return [n, 1, *its]
            elif short == "SetSound":
                cue = r.randrange(len(made))
                a.call(CALLS[call], c, made[cue][0])
                return [n, cue]
            elif short == "Activate":
                given = [r.randrange(2)]
            else:
                given = []
            a.call(CALLS[call], c, *given)
            if short == "OnUnregister":
                held[n] = 0
            return [n, *given]

        owner_of_world = a.alloc(a.layouts.size("USceneComponent"), "USceneComponent")
        a_scene = construct(a, "USceneComponent")
        a.write(owner_of_world, a.read(a_scene, 8))
        a.set(owner_of_world, "USceneComponent", "World", world)
        t, paused, out, mine = 10.0, 0, [], CALLS.index(name)
        for step in range(26):
            dt = r.choice([1 / 64, 1 / 32, 0.125, 0.25])
            t += dt
            if r.random() < 0.06:
                paused = 1 - paused
            events = []
            for _ in range(r.choice([0, 1, 2, 3]) + 2 * (step == 0)):
                call = mine if r.random() < 0.45 else r.choice([0, 0, 1, 1, *range(len(CALLS))])
                given = one(call)
                if given is not None:
                    events.append([call, *given])
            now["over"] = [c for c in now["over"] if c]
            numbers += [dt, paused, len(events), *(v for e in events for v in e)]
            card.frame(t, dt, paused)
            everybody = [c for c in held]
            out += [len(card.sounds()), len(now["over"]), len(everybody)]
            now["over"] = []
            out += [3 if not c else 2 if c in now["gone"] else a.get(c, "UAudioComponent", "bIsActive") for c in everybody]
            busy = card.busy()
            out.append(len(busy))
            for k, v in busy:
                w = card.wave_of(v)
                out += [k, card.voices[v][0], card.voices[v][2], wave_list.index(a.get(w, "FWaveInstance", "WaveData")), *told(a, w)]
        s.add(name, subject, numbers, out)

    alike = {}
    for cue_name, props, parts in sorted(files.cues, key=lambda c: c[0]):
        alike.setdefault(graph(files, props, parts), (cue_name, props, parts))
    r = random.Random(41)
    few = [c for c in alike.values() if 2 <= len(c[2]) <= 14 and "SoundWave'" in str(c[2])]
    loops = [c for c in few if "SoundNodeLooping" in str(c[2]) or "'bLooping': True" in str(c[2])]
    dials = [c for c in few if any(k in str(c[2]) for k in ("ParamCrossFade", "SoundNodeBranch", "ModulatorContinuous"))]
    s.each([(name, f"{name.split('::')[1]} {k}", r.sample(few, 1) + r.sample(loops, 2) + r.sample(dials, 2), r) for name in CALLS for k in range(4)], ask)
    card.as_before()
