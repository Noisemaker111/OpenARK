# Mission difficulty

When a script asks for the difficulty with a world, the server calls the mission's tag script and checks the tags in order against the map's metadata class. It takes the first difficulty and its color. The cooked enum supplies the ordinal for each named tag. The number at the end of an editor-generated name need not be its ordinal.

Run `blood test -k 'missions: difficulty'` in the server package with dedicated server files. This asks for Alpha, Beta and Gamma across both Gather Nodes and Life Support. It also checks that a request without a world fails. The check covers the labels and opacity, leaving exact color comparison and display on a client open.
