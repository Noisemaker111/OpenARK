# Aquatica rifts

Run `blood test -k 'rifts: Aquatica'` from the server package with the dedicated server content installed. The test reads the cooked rift sublevel, places the linked actors and loads both class and volume tier assets. It advances the world clock through the volume's first spawn check, charging, activation, selection of the first wave and closure for inactivity.

A level links rifts by export index. A tier referenced inside a link is an imported data asset. The loader resolves it to the same object as a reference from a class. When the volume supplies tiers, its matching weight array goes with them.

A rift that charges notifies its scripts of charging first, then of the initial zero charge. The last change to full charge precedes activation. Closing sets the state to inactive before asking to reset charge, so the charge setter leaves the old value alone. The test checks that ordering through the resulting state.

This test stops at the server interpreter. It does not prove creature placement, combat, rewards or replication.
