# Calls and values on the wire

Family `wire` asks all 792 calls between a client and its server and all 660 values the server keeps in step. Nobody lists
one: `registry.py` runs ARK's own registration code, as the game does when it starts, and that makes every class with its
calls, values and words. Each call then gets made-up words; ARK writes them, reads them back and says which number the call
has. Each value arrives in a bunch and ARK puts it into an object.

The client has one way in and out for all of them (`blood-ark-client/wire_values.blood`), and what each is made of in
`wire_tables.blood`, which `client-answers/wire_tables.py` writes from the same registration. Send a call with
`wire_send("AShooterPlayerController", "ServerCraftItem", [...])` and read one with `wire_hear`: never number or write one by
hand. The same command writes `ark-client-list/wire.tsv`, and `blood run ark-client-list -- wire` puts that on the list.

A call we send is exact when its number and its words are. A call we answer has a third part, what it does, which is a
function of its own (`..._Implementation`) and is asked like any other. The values are compared and right, but stay "present"
on the list while the client still reads those it uses in its own older way.
