# Comparing a walk

The [movement comparison](../../playable/step_04.py) continues the first player's controller, pawn, clock, inventory and status after wake. It reads the capsule and walking defaults from the cooked pawn. In the small world without a landscape tile, the horizontal floor sits below the chosen start by the standing capsule half-height plus clearance. ARK must find it during movement registration. Adding the floor later loses the first step.

ARK's bit reader checks each movement component reference, call index and length. The first move names the component under the possessed pawn. Later moves must use the ID that the owner received for that component. The game runs ServerMove, the status tick, replicated value sync and the adjustment sender on every request. The comparison checks the owner's acknowledgement or correction and stamina each frame.

Another account sees the walking survivor as a simulated proxy. The game gathers that survivor's movement and writes and reads it through its own movement serializer. At the normal pawn update frequency on a 30 Hz server, every second frame holds the previous value. The observer must receive the same position and speed, including coming to a stop. Missing frames, unsupported replies and unanswered stock calls leave the step open.

This walk covers acceleration and braking on level ground. It does not measure jumping, moving platforms or the shape of The Island's landscape.
