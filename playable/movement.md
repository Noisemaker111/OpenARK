# Walking after wake

The first survivor continues over the same connection. The headless client presses forward for four frames at 30 Hz and releases for four. It addresses the movement component by name until it gets the server's export. Every acknowledgement and correction must come back on the pawn channel from the named component of that survivor.

Each turn reports the outgoing move, the reply timestamp and any correction flags, the client's resulting location and velocity, and the replicated stamina. A correction replaces the prediction before the next move. An acknowledgement leaves the prediction untouched. The client's prediction alone cannot prove where the server put the pawn.

On a loaded map a standing stock survivor walks from the server's exact position. The timestamp difference, capped by ARK's maximum response time, and the acceleration determine the step. Braking uses the same walking calculation as world simulation. After collision the horizontal distance travelled over the step determines velocity. The server uses the client's predicted location to decide whether to send a correction. Otherwise even a straight walk can appear to move sideways because the client first received a rounded spawn position.

The movement clock handles duplicate packets, rollover and switching bodies in one place. Crouch, prone, jumps, mounts and teleport recovery still have separate handling.

A second stock connection joins during wake. Its account has a different name and ID. The test chooses the nearest distinct player start in view in the same region. The first player must receive that player's join notice. The observer follows the first pawn by its network ID, finds its actor channel from the spawn header and reads the position and linear velocity replicated to a simulated proxy. It continues to report the last values between updates. The owner's movement replies include the component ID so the comparison can check subsequent requests against the export.

A dual packet contains two timestamps, accelerations, views and flag sets. Only the last part carries a position. On a free walk the server integrates the two in order and sends one reply. Receiving a duplicate must advance neither the clock nor the survivor. When a free walking frame exceeds 50 milliseconds the server advances by half the remaining time, up to 50 milliseconds at a time. Each part brakes and moves using the velocity left by the last sweep. The last part alone can trigger a reply. Landing also uses the actual move time for horizontal velocity.

A floor sweep measures the height under the round end of the capsule, including where a hillside touches it off centre.

Tall placed pieces such as standing torches use their cooked collision just as walls do. An open door leaves the opening clear. A low object that the capsule can clear at step height need not stop the player. For a blocking face, the space left before impact depends on sweep length. The remaining displacement slides along the upright wall, and the second sweep uses its own length.

On contact the server can use the client's predicted slide within the position error limit after sweeping it against the piece. For trees and rocks it checks every visible instance along the step and under the capsule, including instances beyond the creature collision cutoff. It keeps the packet together when the capsule meets one, checks horizontal travel against speed and elapsed time, checks step height and ground clearance, and tests the line between capsule centres before resolving the reported move. The next step starts with horizontal velocity measured over the actual move time.

A rejected prediction still leaves a player standing on the rock. When integrating a move from input, the survivor capsule checks the full set of visible instances. It tests the raised path and the face beneath the destination against the player’s slope limit. A blocking face redirects travel along the obstacle. A terrain floor farther down cannot pull the capsule through the rock. Harvesting the rock removes it from these checks.

This uses the speed and line checks in ARK's `ExecuteStoredMoves` for contact. ARK gates that shortcut on server load and other conditions. Blood selects by contact, so matching a walk in a recording does not establish identical collision response. The scored walk still covers only a clear stretch of ground.

A walking correction on a named static surface carries the component the server found under the capsule. A landscape hit keeps the tile selected by the actual sweep or line test and the full export path from its map package. A mesh hit uses the source of its collision face. Both use world coordinates. A client-supplied base is never enough to select one. This covers static support, leaving corrections on moving bases and mounts for separate checks.

A piece placed next to a standing survivor can overlap the capsule before the next move. When the player tries to walk into that face, the server checks a new starting position along the collision normal, using the penetration depth and ARK's extra clearance. The move continues from there only if the displacement is clear. The separation adds no walking speed. A player already walking out of the overlap can keep going.
