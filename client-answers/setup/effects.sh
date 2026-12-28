if [[ $phase == ask ]]; then
  [[ ! " ${*:-effects} " =~ " "(effects|drawn|steps)" " ]] || bash tools/effect-files.sh
else
  if [[ "UParticleSystemComponent::TickComponent FFXSystem::SimulateGPUParticles FParticleSystemSceneProxy::GetDynamicMeshElements FParticleSystemSceneProxy::GatherSimpleLights" == *"${1:-}"* || "${1:-}" =~ ^(UParticleModule|FParticle(Mesh)?EmitterInstance) ]]; then
    how=--release && bash tools/effect-files.sh
    # The card's particles are moved by the shaders in the game's own file, which GitHub may not have: there the numbers count that
    # this checkout's code gave on a T3 box, and none once that code is another.
    export CARD_KEPT=$PWD/client-answers/card-moves.tsv
    CARD_CODE=$(cd blood-ark-client && ls particle_*.blood gpu_particles.blood dxbc*.blood wgpu*.blood stock_answers_effects.blood | grep -v _tests | xargs cat ../client-answers/answers/effects.tsv | sha256sum | cut -c1-16)
    export CARD_CODE
  fi
fi
