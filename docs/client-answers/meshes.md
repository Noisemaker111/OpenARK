# Meshes

Family `meshes` runs ARK's own `UStaticMesh::Serialize` on every static mesh of the game (`client-answers/mesh_questions.py`), on an
archive that hands it the file's bytes, and writes down what it then holds: levels, sections, links, bounds, screen sizes and distance
fields. ARK reads each file to its last byte. The free server's copies (`bash tools/mesh-files.sh`, 2 GB) say all that but the points
and triangles, which only a player's copy has. The Island's maps hold such a copy of each mesh they place, 396 of the list
(`bash tools/world-files.sh --whole`): of those every point, tangent, texture place, colour and corner is compared too, and
of every mesh in the player's copy in T3's private folder (`tools/player-files.sh`), whatever it holds: when a
fuller one lies there, `bash tools/prove-player-copy.sh` proves all of it. A mesh without a player's copy stays unproven: its shape's file is not here. The players' files may not be on GitHub, so a comparison on a T3 box
writes our numbers to `client-answers/mesh-shapes.tsv`, which goes in git and counts there as long as our reader is what it was; a run without one of those files leaves its line as it was. Meshes the list leaves out are not asked: one of them, an empty whip without a single level, ours refuses to read.

Family `skinned_meshes` (`client-answers/skinned_questions.py`) runs ARK's own `USkeletalMesh::Serialize` on every skinned and every breakable mesh
whose player's file is here, in the maps or in the player's copy: size, slots, bones and how they rest, and of every level the sections, bone lists,
points, tangents, weights, texture places, colours, corners and cloth. A breakable mesh begins with the same reader and goes on with NVIDIA's physics
data; ARK draws from the levels, so those are compared, and where they end (`left`). A mesh with cloth of its
own is named and not asked, because NVIDIA's library reads it. The free server's copies have no levels; from those our client takes a breakable mesh's
unbroken piece out of the physics data, which is ARK's in a mirror and with its pictures upside down (`destructible_mesh.blood`).
`decode_destructible_mesh` and `DecodedDestructibleMesh.chunk_mesh` in `destructible_mesh.blood` also read `UDestructibleMesh::Serialize` in full from the end of `USkeletalMesh::Serialize`, extracting the APEX asset name, chunk hierarchy, `ConvexHullParameters`, `partBounds` (including the pre-ver-132 Y-mirror), `depthParameters`, `firstChunkAtDepth`, and per-chunk submesh partitions for both intact and fractured pieces.

Family `destructible_meshes` (`client-answers/destructible_questions.py`) runs ARK's own `UDestructibleMesh::Serialize` on every breakable mesh
(`client-answers/answers/destructible_meshes.tsv`, all 1,613 assets) inside Unicorn with the seven PhysX 3.4 / APEX 1.3 Windows DLLs
(`PxFoundation_x64`, `PhysX3Common_x64`, `PhysX3_x64`, `PhysX3Cooking_x64`, `ApexFramework_x64`, `APEX_Destructible_x64`, `APEX_Legacy_x64`),
reading each asset's APEX `DestructibleAssetParameters` blob from the free server depot and recording the `DestructibleAssetProxy` fracture-piece
queries (`chunk_count`, `depth_count`, chunk parents/depths/flags/parts/hull counts, local bounds, position/UV offsets, and cached overlaps per depth).
`destructible_mesh_says` and `destructible_mesh_answer` in `destructible_mesh.blood` (wired in `stock_answers.blood` and `tools/answer-cache.py`) compare all 1,613 assets in pure Blood with 0 diffs.
Not compared of the static ones: the index lists for depth, wire frames and tessellation, and the 1,460 bytes of a SpeedTree's wind, which ours passes over.

```
bash tools/client-answers.sh UStaticMesh::Serialize                  # every mesh but its shape
bash tools/client-answers.sh FStaticMeshLODResources::Serialize      # the shapes there are
bash tools/client-answers.sh Mesh                                    # all of them, skinned ones too: after a change to a reader
bash tools/client-answers.sh ask meshes                              # asks ARK again, under a minute
```

## Index a large private player copy once

Use an uncompressed tar. Keep the paths below ShooterGame/Content and Engine/Content. A leading
installation directory and Windows capitalization are fine. Only ordinary files matching a listed
mesh or SoundWave are copied into the private batch. The manifest is the set of paths needed.
Neither the full installation nor a game process is required on the worker.

```
bash tools/prove-player-copy.sh --manifest > /var/tmp/player-packages.txt
bash tools/prove-player-copy.sh --private --batches 1
bash tools/prove-player-copy.sh --archive /var/tmp/player-copy.tar --work /var/tmp/local-index
```

The private command reads player-copy.tar from the T3 private store by byte range. The archive
command reads a local copy instead. Use a box without an existing player copy mounted at
`/var/tmp/openark-player-copy/files`. The tool refuses to overwrite one. The default batch holds
at most 256 MiB and 6,000 packages. Set `--mib` or `--limit` to change these. A single file
larger than the byte limit stops the run with its size. Increase the limit and resume.
The scan also saves progress after crossing 1 GiB of archive headers and data, even with no
matching package. The small-copy downloader checks space before unpacking. A comparison
without room for both copies uses the stamped numbers when no copy is mounted.

Repeat the same command to continue from the next tar header. Each completed batch has both the
ARK answers and Blood's numbers, a verdict for each comparison and a private list of unasked
packages. Files are released after each batch. A changed archive, list or reader requires a new
work directory. Only the final batch assembles the combined sheets. Conflicting answers under
the same key stop the merge. Existing map copies and standalone copies keep separate identities.

The tool replays every batch with the files gone and requires the same numbers and verdicts.
`--batches` bounds each phase. For example, a limit of one reads at most one new archive
batch and verifies at most one cached batch per invocation. Repeat the same command through
the message confirming the cached replay. The checkpoint covers the comparison binary,
all five combined tables and the batch's answers, numbers and verdicts. A change to any
of these invalidates the corresponding check. The result folder appears only after every
comparison agrees. A previous result with different numbers is left untouched.
Only after that check, review the five tables in `/var/tmp/openark-player-copy/index/result`
(or the chosen work directory's result folder). The three answers go in `client-answers/answers`
and the two reader caches in `client-answers`. Commit them together as answers. Never commit the
archive, unpacked files, private reports or checkpoints. CI reads the numeric tables through
the existing comparer. It still requires every part of a package, including separate evidence
for destruction physics. A decoder disagreement stays a difference.
