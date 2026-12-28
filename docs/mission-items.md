# Mission items

A mission calls `SpawnMissionItem` with an item class and an optional dropped actor class. The actor belongs to that mission instance, even when another instance of the same mission is running. The server places the stack on its normal ground channel and checks each pickup against the player's active mission when the dropped class requires it. A successful inventory transfer notifies the owner, its current module and then the dropped actor before destruction.

Run `blood test -k 'missions: drops'` in the server package with the dedicated server files. It checks the cooked Maze key, refusal for a different mission, inventory transfer, the key's pickup script, deactivation and expiry. The test passes a world transform directly. It does not cover ground projection, saving custom item data across a reload or solving the escape room.
