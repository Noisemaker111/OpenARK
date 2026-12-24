# blood-ark-server gap list (2026-12-24)

Static scan of `ShooterGameServer.pdb` v361.7: every `Server*_Implementation` against the RPC names the
Blood server compares in its dispatch. **338 stock server RPCs, 49 dispatched, 289 not.**
"Dispatched" means the name is handled, not that the behaviour matches stock. 92 of the missing ones are
admin, spectator, voice, mission and Genesis ship calls, left out of the waves.

Rank is a judgement of how much each blocks normal play, not a measurement.

## Server-driven systems (no RPC; rank these first)

1. **Wild dino spawning** (`ANPCZoneManager`, 26 symbols; nothing in Blood reads spawn zones). A fresh map has no wildlife of its own.
2. **Species coverage.** Cooked taming rules load for every dino Blueprint, but stats, spawn archetypes and
   movement still go through a 14-species table; any other class is shown as a Dodo.
3. **Dino AI from cooked controllers**: aggro, wander and flee ranges are still a hand-written table
   (`NaturalTargetingRange`, `WanderRandomDistanceAmount`, `AggroNotifyNeighborsRange`, `FleeHealthPercentage` unread).
4. **Survival stats**: temperature and insulation, encumbrance, stamina costs, buffs (`APrimalBuff`).
5. **Breeding**: mating, eggs, imprint and cuddles are partial against `UpdateMating` / `UpdateImprinting`.

## RPC waves, in order

### 1. Dino orders, whistles and riding (47 RPCs)

A tame cannot be told to stay, follow, attack or move; mounts cannot attack or fly from a real client. Also in this wave: Stock behaviour-tree targeting and aggression levels, stamina, encumbrance, flyer take-off and landing.

- `APrimalCharacter`: DinoOrder
- `APrimalDinoCharacter`: CallAggressive, CallAttackTarget, CallFollow, CallFollowDistanceCycleOne, CallFollowOne, CallLandFlyerOne, CallMoveTo, CallNeutral, CallPassive, CallPassiveFlee, CallSetAggressive, CallStay, CallStayOne, FinishedLanding, GiveDefaultWeapon, InterruptLanding, RequestAttack, RequestBraking, RequestToggleFlight, RequestWaterSurfaceJump, SetRiderMountedWeaponRotation, ToClientsPlayAttackAnimation, ToggleCharging, UpdateAttackTargets
- `AShooterCharacter`: CallAggressive, CallAttackTarget, CallFollow, CallFollowDistanceCycleOne, CallFollowOne, CallLandFlyerOne, CallMoveTo, CallNeutral, CallPassive, CallPassiveFlee, CallSetAggressive, CallStay, CallStayOne, LaunchMountedDino, PrepareMountedDinoForLaunch
- `AShooterPlayerState`: DinoOrderGroup_AddOrRemoveDinoCharacter, DinoOrderGroup_AddOrRemoveDinoClass, DinoOrderGroup_Clear, DinoOrderGroup_RemoveEntryByIndex, RequestDinoOrderGroups, SetDinoGroupName, SetSelectedDinoOrderGroup

### 2. Inventory, items and repair (41 RPCs)

Drop, transfer-all, repair, grind, use-on-item and custom folders are everyday actions. Also in this wave: Encumbrance slowing movement, item durability loss, crafting queue clear.

- `AShooterPlayerController`: AddItemFromArkInventory, AddItemToArkInventory, AddItemToCustomFolder, AsyncLoadArkInventoryItems, CharacterUploadWithItems_CharaterPayload, CharacterUploadWithItems_FinishAndCreateCharacter, CharacterUploadWithItems_Start, CharacterUploadWithItems_UploadItem, DeleteCustomFolder, DeleteItemFromCustomFolder, DropAllNotReadyForUploadItems, DropFromRemoteInventory, EquipToRemoteInventory, GrindItemInRemoteInventory, InventoryClearCraftQueue, LoadArkInventoryItems, Paint, ProcessItemNetExecCommandUnreliableBP, RemovePawnItem, RepairItem, RequestDropAllItems, RequestInventorySwapItems, RequestInventoryUseItemWithActor, RequestInventoryUseItemWithItem, RequestInventoryUseItemWithTransform, RequestRemoteDropAllItems, RequestRemoveItemSkin, RequestRemoveItemSkinOnly, RequestRemoveWeaponAccessoryOnly, RequestRemoveWeaponClipAmmo, RequestSetPin, SelectedCustomItemAction, TransferAllFromRemoteInventory, TransferAllToRemoteInventory, UploadCurrentCharacterAndItems, VerifyStructurePlacementItemData
- `AShooterPlayerState`: SetDefaultItemSlotClass
- `UPaintingStreamingComponent`: CancelPaintingStream, RequestPaintingStream, SendNextChunk
- `UPrimalInventoryComponent`: MakeRecipeItem

### 3. Weapons, ammo and projectiles (49 RPCs)

Ranged combat does not work: no reload, projectile, hit notify, explosives, climbing pick or grapple. Also in this wave: Server-side projectile flight, damage types, armour and durability, turret ammo and targeting.

- `APrimalStructureTurretBallista`: SetTargeting, SwitchAmmoType
- `APrimalWeaponBow`: SetPullString
- `APrimalWeaponElectronicBinoculars`: SetActivateNightVision
- `APrimalWeaponGPS`: SetUseCompassInsteadOfGPS, ShowBoth, ShowGPSOnly, ShowMapOnly, ShowNone
- `AShooterCharacter`: DetachGrapHookCable, FireBallistaProjectile, GiveDefaultWeapon, NetEndClimbingLadder, NotifyBallistaShot, PlayFireBallistaAnimation, ReleaseGrapHookCable, SetBallistaNewRotation, SetBallistaTargeting, SetTargeting, StartSurfaceCameraForPassenger, StopFireBallista, SwitchBallistaAmmo, ToClientsPlayFireBallistaAnimation
- `AShooterWeapon`: SetColorizeRegion, StartReload, StartSecondaryAction, StopSecondaryAction, ToggleAccessory
- `AShooterWeapon_Activated`: ActivateWeapon, CancelActivation, PreFire
- `AShooterWeapon_ChainSaw`: Hit, ReloadWeapon, StopFireAnim
- `AShooterWeapon_Climb`: PerformTurn, ReleaseClimbingAnchor, RequestClimbMove, SetClimbingLeftArm
- `AShooterWeapon_FlameThrower`: BeginShootFX, StopShootFX, TickShootFX
- `AShooterWeapon_Instant`: NotifyShot, NotifyShotOrigin
- `AShooterWeapon_InstantCharging`: SetCharging
- `AShooterWeapon_Placer`: DetonateExplosives
- `AShooterWeapon_PlacerTransGPS`: AttachToSelf, SetFrequency
- `AShooterWeapon_Projectile`: FireProjectile, FireProjectileEx

### 4. Structures (5 RPCs)

Placement works for a few kinds; pickup checks, demolish, doors, support collapse, elevators and pipes do not. Also in this wave: APrimalStructure::IsAllowedToBuild and Demolish, linked-structure support, TakeDamage, decay timers, water pipes, wires.

- `APrimalStructureElevatorPlatform`: Activate
- `AShooterCharacter`: SeatingStructureAction
- `AShooterPlayerController`: PermaAttachConfirmationResult, ReleaseSeatingStructure, RequestStructuresPlacedOnFloor

### 5. Tribes, alliances and social (20 RPCs)

Ranks, promotion, removal, rename, alliances, war and the tribe log are missing. Also in this wave: Tribe log entries from kills, tames and demolishes; ownership rules.

- `AShooterPlayerController`: NotifyEditText, RequestMyTribeOnlineList, RequestTribeLog
- `AShooterPlayerState`: AcceptTribeWar, DeclareTribeWar, RejectTribeWar, RequestDemotePlayerInMyTribe, RequestLeaveAlliance, RequestPromoteAllianceMember, RequestPromotePlayerInMyTribe, RequestRemoveAllianceMember, RequestRemovePlayerIndexFromMyTribe, RequestRenameTribe, RequestSetTribeGovernment, RequestSetTribeMemberGroupRank, RequestTransferOwnershipInMyTribe, TribeRequestAddRankGroup, TribeRequestApplyRankGroupSettings, TribeRequestNewAlliance, TribeRequestRemoveRankGroup

### 6. Respawn, travel, transfer and taming list (19 RPCs)

Spawn point list, fast travel, the Ark data upload/download screens and the taming list are stock client screens that get no answer. Also in this wave: ArkTribute item and dino upload protocol (today transfers use our own command).

- `AShooterPlayerController`: CheckIsValidPlayerToDownload, DownloadTransferredPlayer, LoadUploadedCharacters, LoadUploadedDinos, RequestDinoAncestors, RequestDinoCharStats, RequestDownloadPlayerCharacter, RequestFastTravelToPoint, RequestRemoveDinoFromTamingListByID, RequestTamingInfoList, SendArkDataPayloadBegin, SendArkDataPayloadEnd, TransferredPlayerConfirmationResult, UnlockPerMapExplorerNote, UploadCharaterDataToArk, UploadDino
- `AShooterPlayerState`: RequestCreateNewPlayer, RequestMySpawnPoints, RequestSpawnPointsForDownloadedCharacters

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
`blood-ark-server` dispatch compares (`function_name == "Server..."`).
