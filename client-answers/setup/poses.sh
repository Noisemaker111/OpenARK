if [[ $phase == ask ]]; then
  [[ ! " ${*:-poses} " =~ " "(poses|slots|spaces|graphs|graph_nodes)" " ]] || bash tools/pose-files.sh
else
  if [[ "UAnimSequence::GetAnimationPose UAnimInstance::SlotEvaluatePose FAnimationRuntime::GetPoseFromBlendSpace UAnimInstance::UpdateAnimation UAnimInstance::EvaluateAnimation" == *"${1:-}"* || "${1:-}" =~ ^(UBlendSpaceBase|UAnimInstance|FAnim|FA2CSPose|FPoseLink|FComponentSpacePoseLink) ]]; then bash tools/pose-files.sh; fi
fi
