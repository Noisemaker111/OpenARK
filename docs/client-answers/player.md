# Player

Family `player` asks all of it together: `FAudioDevice::Update` over sessions in which the game's own cues start, are
stopped, are held while the game is paused and push each other off a sound card with few voices
(`blood-ark-client/sound_player.blood`). After each frame both sides say which voice plays which wave of which sound. ARK's
own code decides everything; only the sound card is made up: a voice ends after so many frames.
