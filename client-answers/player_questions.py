"""What ARK's client is asked about all its sounds together: which may start, which get one of the sound card's voices when
there are more, and what happens to them while the game is paused, when they end and when others push them out."""
import random
import struct

from ark_image import BASE, GoOn
from ask import family
from mix_questions import no_hardware, quiet_device, zeroed
from sound_questions import DICE, Cooked, c_rolls, finish, graph, hook_slot, play


class SoundCard:
    """All of ARK's sound device but the sound card: there a voice plays until its wave has had its frames, and which voice
    plays what is written down. The rest of a voice is ARK's."""

    def __init__(self, a):
        self.a, self.table, self.slot, self.as_before = a, no_hardware(a), hook_slot(a), zeroed(a)
        real_stop = []
        a.answer("FActiveSound::Stop", lambda a: GoOn(real_stop[0]))
        real_stop.append(a.original("FActiveSound::Stop"))
        a.set_global("FWaveInstance::TypeHashCounter", b"\0\0\0\0")
        a.call("FSubtitleManager::GetSubtitleManager")
        # Sounds that are read from disk while they play are asked for here, and no wave of these is one.
        streams = a.alloc(0x48, keep=True)
        a.set(streams, "FStreamingManagerCollection", "AudioStreamingManager", (nobody := a.alloc(16, keep=True)))
        a.write(nobody, struct.pack("<Q", self.table))
        a.set_global("StreamingManagerCollection", struct.pack("<Q", streams))
        does = {}
        for what, does_it in (("Init", self.init), ("Update", lambda a: 0), ("Play", self.held(0)), ("Pause", self.held(1)), ("IsFinished", self.finished)):
            a.handlers[f"the sound card's {what}"] = does_it
            does[what] = a._slot(f"the sound card's {what}")
        self.voice_table = a.alloc(0x40, keep=True)
        a.write(self.voice_table, struct.pack("<7Q", does["Init"], does["Init"], does["Update"], does["Play"], BASE + a.rva("FSoundSource::Stop"), does["Pause"], does["IsFinished"]))

    def fresh(self, channels, listener):
        """A device of so many voices that nobody has used, heard from one place."""
        a = self.a
        self.voices, self.next, self.frames = {}, 0, {}
        self.device, _ = quiet_device(a, self.table)
        a.set(self.device, "FAudioDevice", "TransientMasterVolume", 1.0)
        a.set(self.device, "FAudioDevice", "MaxChannels", channels)
        self.sources = []
        for _ in range(channels):
            v = a.alloc(a.layouts.size("FSoundSource"), "FSoundSource")
            a.write(v, struct.pack("<Q", self.voice_table))
            a.set(v, "FSoundSource", "AudioDevice", self.device)
            self.sources.append(v)
        for field in ("Sources", "FreeSources"):
            rows = a.alloc(max(16, 8 * channels))
            a.write(rows, struct.pack(f"<{channels}Q", *self.sources))
            a.write(self.device + a.layouts.field("FAudioDevice", field)[0], struct.pack("<Qii", rows, channels, channels))
        ears = a.alloc(a.layouts.size("FListener"), "FListener")
        a.write(ears, struct.pack("<12f", 0, 0, 0, 1, *listener, 0, 1, 1, 1, 0))
        # As `FAudioDevice::Init` makes the first one: nothing is indoors.
        a.write(ears + a.layouts.field("FListener", "InteriorSettings")[0], struct.pack("<I8f", 0, *[1.0, 0.5] * 4))
        a.write(self.device + a.layouts.field("FAudioDevice", "Listeners")[0], struct.pack("<Qii", ears, 1, 1))
        return self.device

    def wave_of(self, source):
        return self.a.get(source, "FSoundSource", "WaveInstance")

    def busy(self):
        """The voices that play, by their numbers."""
        return [(k, v) for k, v in enumerate(self.sources) if self.wave_of(v)]

    def sounds(self):
        """The sounds of the device now."""
        at, count = struct.unpack("<Qi", self.a.read(self.device + self.a.layouts.field("FAudioDevice", "ActiveSounds")[0], 12))
        return [self.a.u64(at + 8 * n) for n in range(count)]

    def frame(self, t, dt, paused):
        a = self.a
        a.set_global("FApp::CurrentTime", struct.pack("<d", t))
        a.set_global("FApp::DeltaTime", struct.pack("<d", dt))
        a.call("FAudioDevice::Update", self.device, 1 - paused)

    def init(self, a):
        source, wave = a.arg(0), a.arg(1)
        # `FXAudio2SoundSource::Init` refuses a wave for the speaker inside a controller.
        if a.get(wave, "FWaveInstance", "OutputTarget") == 1:
            return 0
        a.set(source, "FSoundSource", "WaveInstance", wave)
        self.next += 1
        self.voices[source] = [self.next, 0, 0]
        return 1

    def held(self, paused):
        def set_it(a):
            self.voices[a.arg(0)][2] = paused
        return set_it

    def finished(self, a):
        source = a.arg(0)
        wave = self.wave_of(source)
        if not wave:
            return 1
        v = self.voices[source]
        if v[2]:
            return 0
        v[1] += 1
        if a.get(wave, "FWaveInstance", "LoopingMode") or v[1] < self.frames[a.get(wave, "FWaveInstance", "WaveData")]:
            return 0
        finish(a, wave, self.slot)
        return 1


@family("player")
def player(a, s):
    """Sessions of a few seconds with some of the game's own cues."""
    name = "FAudioDevice::Update"
    s.function(name, "voices session...", "playing...")
    files, card = Cooked(), SoundCard(a)

    def ask(q):
        subject, cues, channels, r = q
        seeds = [r.randrange(1 << 20), r.randrange(1 << 15)]
        numbers, made = [channels, *seeds, len(cues)], []
        lasting = {}
        for k, (cue_name, props, parts) in enumerate(cues):
            cue, waves, params, given, _, listener, place, _, settings, asked = play(a, files, cue_name, props, parts, 0)
            most, rule, more = r.choice([16, 1, 2, 3, 0]), r.randrange(4), int(r.random() < 0.15)
            a.set(cue, "USoundCue", "MaxConcurrentPlayCount", most)
            a.set(cue, "USoundCue", "MaxConcurrentResolutionRule", rule)
            a.set(cue, "USoundCue", "bForceStopFarthestThenOldest", more)
            frames = [r.randint(1, 14) for _ in waves]
            lasting.update({w: n for (_, w), n in zip(waves, frames)})
            lasts = r.choice([0.0, 0.0, 0.5, props.get("Duration", 0.0)])
            a.set(cue, "USoundCue", "Duration", lasts)
            numbers += [len(waves), most, rule, more, lasts, *frames, *(a.get(w, "USoundWave", "Duration") for _, w in waves), *asked]
            made.append((cue, settings, place, listener))
        a.write(DICE, struct.pack("<I", seeds[0]))
        a.rolls = c_rolls(seeds[1], 6000)
        listener = made[0][3]
        device = card.fresh(channels, listener)
        card.frames = lasting

        t, out, sounds, started, paused = 10.0, [], {}, 0, 0
        for step in range(44):
            dt = r.choice([1 / 64, 1 / 32, 0.125, 0.25])
            t += dt
            if r.random() < 0.08:
                paused = 1 - paused
            events, count = [], r.choice([0, 0, 1, 1, 2, 3]) if step < 34 else 0
            for _ in range(count):
                if r.random() < 0.12 and sounds:
                    which = r.choice(sorted(sounds.values()))
                    events += [2, which]
                    a.call("FActiveSound::Stop", next(p for p, n in sounds.items() if n == which), device)
                elif r.random() < 0.04:
                    screens = r.randrange(2)
                    events += [3, screens]
                    a.call("FAudioDevice::StopAllSounds", device, screens)
                else:
                    k = r.randrange(len(made))
                    cue, settings, place, _ = made[k]
                    # Often the same place twice, so that two are as far away.
                    part = r.choice([0.0, 0.25, 0.25, 0.5, 1.0])
                    at = [struct.unpack("<f", struct.pack("<f", l + (p - l) * part))[0] for l, p in zip(listener, place)]
                    volume, ui, stays, always = r.choice([1.0, 1.0, 0.5, 0.75]), int(r.random() < 0.15), int(r.random() < 0.2), int(r.random() < 0.1)
                    events += [1, k, *at, volume, ui, stays, always]
                    sound = a.alloc(a.layouts.size("FActiveSound"), "FActiveSound")
                    a.call("??0FActiveSound@@QEAA@XZ", sound)
                    for field, value in (("Sound", cue), ("VolumeMultiplier", volume), ("bAllowSpatialization", 1), ("bLocationDefined", 1), ("bHasAttenuationSettings", int(bool(settings))),
                                         ("bIsUISound", ui), ("bShouldRemainActiveIfDropped", stays), ("bAlwaysPlay", always)):
                        a.set(sound, "FActiveSound", field, value)
                    a.write(sound + a.layouts.field("FActiveSound", "Transform")[0], struct.pack("<12f", 0, 0, 0, 1, *at, 0, 1, 1, 1, 0))
                    if settings:
                        a.write(sound + a.layouts.field("FActiveSound", "AttenuationSettings")[0], a.read(settings, a.layouts.size("FAttenuationSettings")))
                    new = a.call("FAudioDevice::AddNewActiveSound", device, sound)
                    if new:
                        started += 1
                        sounds[new] = started
                sounds = {p: n for p, n in sounds.items() if p in card.sounds()}
            numbers += [dt, paused, count, *events]
            card.frame(t, dt, paused)
            sounds = {p: n for p, n in sounds.items() if p in card.sounds()}
            busy = card.busy()
            out += [len(sounds), len(busy)]
            for k, v in busy:
                w = card.wave_of(v)
                out += [k, card.voices[v][0], sounds[a.get(w, "FWaveInstance", "ActiveSound")], list(lasting).index(a.get(w, "FWaveInstance", "WaveData")), card.voices[v][2]]
        s.add(name, subject, numbers, out)

    alike = {}
    for cue_name, props, parts in sorted(files.cues, key=lambda c: c[0]):
        alike.setdefault(graph(files, props, parts), (cue_name, props, parts))
    r = random.Random(23)
    few = [c for c in alike.values() if 3 <= len(c[2]) <= 14 and "SoundWave'" in str(c[2])]
    loops = [c for c in few if "SoundNodeLooping" in str(c[2]) or "SoundNodeConcatenator" in str(c[2]) or "SoundNodeMixer" in str(c[2])]
    s.each([(f"session {k}", r.sample(few, 3) + r.sample(loops, 2), r.choice([2, 3, 4, 6, 12, 32]), r) for k in range(40)], ask)
    card.as_before()

