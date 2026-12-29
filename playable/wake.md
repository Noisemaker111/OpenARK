# Waking on The Island

The game picks an animation before the new body has a controller. Its first-spawn check gets a null controller and the pawn plays the ordinary wake animation. Later, possession still tells the player that this is their first spawn. Those are separate decisions.

The [headless client](../../blood-ark-server/island_evening.blood) continues with the first region after possession. It acknowledges the pawn by its network ID. The inventory begins with no ID of its own, so the request names the default component under that pawn. The client verifies the owner and name when the server exports it.

It reads the initial animation flags, level, experience, maximum and current values, the inventory replies including slot, quantity and item identity, and the weapon's links to the survivor. It requests the default weapon on the pawn channel and follows the same body through 18 simulation frames at the server's normal rate. This takes the test beyond the half-second wake timer. Only the score can grant a pass.

[The Wake comparison](../../playable/step_03.py) reads the three requests with ARK's bit reader. It checks the possession target, the named inventory, every item and the order of the replies, and carries a one-to-one mapping between generated item IDs into later steps. The same survivor's status component supplies the starting level, experience and all 24 maximum and current values.

The stock world's timer manager runs the equipment and animation callbacks. The comparison observes requests for tick registration and immediate replication at the boundary of the emulated world. No engine worker pool or network driver runs there. The player must finish alive, awake, in control and linked to the weapon that ARK actually created. A missing weapon package or component leaves the step open.

The server reads the inventory template on the cooked player class, including its default engram flags and ordinary items. The ordered first reply contains the Torch, Stone Pick and Note recipes and the Specimen Implant. Reapplying the list preserves existing items and their IDs. Simulations that never load a content directory keep their fixture inventory.

The initial item comparison also checks blueprint, engram, removal and display flags, the exact durability and the implant's three identity strings. A client that skips the optional weapon stats will read subsequent notification flags from the wrong bits. The implant identifies the survivor, including the character name when that differs from the login name.
