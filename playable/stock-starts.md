# Checking a first spawn

The [stock chooser](../../playable/stock_starts.py) reads The Island's starts from the local map and runs the server's own selection code in memory. It gives each region one roll in every slot of its first draw. For every result it passes the position and rotation through ARK's own network writers and readers. The result is a set of allowed coordinates and headings per region, including network rounding.

With the [stock answers environment](../stock-answers.md) and `ARK_CONTENT` set to the cooked Content directory, run `PYTHONPATH=stock-answers python3 playable/stock_starts.py` to see counts. No map values are saved. The comparison requires the client to receive creation, request a region, get a pawn at an allowed transform and receive possession, in that order, for all twelve regions.

This question covers an empty first arrival. It has no other bodies, obstacles or previous start history. It cannot prove a later respawn, character configuration, a full join or the evening by itself.

The headless client supplies the empty world with a fresh clock and a random start draw when the creation request goes out. The same inputs go to ARK. The client still has to receive the actual pawn, its position and its facing over the socket. Reading the server's chosen start would miss mistakes in the wire format.

The stock construction path must register the player subclass of the status component. The engine then initializes its values before possession. The comparison refuses an uninitialized component. ARK fills the network copy of those values separately, when it synchronizes status for the player.

[The spawn comparison](../../playable/step_02.py) runs the live request for each region from the joined state. It checks the entire sequence of creation calls, all colour channels and sliders, the links between controller, state and body, the player and team IDs, the account fields, the position and both turns. The stock pawn must stand on a real start in the requested region. Each alternate choice is undone after its answers are copied. Region zero keeps its controller and body for the rest of the evening.

A start gives the centre of the standing capsule. Until the first ground query hits terrain, the floor used by movement is one capsule half-height and the normal floor clearance below that point. Storing the centre as the floor lifts a survivor on the second horizontal move on a map without a landscape tile.
