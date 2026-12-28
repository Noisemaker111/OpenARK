# Effects

Family `effects` has ARK play every particle effect of the game for thirty ticks, from the effect's own cooked file
(`bash tools/effect-files.sh`: 290 MB from the free server, seconds, once). The effect is moved, turned and stretched while it
plays. After some of the ticks both sides say how many particles there are and a sum over every bit of all of them since the
start, so an effect is the same to the last digit in every tick or it differs. A `%=` line names each effect its answer proves:
how its particles are born, move, turn, grow, take their colours and die. How they are drawn is family `drawn`. Ours reads the same
files (`blood-ark-client/particle_asset.blood`) and plays them (`particle_system.blood`, `particle_emitter.blood`,
`particle_modules.blood`). An effect with a part ours has not built yet answers nothing: `ParticleFlow.unplayed` names the part.

A third of the effects have emitters whose particles the graphics card moves. ARK makes those ready when it loads the effect:
it bakes their settings into tables and packs them in rows of colours (`particle_table.blood`, `particle_card.blood`). From then
on it only brings new particles into the world and hands the card what changed (`particle_card_flow.blood`). All of that is in
the sum, number for number as the card is given it.

What the card then does with them is a second function, `FFXSystem::SimulateGPUParticles`: how many particles live, their middle,
its speed and how far they spread. ARK's compiled shader is run on what ARK hands over, instruction by instruction and without a card
(`shader.py`, `particle_card.py`); ours runs the same shader on a card in software (`gpu_particles.blood`, `particle_forces.blood`).
An effect on the card is proven when both functions say the same. Three things a card decides for itself, and both sides have them
alike: it multiplies and adds in one step, it cuts off what a half float cannot hold (Direct3D's rule), and between two colours
of eight bits it counts in 256ths. Where a hundred particles are far apart after ten ticks because of one last bit in the
fourth, the effect counts as different. ARK's shader file may not go to GitHub, so a run on a T3 box writes what our card said
to `client-answers/card-moves.tsv`, which goes in git. It counts on GitHub as long as the particles' code is what it was: after
a change there, run `bash tools/client-answers.sh FFXSystem::SimulateGPUParticles` and commit that file.
