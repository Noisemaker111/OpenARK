# Materials

Family `materials` asks ARK about every material of the game, from the material's own cooked file and the parents and functions it
names (`bash tools/material-files.sh`: 242 MB from the free server, once; those copies say all a material says and leave out only
its compiled shaders). ARK's own code makes the material, loads it (`UMaterial::PostLoad`, `UMaterialInstance::PostLoad`) and then
says whose shaders draw it, answers all 60 questions `FMaterialResource` has (how it blends, is shaded, on what it is worn), the
value of each of its parameters (numbers, colours, textures, fonts, switches, masks) and the textures its shaders count. Many
values come as one sum over their names and bits, so a material is the same in all of it or it differs. It is asked as players have
it: shader model 5, high quality, the usual surfaces. What the compiled shaders paint is not in it: the list has the shaders and
the drawing as entries of their own. Ours is `material_worn.blood` (the parameters) and `material_rules.blood` (how it is drawn),
the same code the land is drawn with. The functions, collections and parents the materials name are listed in
`client-answers/material-parts.txt`; a file missing from it is named as not found by the comparison and by `ask`: add it there.

```
bash tools/client-answers.sh UMaterialInstance::GetScalarParameterValue   # every material, about 15 seconds after the build
bash tools/client-answers.sh ask materials                                # asks ARK again: a minute or two at a time, and the same
                                                                          # command goes on until it says how many it asked
```

ARK's function `UMaterial::GetScalarParameterValue` walks hundreds of nodes for one name, and hundreds of instances ask one master
the same. So ARK's own answer of a master is kept for the next instance that asks it (`Materials.listen`).
