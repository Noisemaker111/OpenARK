# Waking on The Island

The game picks an animation before the new body has a controller. Its first-spawn check gets a null controller and the pawn plays the ordinary wake animation. Later, possession still tells the player that this is their first spawn. Those are separate decisions.

The [headless client](../../blood-ark-server/island_evening.blood) continues with the first region after possession. It acknowledges the pawn by its network ID. The inventory begins with no ID of its own, so the request names the default component under that pawn. The client verifies the owner and name when the server exports it.

It reads the initial animation flags, level, experience, maximum and current values, the inventory replies including slot, quantity and item identity, and the weapon's links to the survivor. It requests the default weapon on the pawn channel and follows the same body through 18 simulation frames at the server's normal rate. This takes the test beyond the half-second wake timer. Only the score can grant a pass.

The server reads the inventory template on the cooked player class, including its default engram flags and ordinary items. The ordered first reply contains the Torch, Stone Pick and Note recipes and the Specimen Implant. Reapplying the list preserves existing items and their IDs. Simulations that never load a content directory keep their fixture inventory.
