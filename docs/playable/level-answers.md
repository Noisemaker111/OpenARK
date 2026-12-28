# How the game judges the first level

[The comparison](../../playable/step_05.py) starts at the end of the walk and keeps the same player. ARK runs its status tick from the first frame of wake, including the time spent getting up and moving. Its timer manager and status component both advance a second at a time while the survivor rests.

The comparison asks at every turn whether the player can level. It checks the experience value, both level fields and the turn on which the server sends the notice. The controller's request must name the status component exported under the player's pawn. ARK's own request handler then spends the point. Both sides advance one more second to include the next status update.

The comparison checks the owner and arguments of the sound, pawn and controller notices, the two arrays the status component sends directly, the point balances and all 36 original, maximum and current values. A failed or missing level request cannot pass.
