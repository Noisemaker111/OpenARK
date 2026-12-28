# Speakers

Family `speakers` asks how loud each speaker plays each channel of a heard wave, with its pitch and low-pass filter, for
every set of speakers ARK knows (`blood-ark-client/sound_speakers.blood`). The game leaves where a sound lies between two
speakers to `X3DAudio1_7.dll`, a library of Microsoft's; `ask` fetches that and runs it beside the game.
