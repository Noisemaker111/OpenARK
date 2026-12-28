# Behaviour trees on the server list

Run `blood run ark-server-list -- match --trees` from the checkout root. Each node gets one line, ordered by how many creature classes use it. The table joins the [whole list](scores.md#everything-the-real-server-does) to the [script comparisons](script-answers.md) and [native answers](stock-answers.md) in this checkout.

- A Blueprint line names its native base and package. The fraction counts the package's listed scripts that matched ARK's interpreter, including helpers. A script may match on its own and still need the server to start it. A zero denominator means the package has no listed scripts.
- A native line names the class and lists outstanding functions from the server's `@node` declaration. Without a declaration the class is missing.
- `run` means the list found no dispatch or a function the script needs is missing. `read` means the server has no reader for a setting. `prove` means a comparison differs, is incomplete or is absent. Without local verdicts the report leaves that proof open.

A creature behaviour or creature mind requires all its listed scripts as well as all its settings. An unstarted script keeps the class missing. A running script without an exact verdict keeps it unproven. A Blueprint node also requires the server's Blueprint dispatch. These are individual class checks. They do not compare the order of a whole tree's steps.

## Inputs for comparing trees

Run `blood run ark-server-list -- tree-inputs <Content folder> /var/tmp/tree-inputs.tsv` with the private cooked server content. The input table stays local. It includes each listed ARK creature and mind, plus the inherited controllers the creatures use. It follows an explicit subtree asset first, then a controller property by name. A shared tree gets its own run with each controller.

The tab-separated rows have these fields after the first column.

| Row | Fields |
| --- | --- |
| body | Creature package, controller package |
| mind | Controller package, root tree package |
| node | Controller package, tree package, one-based export number, node class, resolved subtree package |

An empty root means the controller has no tree. A property explicitly cleared in a child overrides the parent. Only a missing property inherits. Missing listed classes, bodies, controllers or referenced trees stop the command. Each tree is visited once per controller, even if reached by several tasks. The export number identifies a placement within its package, not execution order.

With `ARK_DIR` set to the folder containing `ShooterGame`, run `blood run stock-answers -- tree-inputs /var/tmp/tree-inputs.tsv`. The server loads each controller's tree and checks the creature, controller, root, node class and chosen subtree against the independent list. Repeated subtrees must match on every visit. A difference names the controller, tree and export when available and fails the check.

The last table ranks classes the loader reports as unimplemented by distinct creatures, tree packages and controllers. It cannot detect a partial implementation. This check awards no execution credit. It checks which trees would run, leaving the order of calls, results and changes to the blackboard for execution comparison.

The node score counts classes reached from creatures. The input table also visits controllers the game can assign later. This includes the Genesis bot override controller and its task for finding a spot near the target. Inclusion in this table earns no credit.
