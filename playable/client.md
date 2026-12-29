# The Island headless client

Run `blood run blood-ark-server -- island-evening` with `ARK_DIR` pointing at a local dedicated-server content tree. The small world needs The Island's persistent map. Use a content tree with just the levels being tested. It binds ephemeral loopback sockets, with no game process, Steam service, existing save or recording.

Each of the twelve choices starts with a fresh server and client. The client sends the stock control protocol and reads its controller and player state from actor channels. Once the server requests creation, it sends the choice on the player state and watches for the pawn and its possession. It takes no actor IDs, coordinates or player state from the server's memory.

The command prints tab-separated events for the local comparer. The first two fields are `island` and the region number. The sent control messages have a bit length and byte values. The pawn event has its class and the exact single-precision bits of its received coordinates and heading. These values stay local. A decoder failure or an incomplete exchange returns an error. A successful exchange alone earns no score.

The client uses the existing local test transport and stock item layout. It exercises no Steam authentication, public network or anti-cheat service.
