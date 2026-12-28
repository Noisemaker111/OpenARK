# Behaviour trees on the server list

Run `blood run ark-server-list -- match --trees` from the checkout root. Each node gets one line, ordered by how many creature classes use it. The table joins the [whole list](scores.md#everything-the-real-server-does) to the [script comparisons](script-answers.md) and [native answers](stock-answers.md) in this checkout.

- A Blueprint line names its native base and package. The fraction counts the package's listed scripts that matched ARK's interpreter, including helpers. A script may match on its own and still need the server to start it. A zero denominator means the package has no listed scripts.
- A native line names the class and lists outstanding functions from the server's `@node` declaration. Without a declaration the class is missing.
- `run` means the list found no dispatch or a function the script needs is missing. `read` means the server has no reader for a setting. `prove` means a comparison differs, is incomplete or is absent. Without local verdicts the report leaves that proof open.

A creature behaviour or creature mind requires all its listed scripts as well as all its settings. An unstarted script keeps the class missing. A running script without an exact verdict keeps it unproven. A Blueprint node also requires the server's Blueprint dispatch. These are individual class checks. They do not compare the order of a whole tree's steps.
