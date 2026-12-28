# Client parity handoff (unfinished; delete this folder before landing)

Scripts that lived only on the old PC. `<HOME>` in the .py files is a placeholder.
`full.sh <tag>` builds the client, scores it, and diffs against `score_cl.txt` (make that once from trunk).
`keeplog.mjs` keeps batch.log and the scene PNGs; `mmprobe.mjs`+`mm.py` paste ARK's minimap on ours (measurement only).
The other .py/.ps1 replay ARK's RenderDoc captures (Windows only).

Empty hands (commits "draw the survivor's empty hands", "swim and ground-movement arm sequences"):
- AShooterCharacter::OnCameraUpdate copies the weapon Mesh1P's world transform onto the arms;
  AShooterWeapon::OnCameraUpdate places it from WeapFists FPVRelativeLocation (-1.36, 0, -6.6) and
  FPVRelativeRotation yaw -90, plus bob/look-at sway. No camera bone is involved. The identity
  `cam_tf` in viewmodel.blood is that change, tested: score 154, same underwater loss, still no arms on land.
- WeaponFistsAnimBlueprint plays FPV_NoWeapon_{Move,Swim,Two_Hand_Holding,Climb*,DragBody},
  NoWeapon-Jump-Idle, NoWeapon-Sprint. Which one Idle plays is not yet known. A sweep of
  clip and time against big-base/home-night was stopped before it printed anything.
