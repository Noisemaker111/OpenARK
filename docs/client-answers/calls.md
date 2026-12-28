# Calls

Family `calls` asks what the game does with sounds (`blood-ark-client/sound_calls.blood`): the functions of `UAudioComponent`,
`PlaySoundAtLocation` and `PlaySoundAttached`, each in sessions of its own, called in every order on the game's own cues.
After each frame both sides say which sounds are held and which play, and all a voice is told.
