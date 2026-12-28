# Poses

Family `poses` has ARK pose every bone of every sequence at five moments of it, from the sequence's own file
(`bash tools/pose-files.sh`: 1 GB, seconds, once): `UAnimSequence::GetAnimationPose`, on a body with just the bones of the
skeleton it was made on, at rest where that rests. An answer is three numbers a moment: how the bones are turned, where they are and how large, each number times
a weight of its own, as a part of all of them together. So a bone that is off by a millionth of all is not seen, and one that is
off by more is. Sequences that are laid over another pose (`adds`) are asked as what they lay over it. Not asked: bodies with other
proportions than the skeleton's. Ours is `anim_pose_at` (`blood-ark-client/ue4_anim.blood`),
which every body in the picture is posed with. Two films of the ending are too large to take apart (`%!`).

```
bash tools/client-answers.sh UAnimSequence::GetAnimationPose   # every pose, 20 seconds
bash tools/client-answers.sh ask poses                         # asks ARK again, 90 seconds on 4 cores
```
