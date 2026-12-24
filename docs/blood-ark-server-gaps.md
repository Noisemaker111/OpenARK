# blood-ark-server gap list (2026-12-24)

Static scan of `ShooterGameServer.pdb` v361.7: every `Server*_Implementation` against the RPC names the
Blood server compares in its dispatch. **338 stock server RPCs, 77 dispatched, 261 not.**
"Dispatched" means the name is handled, not that the behaviour matches stock. 92 of the missing ones are
admin, spectator, voice, mission and Genesis ship calls, left out of the waves.

Rank is a judgement of how much each blocks normal play, not a measurement.

## Server-driven systems (no RPC; rank these first)

1. **Wild dino spawning** (`ANPCZoneManager`, 26 symbols; nothing in Blood reads spawn zones). A fresh map has no wildlife of its own.
2. **Species coverage.** Any dino class in the save, a cluster download or `Summon` loads its stats,
   taming rules, behaviour, shape and spawn class from its cooked Blueprint (`dino_registry.blood`);
   a class with no cooked Blueprint stays in the save and is not shown. Mating and eggs still exist
   only for the 14 built-in species.

Actor relevancy: dinos, structures and other survivors inside their cooked net cull distance are
replicated, nearest first, and dropped after stock's 5 s relevancy timeout (`relevancy.blood`,
`player_replication.blood`). Missing: stock's byte budget (8 new actors a tick while fewer than 64
bunches wait stands in), per-actor net priority beyond distance, and viewers other than the pawn.
3. **Dino behaviour beyond the controller numbers**: sight, wander, follow and alert distances, reach,
   speed, flee-or-fight and hunted teams come from each cooked Blueprint (`dino_ai.blood`). Missing:
   the behaviour trees themselves, aggro build-up and decay (`AddToAggro` / `UpdateAggro`), attack
   choice past `AttackInfos[0]`, targeting desirability, pack and Blueprint overrides.
4. **Survival stats**: temperature and insulation, encumbrance, stamina costs, buffs (`APrimalBuff`).
5. **Breeding**: mating, eggs, imprint and cuddles are partial against `UpdateMating` / `UpdateImprinting`.

## RPC waves, in order

### 1. Dino orders and riding (33 RPCs)

Whistles (follow, stay, move, attack, stance) work for a survivor's own tames (`dino_orders.blood`).
A client saddles (`ServerEquipToRemoteInventory`), rides, takes off and lands
(`ServerRequestToggleFlight`) and attacks (`ServerRequestAttack`, weapon fire) over the stock RPCs
(`mount_rpcs.blood`). Every mount reads one cooked profile (`ride_facts.blood`): speeds, capsule,
jump, stamina, the rider's `RiderSocket` in the mesh reference pose, and the damage, reach, stamina
and rider interval of its first two `AttackInfos`. Any cooked saddle goes on the dino whose
`CustomTag` it names (`saddle_items.blood`, rebuilt with `bun blood-ark-server/gen-saddles.ts`). A
mount carrying more than its weight stat does not move. Missing: order groups, pounce and charge
root motion, mounted harvest effectiveness (a mount harvests at the hand or hatchet rate), attacks
past the second, ridden projectiles, swimming, partial encumbrance slowdown and platform saddle
building.

- `APrimalDinoCharacter`: CallAggressive, CallAttackTarget, CallFollow, CallFollowDistanceCycleOne, CallFollowOne, CallLandFlyerOne, CallMoveTo, CallNeutral, CallPassive, CallPassiveFlee, CallSetAggressive, CallStay, CallStayOne, FinishedLanding, GiveDefaultWeapon, InterruptLanding, RequestBraking, RequestWaterSurfaceJump, SetRiderMountedWeaponRotation, ToClientsPlayAttackAnimation, ToggleCharging, UpdateAttackTargets
- `AShooterCharacter`: LaunchMountedDino, PrepareMountedDinoForLaunch
- `AShooterPlayerState`: DinoOrderGroup_AddOrRemoveDinoCharacter, DinoOrderGroup_AddOrRemoveDinoClass, DinoOrderGroup_Clear, DinoOrderGroup_RemoveEntryByIndex, RequestDinoOrderGroups, SetDinoGroupName, SetSelectedDinoOrderGroup

### 2. Inventory, items and repair (39 RPCs)

Drop, transfer-all, repair, grind, use-on-item and custom folders are everyday actions. Also in this wave: Encumbrance slowing movement, item durability loss, crafting queue clear.

- `AShooterPlayerController`: AddItemFromArkInventory, AddItemToArkInventory, AddItemToCustomFolder, AsyncLoadArkInventoryItems, CharacterUploadWithItems_CharaterPayload, CharacterUploadWithItems_FinishAndCreateCharacter, CharacterUploadWithItems_Start, CharacterUploadWithItems_UploadItem, DeleteCustomFolder, DeleteItemFromCustomFolder, DropAllNotReadyForUploadItems, DropFromRemoteInventory, GrindItemInRemoteInventory, InventoryClearCraftQueue, LoadArkInventoryItems, Paint, ProcessItemNetExecCommandUnreliableBP, RemovePawnItem, RepairItem, RequestDropAllItems, RequestInventorySwapItems, RequestInventoryUseItemWithActor, RequestInventoryUseItemWithTransform, RequestRemoteDropAllItems, RequestRemoveItemSkin, RequestRemoveItemSkinOnly, RequestRemoveWeaponAccessoryOnly, RequestRemoveWeaponClipAmmo, RequestSetPin, SelectedCustomItemAction, TransferAllFromRemoteInventory, TransferAllToRemoteInventory, UploadCurrentCharacterAndItems, VerifyStructurePlacementItemData
- `AShooterPlayerState`: SetDefaultItemSlotClass
- `UPaintingStreamingComponent`: CancelPaintingStream, RequestPaintingStream, SendNextChunk
- `UPrimalInventoryComponent`: MakeRecipeItem

### 3. Weapons, ammo and projectiles (44 RPCs)

The bow (stone and tranquilizer arrows), thrown spear, Simple Pistol and Longneck fire over the stock
weapon RPCs (`ranged_weapons.blood`): clip, reload, ammunition, durability, server-flown projectiles,
checked hit reports, torpor from the damage type and the cooked structure adjusters (which make thatch
and wood immune to arrows and bullets). Clips save with the world and travel between servers. Ammunition
is chosen by dragging it onto the weapon; the Longneck's tranquilizer dart takes the same path but is
untested.

Missing: head and weak-point multipliers, arrow-speed damage factors, spread, armour against ranged
hits, arrow pickup, ballistic-limit checks on the client's launch direction, other guns and bows, the
Tek rifle (still a stand-in that hits the nearest creature), explosives, turret ammo, climbing pick,
grapple, and replicating projectiles to other players. No stock client has fired these yet.

- `APrimalStructureTurretBallista`: SetTargeting, SwitchAmmoType
- `APrimalWeaponElectronicBinoculars`: SetActivateNightVision
- `APrimalWeaponGPS`: SetUseCompassInsteadOfGPS, ShowBoth, ShowGPSOnly, ShowMapOnly, ShowNone
- `AShooterCharacter`: DetachGrapHookCable, FireBallistaProjectile, GiveDefaultWeapon, NetEndClimbingLadder, NotifyBallistaShot, PlayFireBallistaAnimation, ReleaseGrapHookCable, SetBallistaNewRotation, SetBallistaTargeting, SetTargeting, StartSurfaceCameraForPassenger, StopFireBallista, SwitchBallistaAmmo, ToClientsPlayFireBallistaAnimation
- `AShooterWeapon`: SetColorizeRegion, StartSecondaryAction, StopSecondaryAction, ToggleAccessory
- `AShooterWeapon_Activated`: ActivateWeapon, CancelActivation, PreFire
- `AShooterWeapon_ChainSaw`: Hit, ReloadWeapon, StopFireAnim
- `AShooterWeapon_Climb`: PerformTurn, ReleaseClimbingAnchor, RequestClimbMove, SetClimbingLeftArm
- `AShooterWeapon_FlameThrower`: BeginShootFX, StopShootFX, TickShootFX
- `AShooterWeapon_InstantCharging`: SetCharging
- `AShooterWeapon_Placer`: DetonateExplosives
- `AShooterWeapon_PlacerTransGPS`: AttachToSelf, SetFrequency
- `AShooterWeapon_Projectile`: FireProjectile

### 4. Structures (5 RPCs)

Placement works for a few kinds. Demolish refunds half the cooked cost and drops what rested on the piece
(one support per piece; stock keeps every link). Cooked health, weapon damage multipliers, repair and
the decay period work (`structure_damage.blood`); once decayed any tribe may demolish. Missing: dino
swings against structures, the "recently damaged" repair lockout, the stock trigger
that restarts the decay clock (stood in by the cooked net cull range), damage-type Blueprint
overrides, pickup checks, elevators, pipes, wires.

- `APrimalStructureElevatorPlatform`: Activate
- `AShooterCharacter`: SeatingStructureAction
- `AShooterPlayerController`: PermaAttachConfirmationResult, ReleaseSeatingStructure, RequestStructuresPlacedOnFloor

A harvested resource node waits the replenish time of its own cooked harvesting component, stays away
while a survivor or structure is inside the cooked distance, and the wait survives a restart
(`resource_respawn.blood`). Clients hide it and show it again (`foliage_net.blood`). Missing: yields and node health still come from the built-in table, and foliage with
no harvesting component is still harvestable on a built-in timer.

### 5. Tribes, alliances and social (14 RPCs)

A lone survivor's team comes from their Steam ID. Joining a tribe brings their structures and tames, leaving keeps them with the tribe, and
membership survives a restart (`tribe_ownership.blood`). Stock invite, accept, remove and promote
from the radial menu on another survivor, the tribe manager's remove / promote / demote / rename /
transfer calls, and the tribe log work over the stock protocol (`tribe_rpcs.blood`). Missing: the
member list is not sent to the client (`UpdateTribeData`), so a stock tribe manager screen has
nothing to show; join / leave pop-ups, rank groups, per-rank permissions, merging, alliances, war,
government options, and log entries for kills, tames and demolishes.

- `AShooterPlayerController`: NotifyEditText, RequestMyTribeOnlineList
- `AShooterPlayerState`: AcceptTribeWar, DeclareTribeWar, RejectTribeWar, RequestLeaveAlliance, RequestPromoteAllianceMember, RequestRemoveAllianceMember, RequestSetTribeGovernment, RequestSetTribeMemberGroupRank, TribeRequestAddRankGroup, TribeRequestApplyRankGroupSettings, TribeRequestNewAlliance, TribeRequestRemoveRankGroup

### 6. Respawn, travel, transfer and taming list (18 RPCs)

A dead survivor is told so and gets the spawn screen when the client asks to be unfrozen
(`player_death.blood`); whether stock asks after a death, not only on map entry, is unproven with a
real client. Respawn gives the player a new pawn and leaves the old one as a lootable corpse for its
cooked lifespan, after which the remaining items drop as `DeathItemCache_PlayerDeath`; both survive a
save and restart (`player_remains.blood`). Missing: corpse harvesting and ragdoll, a corpse or cache
for a survivor killed while logged out, and weapons or armour shown on the corpse.
Simple Beds and Hide Sleeping Bags are listed on the respawn screen, wait their cooked cooldown
(300 s / 180 s) and the bag is used up (`player_beds.blood`). Missing: tamed-dino beds, the respawn
interval after PvP deaths, bed renaming and ownership transfer.

Fast travel, the Ark data upload/download screens and the taming list are stock client screens that get no answer. Also in this wave: ArkTribute item and dino upload protocol (today transfers use our own command).

- `AShooterPlayerController`: CheckIsValidPlayerToDownload, DownloadTransferredPlayer, LoadUploadedCharacters, LoadUploadedDinos, RequestDinoAncestors, RequestDinoCharStats, RequestDownloadPlayerCharacter, RequestFastTravelToPoint, RequestRemoveDinoFromTamingListByID, RequestTamingInfoList, SendArkDataPayloadBegin, SendArkDataPayloadEnd, TransferredPlayerConfirmationResult, UnlockPerMapExplorerNote, UploadCharaterDataToArk, UploadDino
- `AShooterPlayerState`: RequestCreateNewPlayer, RequestSpawnPointsForDownloadedCharacters

### 7. Everything else (16 RPCs)

Character verbs and movement extras.

- `APrimalBuff`: RequestRelatedMissionData
- `APrimalBuff_Grappled`: _SetGrappleState, _SuggestTetherLength, _SuggestTetherLengths, _SyncOwnerInputs
- `APrimalCharacter`: CaptureDermis, RequestDrag, TryPoop
- `APrimalWheeledVehicleCharacter`: Honk
- `AShooterPlayerController`: DataSetRPC, GetOriginalHairColor, RemovePassenger, RepeatMultiUse, UnbanPlayer
- `UCharacterMovementComponent`: JumpOutOfWater
- `UWheeledVehicleMovementComponent`: UpdateState

## Regenerate

`/srv/ark/bin/pdbscan server find _Implementation`, keep the `::Server*` names, and subtract the names the
`blood-ark-server` dispatch compares (`function_name == "Server..."`, and the `ServerCall*` names in `dino_orders.blood`).
