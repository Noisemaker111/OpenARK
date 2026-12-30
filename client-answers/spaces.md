# Spaces

Family `spaces` has ARK walk over every blend space, the same way: animations laid out by how fast somebody runs, which way, or
where they look. Twenty steps each, of different lengths, inside and beyond its edges, forward or backward, sometimes with
another that leads (`UBlendSpaceBase::TickAssetPlayerInstance`): which animations are seen, how much, at which second of each, and
which of their moments come. The pose of every fifth step is `FAnimationRuntime::GetPoseFromBlendSpace`. The functions inside are
asked by themselves too. Ours is `blood-ark-client/anim_space.blood`. No blend space of the game's says how fast single bones follow
(`PerBoneBlend`), so that is not asked, and ours has no such thing.

```
bash tools/client-answers.sh BlendSpace        # all but the pose's own files, seconds
bash tools/client-answers.sh ask spaces        # asks ARK again, 20 seconds
```
