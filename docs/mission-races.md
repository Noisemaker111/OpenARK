# Race standings

ARK sorts player indices by target checkpoint. It compares finishers by their last checkpoint time. While racing, a tie on a valid target asks the first racer's active mission to compare the pair. The native calculation projects the controller's current pawn onto the segment between checkpoints. Cooked races can override that calculation. The order in which pairs are tested follows the server sort, including its partition for more than eight players.

Run `blood test -k 'missions: race rankings'` in the server package with the dedicated server files. The test initializes two survivors, checks that ranking them reaches the Genesis 2 Race2 override, then records both finish times and checks the faster player ranks first. It does not run a whole race.
