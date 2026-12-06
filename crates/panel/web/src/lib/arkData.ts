import creaturesRaw from "../data/creatures.json";
import type { CatalogItem, CreatureSpec } from "./types";

export const CREATURES: CreatureSpec[] = creaturesRaw as CreatureSpec[];

export const GUS = "GameUserSettings.ini|ServerSettings|";
export const GM = "Game.ini|/script/shootergame.shootergamemode|";

export interface Preset {
  id: string;
  name: string;
  tag: string;
  sourceLabel: string;
  sourceUrl: string;
  values: Record<string, string>;
}

export const PRESETS: Preset[] = [
  {
    id: "duo-syntac",
    name: "Duo & Friends (Syntac)",
    tag: "2–4 PvE · Lv 150",
    sourceLabel: "Syntac",
    sourceUrl: "https://www.youtube.com/@Syntac",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "2.0",
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "5.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "ServerCrosshair"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "2.0",
      [GUS + "DayTimeSpeedScale"]: "0.8",
      [GUS + "NightTimeSpeedScale"]: "1.5",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "15.0",
      [GM + "BabyMatureSpeedMultiplier"]: "20.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.05",
      [GM + "BabyImprintAmountMultiplier"]: "1.0",
      [GM + "MatingIntervalMultiplier"]: "0.1",
      [GM + "MatingSpeedMultiplier"]: "3.0",
      [GM + "CropGrowthSpeedMultiplier"]: "3.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.5",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "2.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "2.0",
    },
  },
  {
    id: "high-180",
    name: "High-Level Lv 180",
    tag: "Diff 6.0 · Tek 216",
    sourceLabel: "ARK Wiki: Difficulty",
    sourceUrl: "https://ark.wiki.gg/wiki/Difficulty",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "6.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "3.0",
      [GUS + "HarvestAmountMultiplier"]: "4.0",
      [GUS + "HarvestHealthMultiplier"]: "1.5",
      [GUS + "TamingSpeedMultiplier"]: "8.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "ServerCrosshair"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "2.0",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "20.0",
      [GM + "BabyMatureSpeedMultiplier"]: "25.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.038",
      [GM + "BabyImprintAmountMultiplier"]: "1.2",
      [GM + "MatingIntervalMultiplier"]: "0.08",
      [GM + "MatingSpeedMultiplier"]: "4.0",
      [GM + "CropGrowthSpeedMultiplier"]: "3.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.0",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "2.5",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "2.5",
    },
  },
  {
    id: "high-300",
    name: "High-Level Lv 300",
    tag: "Diff 10.0 · Tame 449",
    sourceLabel: "ARK Wiki + Custom Levels",
    sourceUrl: "https://steamcommunity.com/sharedfiles/filedetails/?id=2182894352",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "10.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "4.0",
      [GUS + "HarvestAmountMultiplier"]: "5.0",
      [GUS + "HarvestHealthMultiplier"]: "1.5",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "TamingSpeedMultiplier"]: "15.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "ServerCrosshair"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "2.5",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "30.0",
      [GM + "BabyMatureSpeedMultiplier"]: "35.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.028",
      [GM + "BabyImprintAmountMultiplier"]: "1.5",
      [GM + "MatingIntervalMultiplier"]: "0.05",
      [GM + "MatingSpeedMultiplier"]: "5.0",
      [GM + "CropGrowthSpeedMultiplier"]: "4.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "0.75",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "3.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "3.0",
    },
  },
  {
    id: "phlinger",
    name: "Phlinger Phoo",
    tag: "Classic PvE · 6× Tame",
    sourceLabel: "Phlinger Phoo",
    sourceUrl: "https://www.youtube.com/@PhlingerPhoo",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "2.0",
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "6.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "2.0",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "10.0",
      [GM + "BabyMatureSpeedMultiplier"]: "15.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.06",
      [GM + "MatingIntervalMultiplier"]: "0.15",
      [GM + "CropGrowthSpeedMultiplier"]: "3.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.2",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "2.0",
    },
  },
  {
    id: "weekend-5x",
    name: "Weekend Warrior (5×)",
    tag: "3–5h sessions",
    sourceLabel: "Dododex Rates",
    sourceUrl: "https://www.dododex.com/",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "4.0",
      [GUS + "HarvestAmountMultiplier"]: "5.0",
      [GUS + "HarvestHealthMultiplier"]: "1.5",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "TamingSpeedMultiplier"]: "10.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "2.5",
      [GUS + "DayTimeSpeedScale"]: "0.7",
      [GUS + "NightTimeSpeedScale"]: "2.0",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "25.0",
      [GM + "BabyMatureSpeedMultiplier"]: "35.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.028",
      [GM + "BabyImprintAmountMultiplier"]: "1.0",
      [GM + "MatingIntervalMultiplier"]: "0.05",
      [GM + "MatingSpeedMultiplier"]: "5.0",
      [GM + "CropGrowthSpeedMultiplier"]: "5.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.8",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "3.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "3.0",
    },
  },
  {
    id: "ascension",
    name: "Story Ascension",
    tag: "Boss-ready · 2× Loot",
    sourceLabel: "ARK Wiki: Boss Arenas",
    sourceUrl: "https://ark.wiki.gg/wiki/Boss_Arenas",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "3.0",
      [GUS + "HarvestAmountMultiplier"]: "4.0",
      [GUS + "HarvestHealthMultiplier"]: "1.5",
      [GUS + "TamingSpeedMultiplier"]: "8.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "AllowCaveBuildingPvE"]: "False",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "2.0",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "30.0",
      [GM + "BabyMatureSpeedMultiplier"]: "45.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.023",
      [GM + "BabyImprintAmountMultiplier"]: "1.5",
      [GM + "MatingIntervalMultiplier"]: "0.04",
      [GM + "MatingSpeedMultiplier"]: "5.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "2.0",
      [GM + "FishingLootQualityMultiplier"]: "2.0",
      [GM + "CropGrowthSpeedMultiplier"]: "4.0",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "2.5",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "2.5",
    },
  },
  {
    id: "casual-10x",
    name: "Chill PvE (10×)",
    tag: "Fast & relaxed",
    sourceLabel: "ARK Wiki: Config",
    sourceUrl: "https://ark.wiki.gg/wiki/Server_configuration",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "5.0",
      [GUS + "HarvestAmountMultiplier"]: "10.0",
      [GUS + "HarvestHealthMultiplier"]: "2.0",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "TamingSpeedMultiplier"]: "15.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "AllowCaveBuildingPvE"]: "True",
      [GUS + "EnableCryoSicknessPVE"]: "False",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "NonPermanentDiseases"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "3.0",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "DayTimeSpeedScale"]: "0.6",
      [GUS + "NightTimeSpeedScale"]: "2.5",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "40.0",
      [GM + "BabyMatureSpeedMultiplier"]: "50.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.02",
      [GM + "BabyImprintAmountMultiplier"]: "2.0",
      [GM + "MatingIntervalMultiplier"]: "0.03",
      [GM + "MatingSpeedMultiplier"]: "6.0",
      [GM + "CropGrowthSpeedMultiplier"]: "6.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "2.0",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "5.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "4.0",
    },
  },
  {
    id: "small-tribes",
    name: "Small Tribes (3× PvP)",
    tag: "Wildcard Small Tribes",
    sourceLabel: "ARK Wiki: Small Tribes",
    sourceUrl: "https://ark.wiki.gg/wiki/Small_Tribes",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "False",
      [GUS + "XPMultiplier"]: "3.0",
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "3.0",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "EggHatchSpeedMultiplier"]: "2.5",
      [GM + "BabyMatureSpeedMultiplier"]: "2.5",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.4",
      [GM + "MatingIntervalMultiplier"]: "0.5",
      [GM + "CropGrowthSpeedMultiplier"]: "2.0",
    },
  },
  {
    id: "pvp-5x",
    name: "Fast PvP (5×)",
    tag: "Action PvP cluster",
    sourceLabel: "ARK Wiki: Config",
    sourceUrl: "https://ark.wiki.gg/wiki/Server_configuration",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "False",
      [GUS + "XPMultiplier"]: "5.0",
      [GUS + "HarvestAmountMultiplier"]: "5.0",
      [GUS + "HarvestHealthMultiplier"]: "1.5",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "TamingSpeedMultiplier"]: "10.0",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "EnablePvPGamma"]: "True",
      [GUS + "StructureResistanceMultiplier"]: "0.7",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "20.0",
      [GM + "BabyMatureSpeedMultiplier"]: "20.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.05",
      [GM + "MatingIntervalMultiplier"]: "0.1",
      [GM + "MatingSpeedMultiplier"]: "4.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.5",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "2.5",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "2.5",
    },
  },
  {
    id: "breeding-lab",
    name: "Mutation & Breeding Lab",
    tag: "75× Mature · 10m Mate",
    sourceLabel: "ARK Wiki: Breeding",
    sourceUrl: "https://ark.wiki.gg/wiki/Breeding",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "4.0",
      [GUS + "HarvestAmountMultiplier"]: "5.0",
      [GUS + "TamingSpeedMultiplier"]: "10.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "EnableCryoSicknessPVE"]: "False",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "3.0",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "60.0",
      [GM + "BabyMatureSpeedMultiplier"]: "75.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.012",
      [GM + "BabyImprintAmountMultiplier"]: "2.0",
      [GM + "MatingIntervalMultiplier"]: "0.01",
      [GM + "MatingSpeedMultiplier"]: "10.0",
      [GM + "LayEggIntervalMultiplier"]: "0.35",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "3.0",
    },
  },
  {
    id: "builder",
    name: "Builder Sandbox",
    tag: "10× Weight · No Clip",
    sourceLabel: "Structures Plus (S+)",
    sourceUrl: "https://steamcommunity.com/sharedfiles/filedetails/?id=731604991",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "6.0",
      [GUS + "HarvestAmountMultiplier"]: "10.0",
      [GUS + "HarvestHealthMultiplier"]: "2.0",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "TamingSpeedMultiplier"]: "12.0",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "AllowCaveBuildingPvE"]: "True",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "PerPlatformMaxStructuresMultiplier"]: "3.0",
      [GUS + "OverrideStructurePlatformPrevention"]: "True",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DayTimeSpeedScale"]: "0.4",
      [GUS + "NightTimeSpeedScale"]: "3.0",
      [GM + "bDisableStructurePlacementCollision"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "30.0",
      [GM + "BabyMatureSpeedMultiplier"]: "35.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.025",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "10.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "5.0",
    },
  },
  {
    id: "mega-25x",
    name: "Mega 25× / Lv 180",
    tag: "Instant action",
    sourceLabel: "ARK Wiki: Config",
    sourceUrl: "https://ark.wiki.gg/wiki/Server_configuration",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "6.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "15.0",
      [GUS + "HarvestAmountMultiplier"]: "25.0",
      [GUS + "HarvestHealthMultiplier"]: "2.0",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "ItemStackSizeMultiplier"]: "5.0",
      [GUS + "TamingSpeedMultiplier"]: "30.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "EnableCryoSicknessPVE"]: "False",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "5.0",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "80.0",
      [GM + "BabyMatureSpeedMultiplier"]: "100.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.01",
      [GM + "BabyImprintAmountMultiplier"]: "2.5",
      [GM + "MatingIntervalMultiplier"]: "0.01",
      [GM + "MatingSpeedMultiplier"]: "10.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "3.0",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "10.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "5.0",
    },
  },
  {
    id: "hardcore",
    name: "Gritty Survival",
    tag: "1.5× Wild Dmg · Dark",
    sourceLabel: "NeddyTheNoodle",
    sourceUrl: "https://www.youtube.com/@NeddyTheNoodle",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "1.0",
      [GUS + "HarvestAmountMultiplier"]: "1.5",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "2.0",
      [GUS + "DinoDamageMultiplier"]: "1.5",
      [GUS + "ServerCrosshair"]: "False",
      [GUS + "ShowFloatingDamageText"]: "False",
      [GUS + "DisablePvEGamma"]: "True",
      [GUS + "NightTimeSpeedScale"]: "0.75",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "EggHatchSpeedMultiplier"]: "3.0",
      [GM + "BabyMatureSpeedMultiplier"]: "3.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.33",
      [GM + "MatingIntervalMultiplier"]: "0.5",
    },
  },
  {
    id: "official-1x",
    name: "Official 1× Baseline",
    tag: "Unboosted · Lv 150",
    sourceLabel: "ARK Wiki: Difficulty",
    sourceUrl: "https://ark.wiki.gg/wiki/Difficulty",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "False",
      [GUS + "XPMultiplier"]: "1.0",
      [GUS + "HarvestAmountMultiplier"]: "1.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "1.0",
      [GUS + "GlobalSpoilingTimeMultiplier"]: "1.0",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "EggHatchSpeedMultiplier"]: "1.0",
      [GM + "BabyMatureSpeedMultiplier"]: "1.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "1.0",
      [GM + "BabyImprintAmountMultiplier"]: "1.0",
      [GM + "MatingIntervalMultiplier"]: "1.0",
      [GM + "CropGrowthSpeedMultiplier"]: "1.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.0",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "1.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "1.0",
    },
  },
];

export const CURATED_MODS = [
  { id: "2182894352", name: "Custom Dino Levels", note: "Fixes The Island's ~2.5% high-level skew to Ragnarok/high-level odds. Supports WantsHighLevels / WantsRagLevels." },
  { id: "731604991", name: "Structures Plus (S+)", note: "Clean snapping, resource pull, pickup gun, quieter generators. Place near top." },
  { id: "1609138312", name: "Dino Storage v2", note: "Soul Traps with zero cryo sickness and lag-free dino storage terminals." },
  { id: "1404697612", name: "Awesome SpyGlass!", note: "Wild stat points, torpor, and taming food directly on screen." },
  { id: "761535755", name: "Ultra Stacks", note: "Bigger item stacks + lighter weight. Always place last in load order." },
  { id: "889745138", name: "Awesome Teleporters!", note: "Teleport pads, dino tracker, and corpse recovery remote." },
  { id: "1428596566", name: "Auto Engrams!", note: "Unlocks engrams automatically on level-up for small tribes." },
  { id: "1565015734", name: "Kraken's Better Dinos", note: "Vanilla creature TLC and harvesting improvements." },
  { id: "1931415003", name: "Best Eggs!", note: "Egg Maker merges top parent stats for mutation breeding." },
  { id: "1967741708", name: "Lethal's Reusables", note: "Reusable grappling hook, parachute, bola, spear, and flare." },
];

export const FRIENDLY_NAMES: Record<string, string> = {
  "PerLevelStatsMultiplier_Player[0]": "Player Health / level",
  "PerLevelStatsMultiplier_Player[1]": "Player Stamina / level",
  "PerLevelStatsMultiplier_Player[7]": "Player Weight / level",
  "PerLevelStatsMultiplier_Player[8]": "Player Melee / level",
  "PerLevelStatsMultiplier_Player[9]": "Player Speed / level",
  "PerLevelStatsMultiplier_Player[10]": "Player Fortitude / level",
  "PerLevelStatsMultiplier_DinoTamed[1]": "Tamed Dino Stamina / level",
  "PerLevelStatsMultiplier_DinoTamed[7]": "Tamed Dino Weight / level",
};

const TERMS = /(PvPvE|PvE|PvP|ARK|XP|HUD|AFK|UI|ID|TEK|URL)/;
export function friendlyLabel(name: string): string {
  if (FRIENDLY_NAMES[name]) return FRIENDLY_NAMES[name];
  const split = (s: string) =>
    s
      .replace(/_/g, " ")
      .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
      .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2");
  return name
    .replace(/^b(?=[A-Z])/, "")
    .split(TERMS)
    .map((p, i) => (i % 2 ? ` ${p} ` : split(p)))
    .join("")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^./, (c) => c.toUpperCase());
}

export function settingKey(item: Pick<CatalogItem, "file" | "section" | "name">): string {
  return `${item.file}|${item.section}|${item.name}`;
}

export function knockoutStats(c: CreatureSpec, wildLvl: number) {
  const avgHpPts = Math.max(0, (wildLvl - 1) / 7);
  const avgHp = Math.round(c.hp + c.hpWild * avgHpPts);
  const torpor = Math.round(c.torpor + c.torporWild * (wildLvl - 1));
  const darts = Math.ceil(torpor / (221 * c.headMult));
  const shock = Math.ceil(torpor / (442 * c.headMult));
  const arrows = Math.ceil(torpor / (157.5 * c.headMult));
  const killRisk = arrows * 35 * c.headMult > avgHp * 0.85;
  return { avgHp, torpor, darts, shock, arrows, killRisk };
}

export function tamingStats(c: CreatureSpec, wildLvl: number, tamingMult: number, dinoFoodMult: number) {
  const aff = c.aff0 + c.affPL * wildLvl;
  const eff = Math.max(0.1, tamingMult);
  const foodRate = Math.max(0.01, c.foodPS * Math.max(0.1, dinoFoodMult));
  // Standard ASE food affinity values (Kibble 400 / Prime or Crops 150 / Raw or Mejo 50)
  const kibbleCnt = Math.max(1, Math.ceil(aff / (400 * eff)));
  const primeCnt = Math.max(1, Math.ceil(aff / (150 * eff)));
  const rawCnt = Math.max(1, Math.ceil(aff / (50 * eff)));
  const kibbleMin = (kibbleCnt * 80) / (foodRate * 60);
  const primeMin = (primeCnt * 50) / (foodRate * 60);
  const rawMin = (rawCnt * 50) / (foodRate * 60);
  const totalTorpor = c.torpor + c.torporWild * (wildLvl - 1);
  const narcs = (mins: number) => Math.max(0, Math.ceil((mins * 60 * c.torporPS - totalTorpor * 0.7) / 40));
  return {
    kibbleCnt,
    kibbleMin,
    kibbleNarc: narcs(kibbleMin),
    primeCnt,
    primeMin,
    primeNarc: narcs(primeMin),
    rawCnt,
    rawMin,
    rawNarc: narcs(rawMin),
  };
}

export function breedingStats(
  c: CreatureSpec,
  hatchMult: number,
  matureMult: number,
  cuddleInt: number,
  imprintAmt: number,
) {
  const cuddleMin = 480 * Math.max(0.001, cuddleInt);
  const hatchM = c.hatchMin / Math.max(0.1, hatchMult);
  const matureM = c.matureMin / Math.max(0.1, matureMult);
  const cuddles = Math.floor(matureM / cuddleMin);
  const pctPer = cuddles > 0 ? Math.min(100, (100 / cuddles) * Math.max(0.1, imprintAmt)) : 0;
  const maxImprint = Math.min(100, Math.round(cuddles * pctPer));
  const status: "ok" | "tight" | "broken" =
    maxImprint >= 100
      ? matureM - cuddles * cuddleMin < 2.5 && cuddles === 1
        ? "tight"
        : "ok"
      : "broken";
  return { hatchM, matureM, cuddles, pctPer: Math.round(pctPer), maxImprint, status, cuddleMin };
}

/** Beacon-style reverse solver: given target Rex raise minutes & target imprint count, compute exact multipliers. */
export function solveBreedingTarget(targetRexMin: number, targetImprints: number) {
  const rexBaseMat = 5556; // UE4 Obelisk Rex maturationTime (333,333s = 5,555.6 min)
  const matureMult = +(rexBaseMat / Math.max(15, targetRexMin)).toFixed(1);
  const hatchMult = +Math.max(1, matureMult * 0.8).toFixed(1);
  // Pick cuddle interval comfortably inside targetImprints (with 12% buffer before maturation)
  const desiredCuddleMin = (targetRexMin * 0.88) / Math.max(1, targetImprints);
  const cuddleInt = +Math.max(0.003, Math.min(2.0, desiredCuddleMin / 480)).toFixed(3);
  const actualCuddles = Math.max(1, Math.floor(targetRexMin / (480 * cuddleInt)));
  const imprintAmt = actualCuddles < targetImprints ? +(targetImprints / actualCuddles).toFixed(2) : 1.0;
  return { matureMult, hatchMult, cuddleInt, imprintAmt };
}
