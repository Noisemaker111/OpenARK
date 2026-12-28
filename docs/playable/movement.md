# Walking after wake

The first survivor continues over the same connection. The headless client presses forward for four frames at 30 Hz and releases for four. It addresses the movement component by name until it gets the server's export. Every acknowledgement and correction must come back on the pawn channel from the named component of that survivor.

Each turn reports the outgoing move, the reply timestamp and any correction flags, the client's resulting location and velocity, and the replicated stamina. A correction replaces the prediction before the next move. An acknowledgement leaves the prediction untouched. The client's prediction alone cannot prove where the server put the pawn.

On a loaded map a standing stock survivor walks from the server's exact position. The timestamp difference, capped by ARK's maximum response time, and the acceleration determine the step. Braking uses the same walking calculation as world simulation. After collision the horizontal distance travelled over the step determines velocity. The server uses the client's predicted location to decide whether to send a correction. Otherwise even a straight walk can appear to move sideways because the client first received a rounded spawn position.

The movement clock handles duplicate packets, rollover and switching bodies in one place. Crouch, prone, jumps, mounts and teleport recovery still have separate handling.

A second stock connection joins during wake. Its account has a different name and ID. The test chooses the nearest distinct player start in view in the same region. The first player must receive that player's join notice. The observer follows the first pawn by its network ID, finds its actor channel from the spawn header and reads the position and linear velocity replicated to a simulated proxy. It continues to report the last values between updates. The owner's movement replies include the component ID so the comparison can check subsequent requests against the export.
