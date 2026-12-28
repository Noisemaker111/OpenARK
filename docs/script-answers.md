# Scripts, proven in bulk

`bash tools/script-answers.sh` runs every script of ARK's list (`ark-server-list/scripts.tsv`) twice: in ARK's own
interpreter, inside the emulator of [stock-answers](stock-answers.md), and in ours (`blood-ark-bpvm`). Both start from the
same object in the same state with the same inputs and the same dice. Nobody names a script to it: it walks the list.

## What is asked

`stock-answers/script_questions.py` reads a script's bytecode (`script_code.py`), makes an object of its class as ARK's own
constructor and the class's cooked values leave it, and varies the parameters and the variables the script reads: by their
type, by the numbers and names the script itself mentions, and with objects of the classes it casts to. A run is kept when it
reaches a statement no run before it did. An event's code sits in its class's event graph, so what counts is what can be
reached there from that event, also what goes on after a delay.

Some branches no input opens: the made-up world has no tamed dinosaur to find, no trace that hits. Those are opened by an
answer given to both interpreters. First every call or cast that found nobody leaves an object instead (what ARK really gave
is compared before that); then the branch itself goes the other way the first time it is reached. What follows is compared
as always, so this proves the code behind the branch, not the native function whose answer was replaced: that one is
compared as it came, and is an entry of its own.

A level's script is asked in its map's file, with the actors standing in it that the script speaks of. An actor a script spawns
is made and put in its place; what its own scripts do as it starts is asked as theirs.

Two parts of our side are made by programs that read ARK's, never by hand: `stock-answers/plain_natives.py` (engine functions
that only read or set a field) and `stock-answers/struct_starts.py` (what each struct's own constructor leaves in it).

Written down for each run: every statement in order, what each left in the variable it sets, what every call was handed, and
what came back.

## What is compared

`script_answers.blood` puts our interpreter in the same state and compares step by step, to the last bit. A script is

- `exact`: every statement that can be reached was, every value could be read, and nothing differed;
- `partly`: nothing differed, but some statement was not reached or some value of ARK's could not be read;
- `differs`: with the first difference, and the native function at it;
- `missing`: it calls a native function ours has not;
- `unasked`: ARK's own code stopped in the emulator, with the native function it was in and what that needed.

A native function counts here by what it gives a script and leaves in its variables. What else it does to the world is judged
as an entry of its own (`stock-answers`).

The first line printed is the count; the rest is what holds the most scripts back, largest first. `--ours` compares again after
a change of ours in seconds; a name runs only the classes with it in their path.

## Where the result goes

`.github/workflows/scripts.yml` does it at most once an hour, when a merge touched either interpreter, in ten parts beside each other,
and keeps the verdicts on the branch `script-verdicts`. `ark-server-list` marks a script exact by them: by its own package and
name, and only when it is also present (something of ours starts it and it lacks no native function).
