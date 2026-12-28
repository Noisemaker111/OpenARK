/**
 * The cooked stock crafting stations, keyed by the inventory component an item names in
 * `CraftingRequiresInventoryComponent`. ARK finds a mod's `AdditionalStructureEngrams` row by the
 * placed structure's exact class (`UPrimalGameData::GetClassAdditions` compares for equality, not
 * ancestry), so S+'s subclass of each station needs a row of its own.
 */
const STRUCTURES = "/Game/PrimalEarth/Structures";
const SPLUS = "/Game/Mods/StructuresPlusMod/Crafting";

const station = (inventory: string, structure: string, splus: string) => ({
  inventory: `/Game/PrimalEarth/CoreBlueprints/Inventories/${inventory}.${inventory}_C`,
  structures: [`${STRUCTURES}/${structure}.${structure}_C`, `${SPLUS}/${splus}.${splus.split("/").at(-1)}_C`],
});

export const CRAFTING_STATIONS = [
  station("PrimalInventoryBP_AnvilBench", "StorageBox_AnvilBench", "Smithy/BP_SmithyPlus"),
  station("PrimalInventoryBP_Fabricator", "StorageBox_Fabricator", "Fabricator/BP_FabricatorPlus"),
  station("PrimalInventoryBP_TekReplicator", "StorageBox_TekReplicator", "Replicator/BP_ReplicatorPlus"),
  station("PrimalInventoryBP_MortarAndPestle", "MortarAndPestle", "MortarPestle/BP_MortarPestlePlus"),
  station("PrimalInventoryBP_ChemBench", "StorageBox_ChemBench", "ChemistryBench/BP_ChemBenchPlus"),
];
