# Functions the answers hang on

Whoever has ARK paint a whole screen or play a whole effect asks hundreds of its functions at once. `client-answers/reached.py`
finds out which, for every kind of thing that is asked whole:

1. `ran` notes every function of the client's list that runs while ARK makes, plays and paints one.
2. `without` does one again with each of those made to do nothing. If a number of ARK's answer changes, the function was asked.
   One without which nothing changes, or ARK's code only stops, is not counted. Functions with the same instructions are one in
   the program, so none of those is either.
3. `write` puts them in `%=` lines beside the answers: with every screen it runs in that ours draws the same, or with twenty
   effects, calls or values spread over all. It stops being proven when one of them differs.

```
python client-answers/reached.py effects ran        # goes on where it stopped; 15 minutes in all, then `without`, 3 minutes; `animations` takes 90 s and 40 s
bash tools/client-answers.sh                        # the lines count once this has compared everything
```

Run with the emulator's Python (`/var/tmp/stock-answers/venv/bin/python`), after a whole comparison: only what ours answers the
same is taken. A new kind of thing is a class like `Effects`: its subjects, and what ARK says of one (`told`). The generated sheets (`native-*.tsv`) are not touched: ARK's direct answer to a function
stays asked, proven here or not. Asking a family again keeps its lines; run the three steps again when what is asked changes.

A function no player can meet is named with its reason instead: `left_out_reason` (`ark-client-list/families.blood`), and
`blood run ark-client-list -- reasons` puts a new reason on the list.
