# Graphs

Family `graphs` has ARK play the graph of every animation blueprint, all 612, with its own nodes, animations and skeleton:
which of its animations are seen, how much and how far on, those that keep step, the states its machines are in, and which moments
come (`UAnimInstance::UpdateAnimation`, twelve steps of different lengths), then the pose of every fourth step
(`UAnimInstance::EvaluateAnimation`): poses laid over each other, by layers from a bone down, added, aimed, and single bones moved,
turned and sized. A blueprint's script does not run: dice set what it would set, in every node it speaks to, so that each choice is
taken and left again. The dice are in the row (`seed...`), and ours roll the same ones. Ours is `anim_graph.blood` (reads the graph),
`anim_play.blood` (plays it) and `anim_bends.blood` (single bones).

What the scripts themselves set is compared by itself (`docs/script-answers.md`, moving bodies). Not asked, and named so in the list: what bends legs to the ground or wheels to the road, as
the body stands in no world (those nodes hand their pose on, as ARK's do then). Two blueprints roll other dice than their own: they
mixed a bone from two animations half a turn apart to the last bit, where the way round is the rounding of the processor. Nothing in
the picture uses the graphs yet: creatures and other survivors need their scripts for that.

```
bash tools/client-answers.sh UAnimInstance::UpdateAnimation      # or EvaluateAnimation
bash tools/client-answers.sh ask graphs                          # asks ARK again, 30 seconds
```
