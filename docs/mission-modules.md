# Module completion

The module's own script decides when to call `HandleMissionModuleEnd`. The interpreter resolves that virtual call on the running module, so a child override runs before its explicit call to the parent. The native parent records completion once and schedules the next primary module on the mission. A submodule cannot advance the primary sequence.

Run `blood test -k 'missions: module interval'` in the server package with cooked server files. The test starts the last module from the Gauntlet class's array through `RunMissionModule`. It advances the clock through the module's interval and the separate delay before the next module. It checks that the override ran only after the interval, the parent recorded completion and the mission advanced past the last index. It does not play through the preceding waves.
