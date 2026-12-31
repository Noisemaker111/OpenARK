# Mission players

A mission listens for newly spawned survivors while it is in the world. On replacement of a survivor pawn, the server keeps the controller and creates the new pawn with its own capsule. The controller must still be in the mission's player list. The mission replaces that player's character, restores the current requirements and world indicators, updates any teleport record, applies the mission buff and calls the respawn event if enabled. Death can remove the player from the mission before a replacement exists.

Run `blood test -k 'missions: new pawn'` from the server package with the dedicated server content. This checks the replacement path on the cooked Eel Boss Fight mission while joined and after leaving. It does not test delivery to a remote client or a full fight.
