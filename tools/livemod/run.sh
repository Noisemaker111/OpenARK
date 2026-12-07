#!/bin/sh
# The experiment map for live mod installs (tools/livemod/dev.sh start): The Island with
# the panel's settings, no mods, its own save and ports, and the dev builds of arkfix and
# livemods. Not one of the panel's maps; its url.txt is the Island's URL minus mods.
cd /srv/ark/server/ShooterGame/Binaries/Linux || exit 1
export LD_PRELOAD="/usr/lib/x86_64-linux-gnu/libjemalloc.so.2:/srv/ark/livemod/src/target/release/libarkfix.so"
export MALLOC_CONF="dirty_decay_ms:0,muzzy_decay_ms:0"
export ARKFIX_LIVE_SETTINGS=/srv/ark/livemod/state/live-settings.kv
exec /usr/bin/stdbuf -oL -eL ./ShooterGameServer "$(cat /srv/ark/livemod/url.txt)" -ansimalloc -server -log=LiveModTest.log -FORCELOGFLUSH -NoBattlEye -AltSaveDirectoryName=LiveModTest -ConfigsUseAltDir -automanagedmods -nitradotest2
