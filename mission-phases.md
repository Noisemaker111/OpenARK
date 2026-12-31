# Mission phase text

A phase supplies its own display text unless it enables the Blueprint override. Modular missions ask the current module for its requirements title. A nonempty response causes a second request for the name to look up in the mission's string table. The last title persists across modules that supply none.

Run `blood test -k 'missions: phase text'` in the server package with the dedicated server content. It calls the native getter with the phases and modules from Life Support and compares the result with the cooked string table. This checks the server's response to a request. It does not play through the chambers or draw the HUD.
