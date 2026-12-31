# Graph nodes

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
