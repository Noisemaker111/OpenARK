# Client answers

The launcher sources each family in `client-answers/setup/*.sh` with `phase=ask` or `phase=compare` and the arguments for that phase.

Our client checked against ARK's own functions. The real function of `ShooterGame.exe` is run on an input in an emulator,
its answer is written down, and the Blood function that does the same job is given the same input. No game, window,
graphics card or recording is involved.

```
bash tools/client-answers.sh                                   # every function
bash tools/client-answers.sh FLinearColor::ToFColor            # one, by its name or a part of it
```

It prints the inputs where ours differs from ARK, with both answers, and names the file with all of them. Only the particle effects
need game files, which are fetched the first time. After the first build only what you changed is built.

## To close a function

1. Run the command with its name.
2. Change the Blood function `answer_like_ark` (`blood-ark-client/stock_answers.blood`) calls for it.
3. Run it again until no answers differ.

`nothing of ours answers this yet` means the client has no function for that job: write it, then call it there. Never do
the work inside `answer_like_ark`: it may only ask the code the client itself runs. `answers/` is what ARK said: never edit it.

## To add a function

Add a `@family` to `client-answers/client_questions.py`, or a `<subject>_questions.py` beside it (it is found by itself), run `bash tools/client-answers.sh ask <family>`, and add the
function to `answer_like_ark`, or a `<subject>_like_ark` in a file of its own that it asks, so that two batches at once do
not change the same lines. The emulator is the server's (`stock-answers/`, `docs/stock-answers.md`): a call or a value
nobody filled in is an error with its name, never a guess. Asking fetches nothing: it needs the client program and its
symbols, which `openark pdb client src <any function>` puts in place. The sky and the clouds are libraries of their
own (trueSKY, `SimulSky_MD.dll` and `SimulClouds_MD.dll`): their families are in `sky_questions.py` and
`clouds_questions.py`, `ask sky [family]` and `ask clouds [family]` ask them, and `bash tools/ark-client-list.sh` puts them
in place. The clouds' calls of trueSKY's maths library run that library's own code (`beside` in `sky_libraries.py`), so a
third one is loaded the same way. The game's own sky sequences they are asked with are fetched the first time. Those files never go in git, and neither
do bytes of the game's animations: `packed_keys` makes tracks up in each of ARK's formats. An input called `track...` is
all the numbers that follow, the track's own 32-bit words.

## Particle effects

Family `effects` has ARK play every particle effect of the game for thirty ticks, from the effect's own cooked file
(`bash tools/effect-files.sh`: 290 MB from the free server, seconds, once). The effect is moved, turned and stretched while it
plays. After some of the ticks both sides say how many particles there are and a sum over every bit of all of them since the
start, so an effect is the same to the last digit in every tick or it differs. A `%=` line names each effect its answer proves:
how its particles are born, move, turn, grow, take their colours and die. How they are drawn is family `drawn`. Ours reads the same
files (`blood-ark-client/particle_asset.blood`) and plays them (`particle_system.blood`, `particle_emitter.blood`,
`particle_modules.blood`). An effect with a part ours has not built yet answers nothing: `ParticleFlow.unplayed` names the part.

A third of the effects have emitters whose particles the graphics card moves. ARK makes those ready when it loads the effect:
it bakes their settings into tables and packs them in rows of colours (`particle_table.blood`, `particle_card.blood`). From then
on it only brings new particles into the world and hands the card what changed (`particle_card_flow.blood`). All of that is in
the sum, number for number as the card is given it.

What the card then does with them is a second function, `FFXSystem::SimulateGPUParticles`: how many particles live, their middle,
its speed and how far they spread. ARK's compiled shader is run on what ARK hands over, instruction by instruction and without a card
(`shader.py`, `particle_card.py`); ours runs the same shader on a card in software (`gpu_particles.blood`, `particle_forces.blood`).
An effect on the card is proven when both functions say the same. Three things a card decides for itself, and both sides have them
alike: it multiplies and adds in one step, it cuts off what a half float cannot hold (Direct3D's rule), and between two colours
of eight bits it counts in 256ths. Where a hundred particles are far apart after ten ticks because of one last bit in the
fourth, the effect counts as different. ARK's shader file may not go to GitHub, so a run on a T3 box writes what our card said
to `client-answers/card-moves.tsv`, which goes in git. It counts on GitHub as long as the particles' code is what it was: after
a change there, run the second command below and commit that file.

Family `drawn` has ARK draw each of those effects after ticks 3, 8 and 22, and one that shows nothing at any of them after every
tick until it does, up to tick 120. ARK's own `FParticleSystemSceneProxy::GetDynamicMeshElements` and `GatherSimpleLights` run on
the playing effect, seen from one place (`particle_draw.py`), and a sum is taken over all they hand the card: every corner of
every sprite in the order they are drawn, the place, turn and pictures of every mesh, what the shaders are told of the emitter,
where the card finds the particles it moves, and every light. Ours is `particle_draw.blood` and `particle_draw_mesh.blood`. Two
things are given, not asked: every material lets light through (ARK sorts only those), and every mesh has one part. The pixels
themselves are not in it.

```
bash tools/client-answers.sh UParticleSystemComponent::TickComponent   # every effect, 16 seconds
bash tools/client-answers.sh FFXSystem::SimulateGPUParticles           # those on the card, moved by it, 30 seconds
bash tools/client-answers.sh FParticleSystemSceneProxy                 # every effect drawn, and its lights, 6 seconds
bash tools/client-answers.sh ask drawn                                 # asks ARK to draw them again, 4 minutes on 4 cores
bash tools/client-answers.sh ask effects                               # asks ARK again, 4 and a half minutes on 4 cores
```

`client-answers/particle_defaults.py <folder of effects>` writes `particle_defaults.blood`: what ARK's constructors leave in
every particle class. Run it when a class of ARK's is newly read.

## Meshes

Family `meshes` runs ARK's own `UStaticMesh::Serialize` on every static mesh of the game (`client-answers/mesh_questions.py`), on an
archive that hands it the file's bytes, and writes down what it then holds: levels, sections, links, bounds, screen sizes and distance
fields. ARK reads each file to its last byte. The free server's copies (`bash tools/mesh-files.sh`, 2 GB) say all that but the points
and triangles, which only a player's copy has. The Island's maps hold such a copy of each mesh they place, 396 of the list
(`bash tools/world-files.sh --whole`): of those every point, tangent, texture place, colour and corner is compared too. A mesh without
a player's copy stays unproven: its shape's file is not here. The players' files may not be on GitHub, so a comparison on a T3 box
writes our numbers to `client-answers/mesh-shapes.tsv`, which goes in git and counts there as long as our reader is what it was. Meshes the list leaves out are not asked: one of them, an empty whip without a single level, ours refuses to read.
Not compared: the index lists for depth, wire frames and tessellation, and the 1,460 bytes of a SpeedTree's wind, which ours passes over.

```
bash tools/client-answers.sh UStaticMesh::Serialize                  # every mesh but its shape
bash tools/client-answers.sh FStaticMeshLODResources::Serialize      # the shapes there are
bash tools/client-answers.sh ask meshes                              # asks ARK again, under a minute
```

## Materials

Family `materials` asks ARK about every material of the game, from the material's own cooked file and the parents and functions it
names (`bash tools/material-files.sh`: 242 MB from the free server, once; those copies say all a material says and leave out only
its compiled shaders). ARK's own code makes the material, loads it (`UMaterial::PostLoad`, `UMaterialInstance::PostLoad`) and then
says whose shaders draw it, answers all 60 questions `FMaterialResource` has (how it blends, is shaded, on what it is worn), the
value of each of its parameters (numbers, colours, textures, fonts, switches, masks) and the textures its shaders count. Many
values come as one sum over their names and bits, so a material is the same in all of it or it differs. It is asked as players have
it: shader model 5, high quality, the usual surfaces. What the compiled shaders paint is not in it: the list has the shaders and
the drawing as entries of their own. Ours is `material_worn.blood` (the parameters) and `material_rules.blood` (how it is drawn),
the same code the land is drawn with. The functions, collections and parents the materials name are listed in
`client-answers/material-parts.txt`; a file missing from it is named as not found by the comparison and by `ask`: add it there.

```
bash tools/client-answers.sh UMaterialInstance::GetScalarParameterValue   # every material, about 15 seconds after the build
bash tools/client-answers.sh ask materials                                # asks ARK again: a minute or two at a time, and the same
                                                                          # command goes on until it says how many it asked
```

ARK's function `UMaterial::GetScalarParameterValue` walks hundreds of nodes for one name, and hundreds of instances ask one master
the same. So ARK's own answer of a master is kept for the next instance that asks it (`Materials.listen`).

## Animations

`bash tools/animation-files.sh` reads what every sequence and montage of the game says into `~/.cache/openark/animations`
(five minutes, once; `ask moments montages` needs it): how long it is, what happens when, and how a montage is put
together. ARK plays one of each different sort with its own numbers, a whole `UAnimInstance::UpdateAnimation` a frame over
ARK's own nodes, and says where everything is, how much of it is seen, who was told what, and each moment that came, in
order. Family `moments` has the sequences alone, `montages` the montages: whole ones from beginning to end, and sessions
in which up to three at once are started, stopped, told to jump, to go on elsewhere and to turn round. A `%=` line names
the animations one answer proves: when things happen in them, not how their bones move or what a moment then does. Ours
are `blood-ark-client/anim_moments.blood`, `anim_montage.blood` and `anim_body.blood`; that the client reads the files
right (`anim_files.blood`) is asked with the files themselves:

```
client animation-files <Content folder> client-answers/answers/moments.tsv client-answers/answers/montages.tsv
```

Family `poses` has ARK pose every bone of every sequence at five moments of it, from the sequence's own file
(`bash tools/pose-files.sh`: 1 GB, seconds, once): `UAnimSequence::GetAnimationPose`, on a body with just the bones of the
skeleton it was made on, at rest where that rests. An answer is three numbers a moment: how the bones are turned, where they are and how large, each number times
a weight of its own, as a part of all of them together. So a bone that is off by a millionth of all is not seen, and one that is
off by more is. Sequences that are laid over another pose (`adds`) are asked as what they lay over it. Not asked: bodies with other
proportions than the skeleton's. Ours is `anim_pose_at` (`blood-ark-client/ue4_anim.blood`),
which every body in the picture is posed with. Two films of the ending are too large to take apart (`%!`).

```
bash tools/client-answers.sh UAnimSequence::GetAnimationPose   # every pose, 20 seconds
bash tools/client-answers.sh ask poses                         # asks ARK again, 90 seconds on 4 cores
```

Family `slots` has ARK say what every montage makes of its sequences, from the same files: `UAnimInstance::SlotEvaluatePose`
on a body at rest, with the montage whole, seen by a third, twice at once and more than whole, and where a piece meets the
next or else at its end. That holds the pieces and their speeds, what is laid over what lies below, and the first bone, which
a montage that carries whoever plays it holds still. An answer is the same three numbers. Ours is `AnimBody.slot_pose`
(`blood-ark-client/anim_bones.blood`). Not asked: how two different montages mix, and how far one carries.

Family `spaces` has ARK walk over every blend space, the same way: animations laid out by how fast somebody runs, which way, or
where they look. Twenty steps each, of different lengths, inside and beyond its edges, forward or backward, sometimes with
another that leads (`UBlendSpaceBase::TickAssetPlayerInstance`): which animations are seen, how much, at which second of each, and
which of their moments come. The pose of every fifth step is `FAnimationRuntime::GetPoseFromBlendSpace`. The functions inside are
asked by themselves too. Ours is `blood-ark-client/anim_space.blood`. No blend space of the game's says how fast single bones follow
(`PerBoneBlend`), so that is not asked, and ours has no such thing.

```
bash tools/client-answers.sh BlendSpace        # all but the pose's own files, seconds
bash tools/client-answers.sh ask spaces        # asks ARK again, 20 seconds
```

Family `graphs` has ARK play the graph of every animation blueprint, all 612, with its own nodes, animations and skeleton:
which of its animations are seen, how much and how far on, those that keep step, the states its machines are in, and which moments
come (`UAnimInstance::UpdateAnimation`, twelve steps of different lengths), then the pose of every fourth step
(`UAnimInstance::EvaluateAnimation`): poses laid over each other, by layers from a bone down, added, aimed, and single bones moved,
turned and sized. A blueprint's script does not run: dice set what it would set, in every node it speaks to, so that each choice is
taken and left again. The dice are in the row (`seed...`), and ours roll the same ones. Ours is `anim_graph.blood` (reads the graph),
`anim_play.blood` (plays it) and `anim_bends.blood` (single bones).

Not asked, and named so in the list: what the scripts themselves set, and what bends legs to the ground or wheels to the road, as
the body stands in no world (those nodes hand their pose on, as ARK's do then). Two blueprints roll other dice than their own: they
mixed a bone from two animations half a turn apart to the last bit, where the way round is the rounding of the processor. Nothing in
the picture uses the graphs yet: creatures and other survivors need their scripts for that.

```
bash tools/client-answers.sh UAnimInstance::UpdateAnimation      # or EvaluateAnimation
bash tools/client-answers.sh ask graphs                          # asks ARK again, 30 seconds
```

Family `graph_nodes` hears the same graphs from inside: what each node, and each function the nodes work with, does by itself while
ARK plays. For each function up to 40 graphs that have most of it: which nodes begin, how much each lets be seen of those below it,
the pose it hands on, the bone it bends and where to, the state a machine goes to, the bones a layer covers. An answer goes through
every such node in every step. ARK begins a call anew when it first has to make a constant of its own; what the broken-off run said
is not counted twice. Ours is `PoseFiles.play_nodes` (`stock_answers_nodes.blood`), which reads it off the graph that plays.

Not asked: `FPoseLinkBase::Update`, which ARK built into those that call it, so nobody can hear it; the `CacheBones` functions, which
only number bones anew when a body shows fewer of them; and, as above, legs on the ground and wheels.

```
bash tools/client-answers.sh FAnimNode_StateMachine              # or any other function's name
bash tools/client-answers.sh ask graph_nodes                     # asks ARK again, 20 seconds
```

In the picture the hands with a tool in them play this way (`tool_hands.blood`): the tool's own montages over the sequence its
animation blueprint rests in. That blueprint's nodes are read (`anim_graph.blood`), its script is not run yet. Creatures and
other survivors still show one of two sequences (`live_creatures.blood`).

## Sounds

`bash tools/sound-files.sh` reads what every cue, wave and sound class of the game says into `~/.cache/openark/sounds`
(three minutes, once; `ask cues` needs it). The game has 5,872 cues but only 493 different trees of sound nodes: ARK plays
each of those for some seconds, with its own numbers, from another distance each time, with waves that end and a second
start, and answers with every wave that is heard. The 21,183 waves are asked the same way, each played by itself: those that
say the same of loudness, pitch, repeating, class and distance share an answer. That proves how a wave is played, not the
samples of its recording, which the free server's files do not hold (family `recordings` asks our decoder), nor its subtitles or
how it is streamed. A `%=` line of `answers/cues.tsv` names the sounds one answer is about: a cue is
exact by it, a wave only compared in part. An answer is asked with the cue's numbers in it; that our client also reads the
files right is asked with the files themselves:

```
client cue-files <Content folder> client-answers/answers/cues.tsv
```

Family `mixes` asks how loud, how high and how filtered every sound class is, and the equaliser, after each step of a
session in which mixes are pushed, popped, faded and called up by the sounds that play (`blood-ark-client/sound_mixes.blood`):
the game's own classes and mixes, and made-up ones for what those never do.

Family `player` asks all of it together: `FAudioDevice::Update` over sessions in which the game's own cues start, are
stopped, are held while the game is paused and push each other off a sound card with few voices
(`blood-ark-client/sound_player.blood`). After each frame both sides say which voice plays which wave of which sound. ARK's
own code decides everything; only the sound card is made up: a voice ends after so many frames.

Family `calls` asks what the game does with sounds (`blood-ark-client/sound_calls.blood`): the functions of `UAudioComponent`,
`PlaySoundAtLocation` and `PlaySoundAttached`, each in sessions of its own, called in every order on the game's own cues.
After each frame both sides say which sounds are held and which play, and all a voice is told.

Family `rooms` asks what the places of a map do to its sounds (`blood-ark-client/sound_rooms.blood`): who listens walks
through rooms with a loudness and an echo of their own while scripts switch echoes on and off, and both sides say what is left
of a sound and what the sound card is told of the echo. Whether a place is inside a room is given, not asked: that is the map's
geometry. The echo itself is made by a library of Microsoft's.

Family `recordings` asks for every sample of a recording: `FVorbisAudioInfo::ExpandFile` with the three Ogg Vorbis libraries
the game ships, which `ask` fetches, on streams made for it: every rate and number of channels the game's have, coarse to
fine (`blood-ark-client/vorbis.blood`). The game's own recordings are not public and not in the free server's files.

Family `speakers` asks how loud each speaker plays each channel of a heard wave, with its pitch and low-pass filter, for
every set of speakers ARK knows (`blood-ark-client/sound_speakers.blood`). The game leaves where a sound lies between two
speakers to `X3DAudio1_7.dll`, a library of Microsoft's; `ask` fetches that and runs it beside the game.

The kinds no cue uses (`Switch`, `Mature`, `GroupControl`, `SoundClass`, `WaveParam`, `DialoguePlayer`) are not played: a
mod's cue with one is an error with its name.

## Calls and values on the wire

Family `wire` asks all 792 calls between a client and its server and all 660 values the server keeps in step. Nobody lists
one: `registry.py` runs ARK's own registration code, as the game does when it starts, and that makes every class with its
calls, values and words. Each call then gets made-up words; ARK writes them, reads them back and says which number the call
has. Each value arrives in a bunch and ARK puts it into an object.

The client has one way in and out for all of them (`blood-ark-client/wire_values.blood`), and what each is made of in
`wire_tables.blood`, which `client-answers/wire_tables.py` writes from the same registration. Send a call with
`wire_send("AShooterPlayerController", "ServerCraftItem", [...])` and read one with `wire_hear`: never number or write one by
hand. The same command writes `ark-client-list/wire.tsv`, and `blood run ark-client-list -- wire` puts that on the list.

A call we send is exact when its number and its words are. A call we answer has a third part, what it does, which is a
function of its own (`..._Implementation`) and is asked like any other. The values are compared and right, but stay "present"
on the list while the client still reads those it uses in its own older way.

## What a verdict says

`client-answers/verdicts.tsv` (not in git) has a line for each number of each function: how many answers are the same,
differ or could not be asked, and how many of the function's basic blocks the questions went through. A function without
differences is exact on what was asked and no more. `blood run ark-client-list -- match` counts it as exact.

A line whose first word is a package (`/Game/...`) is one of the game's own files, and its second the function whose answers
are about it. That compares one part of the file, not the file: `content_parts` (`ark-client-list/content.blood`) names every
part there is for each kind (when an animation's moments come, how its bones move), with the functions that compare it, or none
when nothing asks it yet. A file is exact only when all its parts were compared; until then the list says "compared in part",
and under the totals how many files each part was compared for. Asking something new of a kind of file adds its function there.

## Texts

Family `texts` asks how large every text of a screen is in its font. Family `wraps` lays every text that goes on the next
line where it does not fit in seven widths and three screen sizes, and answers with the size and where each line starts and
ends (`blood-ark-client/umg_text_flow.blood`). Where a line may break at all is part of the question: ARK reads that from a
rule file of its own (`line.brk`), and so do we (`line_rules.blood`; a test asks it for every one of those texts). The words
of Thai, Khmer, Lao, Burmese, Chinese and Japanese, which ARK finds in dictionaries, are not looked up yet.
The room a screen keeps for such a text is still that of one long line.

## Screens

Family `screens` has ARK lay out and paint every screen it has cooked, whole, on a glass of 1920 by 1080 (`screen_questions.py`):
the tree is made from the cooked file with ARK's own constructors, `SynchronizeProperties` and `RebuildWidget`, and
`SWidget::Paint` of its first element writes down what it draws. One answer is one thing drawn: its layer, place, size, turn,
clip, colour, picture and how that is cut, or its text, font and size; for an element that draws by itself, each picture on its
canvas. Ours is `slate_paint.blood`, which the client shows its screens with (`slate_show.blood`). A cooked screen is exact when
everything on it is the same. Nothing of the game itself is on them: a list is empty and a text is the asset's own.

`tools/client-answers.sh SWidget::Paint` compares them in under a minute; the files come from the free server
(`tools/screen-files.sh`). Painting them all again takes ARK's code an hour, one screen a few seconds:
`python client-answers/screen_questions.py <out.jsonl> <part of a screen's name>`.

Eight still differ. Five have texts in a font *file*, whose letters ARK's FreeType makes a pixel wider or narrower than the
file says (`CookingUI`, `SteamInventoryPopupUI`, `SubtitlesUI`, `SponsoredModsUI`, `AdminManagement`); two have texts with
colours or pictures inside (`TutorialUI`, `PauseMenu`); and of `ToolTipWidgetPrimalDinoExtended` we also draw the texts on its
bars, which the answers do not hold.
