# Animations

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
