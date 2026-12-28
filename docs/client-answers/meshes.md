# Meshes

Family `meshes` runs ARK's own `UStaticMesh::Serialize` on every static mesh of the game (`client-answers/mesh_questions.py`), on an
archive that hands it the file's bytes, and writes down what it then holds: levels, sections, links, bounds, screen sizes and distance
fields. ARK reads each file to its last byte. The free server's copies (`bash tools/mesh-files.sh`, 2 GB) say all that but the points
and triangles, which only a player's copy has. The Island's maps hold such a copy of each mesh they place, 396 of the list
(`bash tools/world-files.sh --whole`): of those every point, tangent, texture place, colour and corner is compared too. Family
`player_meshes` asks the same of every mesh in the player's copy in T3's private folder (`tools/player-files.sh`), whatever it holds: when a
fuller one lies there, `bash tools/prove-player-copy.sh` proves all of it. A mesh without a player's copy stays unproven: its shape's file is not here. The players' files may not be on GitHub, so a comparison on a T3 box
writes our numbers to `client-answers/mesh-shapes.tsv`, which goes in git and counts there as long as our reader is what it was; a run without one of those files leaves its line as it was. Meshes the list leaves out are not asked: one of them, an empty whip without a single level, ours refuses to read.
Not compared: the index lists for depth, wire frames and tessellation, and the 1,460 bytes of a SpeedTree's wind, which ours passes over.

```
bash tools/client-answers.sh UStaticMesh::Serialize                  # every mesh but its shape
bash tools/client-answers.sh FStaticMeshLODResources::Serialize      # the shapes there are
bash tools/client-answers.sh ask meshes                              # asks ARK again, under a minute
```
