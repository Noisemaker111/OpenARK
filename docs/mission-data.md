# Mission data subscriptions

The map's mission data buff names the mission classes that listen for a survivor's saved progress. Their class paths are soft references, so reading the package imports alone misses them. The server loads these classes with the buff's dependencies. Each buff schedules its own ten-second timer. When it expires on the server, the class defaults receive the buff in subscription order. No active mission is required.

Run `blood test -k 'missions: subscriptions'` in the server package with the dedicated server files. The test checks the cooked Genesis subscriptions before and after the deadline and checks for script faults. It does not check saved progress across a server restart or replication to clients.
