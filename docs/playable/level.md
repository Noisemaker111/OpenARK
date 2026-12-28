# The first level

After braking, the first survivor stays online and rests. Both clients continue communicating. The small world advances one simulated second per turn during rest. There are no experience grants. The client waits for the level notification and sends the request to spend one point on health, using the status component the server exported for that pawn.

The client loads its own copy of the cooked status defaults. Replication leaves out unchanged values such as the initial weight limit. The server loads the player level rules, experience ramps and engrams from the game data. A bare ramp without any readable engram entries cannot award engram points.

Every second the owner reports its experience and level. It also reads the sound cue, the notifications on the pawn and controller, both arrays returned on the status component, the available and total engram points, and the current, maximum and original stats after one more second. The status component has its own call table even though it uses the same channel as the movement component.
