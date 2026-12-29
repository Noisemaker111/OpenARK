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
function of its own (`..._Implementation`) and is asked like any other. A value is
exact when it is read and kept as ARK does. What ARK runs when one changes (`OnRep_...`) is an entry of its own, "change it
shows".

The client takes in the values of every actor and part the server tells of (`net_values.blood`), and picks those it shows by
name. The wire only names the Blueprint a thing is made from; which of ARK's classes that is a child of, the game's own files
say (`net_classes.blood`). Values that come before that is looked up wait for it.

For actor messages the bound passed to the wrapped integer reader is one past the field count.
The count includes the fields added by cooked classes. Server requests still occupy their slots.

Cooked client and multicast calls can use native types absent from the native wire table.
Run `blood run blood-ark-client -- script-calls <packages> --types <Content>... > /tmp/script-types`
with the package list used for the client script bindings. Pass that file to
`client-answers/wire_tables.py /tmp/script-types` in the question environment. The generator asks
ARK's registration routines for the enum sizes and nested structures in `wire_script_types.blood`.
Run the same scan without `--types` to check which signatures the client can decode.
