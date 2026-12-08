import creaturesRaw from "../data/creatures.json";
import type { CatalogItem, CreatureSpec } from "./types";
import { roundRate } from "./rates";
import { durMin } from "./api";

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
    id: "pve-3x",
    name: "3× Balanced PvE",
    tag: "3× All · 10× Breed · Lv 150",
    sourceLabel: "Community 3× PvE",
    sourceUrl: "https://ark.wiki.gg/wiki/Server_configuration",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "3.0",
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "ItemStackSizeMultiplier"]: "3.0",
      [GUS + "TamingSpeedMultiplier"]: "3.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "ServerCrosshair"]: "True",
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.0",
      [GUS + "DayTimeSpeedScale"]: "0.8",
      [GUS + "NightTimeSpeedScale"]: "1.5",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "10.0",
      [GM + "BabyMatureSpeedMultiplier"]: "10.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.1",
      [GM + "BabyImprintAmountMultiplier"]: "1.5",
      [GM + "MatingIntervalMultiplier"]: "0.2",
      [GM + "MatingSpeedMultiplier"]: "3.0",
      [GM + "CropGrowthSpeedMultiplier"]: "3.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.5",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "2.0",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "1.5",
    },
  },
  {
    id: "pve-3x-vanilla",
    name: "3× Vanilla+ PvE",
    tag: "2× XP · 3× Gather/Tame · 5× Breed",
    sourceLabel: "ARK Wiki: Config",
    sourceUrl: "https://ark.wiki.gg/wiki/Server_configuration",
    values: {
      [GUS + "DifficultyOffset"]: "1.0",
      [GUS + "OverrideOfficialDifficulty"]: "5.0",
      [GUS + "serverPVE"]: "True",
      [GUS + "XPMultiplier"]: "2.0",
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "ItemStackSizeMultiplier"]: "2.0",
      [GUS + "TamingSpeedMultiplier"]: "3.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "ServerCrosshair"]: "True",
      [GM + "GlobalSpoilingTimeMultiplier"]: "1.5",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GUS + "DisableStructureDecayPvE"]: "True",
      [GUS + "DisableDinoDecayPvE"]: "True",
      [GM + "bUseSingleplayerSettings"]: "False",
      [GM + "bAllowUnlimitedRespecs"]: "True",
      [GM + "EggHatchSpeedMultiplier"]: "5.0",
      [GM + "BabyMatureSpeedMultiplier"]: "5.0",
      [GM + "BabyCuddleIntervalMultiplier"]: "0.2",
      [GM + "BabyImprintAmountMultiplier"]: "1.0",
      [GM + "MatingIntervalMultiplier"]: "0.25",
      [GM + "MatingSpeedMultiplier"]: "2.0",
      [GM + "CropGrowthSpeedMultiplier"]: "2.0",
      [GM + "SupplyCrateLootQualityMultiplier"]: "1.2",
      [GM + "PerLevelStatsMultiplier_Player[7]"]: "1.5",
      [GM + "PerLevelStatsMultiplier_DinoTamed[7]"]: "1.25",
    },
  },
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.0",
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
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "5.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "ServerCrosshair"]: "True",
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.0",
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.5",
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.0",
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
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "UseOptimizedHarvestingHealth"]: "True",
      [GUS + "TamingSpeedMultiplier"]: "10.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.5",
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
      [GUS + "HarvestAmountMultiplier"]: "3.0",
      [GUS + "HarvestHealthMultiplier"]: "1.0",
      [GUS + "TamingSpeedMultiplier"]: "5.0",
      [GUS + "AllowFlyerCarryPvE"]: "True",
      [GUS + "AlwaysAllowStructurePickup"]: "True",
      [GUS + "AllowCaveBuildingPvE"]: "False",
      [GUS + "ShowFloatingDamageText"]: "True",
      [GUS + "ShowMapPlayerLocation"]: "True",
      [GUS + "AllowAnyoneBabyImprintCuddle"]: "True",
      [GM + "GlobalSpoilingTimeMultiplier"]: "2.0",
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "3.0",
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
      [GUS + "HarvestHealthMultiplier"]: "1.0",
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "3.0",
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "5.0",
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
      [GM + "GlobalSpoilingTimeMultiplier"]: "1.0",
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

/** The editor's sections; presets and templates apply and save by these, so any part can come from any card. */
export type SectionId = "harvest" | "taming" | "breeding" | "dinos" | "stats" | "building" | "world";

export interface SettingGroup {
  id: string;
  title: string;
  note?: string;
  names: readonly string[];
}

/** The 6 build-anywhere toggles turned on by the one-click action in the Building tab. */
export const BUILD_ANYWHERE_KEYS = [
  "bDisableStructurePlacementCollision",
  "bIgnoreStructuresPreventionVolumes",
  "PvEAllowStructuresAtSupplyDrops",
  "AllowCaveBuildingPvE",
  "AllowCrateSpawnsOnTopOfStructures",
  "OverrideStructurePlatformPrevention",
] as const;

export const BUILDING_GROUPS: ReadonlyArray<SettingGroup> = [
  {
    id: "build-anywhere",
    title: "Build anywhere",
    note: "Removes terrain clipping, prevention zones, cave, supply drop, and platform saddle restrictions.",
    names: [
      "bDisableStructurePlacementCollision",
      "bIgnoreStructuresPreventionVolumes",
      "PvEAllowStructuresAtSupplyDrops",
      "AllowCaveBuildingPvE",
      "AllowCrateSpawnsOnTopOfStructures",
      "OverrideStructurePlatformPrevention",
      "bAllowPlatformSaddleMultiFloors",
      "bFlyerPlatformAllowUnalignedDinoBasing",
    ],
  },
  {
    id: "structures",
    title: "Structure pickup, platforms & decay",
    names: [
      "AlwaysAllowStructurePickup",
      "StructurePickupTimeAfterPlacement",
      "StructurePickupHoldDuration",
      "DisableStructureDecayPvE",
      "PerPlatformMaxStructuresMultiplier",
      "PlatformSaddleBuildAreaBoundsMultiplier",
      "MaxPlatformSaddleStructureLimit",
      "StructureDamageMultiplier",
      "StructureResistanceMultiplier",
      "StructurePreventResourceRadiusMultiplier",
      "ResourceNoReplenishRadiusStructures",
      "FuelConsumptionIntervalMultiplier",
      "AllowIntegratedSPlusStructures",
      "ForceAllStructureLocking",
      "bLimitTurretsInRange",
      "LimitTurretsNum",
      "TheMaxStructuresInRange",
    ],
  },
];

export const STATS_GROUPS: ReadonlyArray<SettingGroup> = [
  {
    id: "player-per-level",
    title: "Player stats per level",
    names: [
      "PerLevelStatsMultiplier_Player[0]",
      "PerLevelStatsMultiplier_Player[1]",
      "PerLevelStatsMultiplier_Player[3]",
      "PerLevelStatsMultiplier_Player[4]",
      "PerLevelStatsMultiplier_Player[5]",
      "PerLevelStatsMultiplier_Player[7]",
      "PerLevelStatsMultiplier_Player[8]",
      "PerLevelStatsMultiplier_Player[9]",
      "PerLevelStatsMultiplier_Player[10]",
      "PerLevelStatsMultiplier_Player[11]",
    ],
  },
  {
    id: "player-drain",
    title: "Player drain, regen & survival",
    names: [
      "PlayerCharacterFoodDrainMultiplier",
      "PlayerCharacterWaterDrainMultiplier",
      "PlayerCharacterStaminaDrainMultiplier",
      "PlayerCharacterHealthRecoveryMultiplier",
      "OxygenSwimSpeedStatMultiplier",
      "PlayerDamageMultiplier",
      "PlayerResistanceMultiplier",
      "MaxFallSpeedMultiplier",
      "bAllowUnlimitedRespecs",
    ],
  },
  {
    id: "dino-tamed-per-level",
    title: "Tamed dino stats per level",
    names: [
      "PerLevelStatsMultiplier_DinoTamed[0]",
      "PerLevelStatsMultiplier_DinoTamed[1]",
      "PerLevelStatsMultiplier_DinoTamed[3]",
      "PerLevelStatsMultiplier_DinoTamed[4]",
      "PerLevelStatsMultiplier_DinoTamed[7]",
      "PerLevelStatsMultiplier_DinoTamed[8]",
      "PerLevelStatsMultiplier_DinoTamed[9]",
    ],
  },
  {
    id: "dino-drain-flyers",
    title: "Dino drain, regen & flyers",
    names: [
      "DinoCharacterFoodDrainMultiplier",
      "TamedDinoCharacterFoodDrainMultiplier",
      "DinoCharacterStaminaDrainMultiplier",
      "DinoCharacterHealthRecoveryMultiplier",
      "bAllowFlyerSpeedLeveling",
      "AllowFlyingStaminaRecovery",
      "bForceCanRideFliers",
    ],
  },
];

export const STATS_ADVANCED_GROUPS: ReadonlyArray<SettingGroup> = [
  {
    id: "dino-tamed-add",
    title: "Tamed dino bonus add (on tame)",
    note: "Scales the flat stat bonus a creature gets when taming finishes.",
    names: [
      "PerLevelStatsMultiplier_DinoTamed_Add[0]",
      "PerLevelStatsMultiplier_DinoTamed_Add[1]",
      "PerLevelStatsMultiplier_DinoTamed_Add[3]",
      "PerLevelStatsMultiplier_DinoTamed_Add[4]",
      "PerLevelStatsMultiplier_DinoTamed_Add[7]",
      "PerLevelStatsMultiplier_DinoTamed_Add[8]",
      "PerLevelStatsMultiplier_DinoTamed_Add[9]",
    ],
  },
  {
    id: "dino-tamed-affinity",
    title: "Tamed dino taming affinity (effectiveness)",
    note: "Scales the bonus from taming effectiveness.",
    names: [
      "PerLevelStatsMultiplier_DinoTamed_Affinity[0]",
      "PerLevelStatsMultiplier_DinoTamed_Affinity[1]",
      "PerLevelStatsMultiplier_DinoTamed_Affinity[3]",
      "PerLevelStatsMultiplier_DinoTamed_Affinity[4]",
      "PerLevelStatsMultiplier_DinoTamed_Affinity[7]",
      "PerLevelStatsMultiplier_DinoTamed_Affinity[8]",
      "PerLevelStatsMultiplier_DinoTamed_Affinity[9]",
    ],
  },
  {
    id: "dino-wild-per-level",
    title: "Wild dino stats per level",
    names: [
      "PerLevelStatsMultiplier_DinoWild[0]",
      "PerLevelStatsMultiplier_DinoWild[1]",
      "PerLevelStatsMultiplier_DinoWild[3]",
      "PerLevelStatsMultiplier_DinoWild[4]",
      "PerLevelStatsMultiplier_DinoWild[7]",
      "PerLevelStatsMultiplier_DinoWild[8]",
      "PerLevelStatsMultiplier_DinoWild[9]",
    ],
  },
  {
    id: "player-base-stats",
    title: "Player starting base stats",
    note: "Applies on spawn and after a Mindwipe respec.",
    names: [
      "PlayerBaseStatMultipliers[0]",
      "PlayerBaseStatMultipliers[1]",
      "PlayerBaseStatMultipliers[3]",
      "PlayerBaseStatMultipliers[4]",
      "PlayerBaseStatMultipliers[5]",
      "PlayerBaseStatMultipliers[7]",
      "PlayerBaseStatMultipliers[8]",
      "PlayerBaseStatMultipliers[9]",
      "PlayerBaseStatMultipliers[10]",
      "PlayerBaseStatMultipliers[11]",
    ],
  },
];

const ALL_STAT_SECTION_NAMES: string[] = [
  ...Array.from({ length: 12 }, (_, i) => `PerLevelStatsMultiplier_Player[${i}]`),
  ...Array.from({ length: 11 }, (_, i) => `PerLevelStatsMultiplier_DinoTamed[${i}]`),
  ...Array.from({ length: 11 }, (_, i) => `PerLevelStatsMultiplier_DinoTamed_Add[${i}]`),
  ...Array.from({ length: 11 }, (_, i) => `PerLevelStatsMultiplier_DinoTamed_Affinity[${i}]`),
  ...Array.from({ length: 11 }, (_, i) => `PerLevelStatsMultiplier_DinoWild[${i}]`),
  ...Array.from({ length: 12 }, (_, i) => `PlayerBaseStatMultipliers[${i}]`),
  "PlayerCharacterFoodDrainMultiplier",
  "PlayerCharacterWaterDrainMultiplier",
  "PlayerCharacterStaminaDrainMultiplier",
  "PlayerCharacterHealthRecoveryMultiplier",
  "OxygenSwimSpeedStatMultiplier",
  "PlayerDamageMultiplier",
  "PlayerResistanceMultiplier",
  "MaxFallSpeedMultiplier",
  "bAllowUnlimitedRespecs",
  "TamedDinoCharacterFoodDrainMultiplier",
  "DinoCharacterStaminaDrainMultiplier",
  "DinoCharacterHealthRecoveryMultiplier",
  "bAllowFlyerSpeedLeveling",
  "AllowFlyingStaminaRecovery",
  "bForceCanRideFliers",
];

export const SECTIONS: ReadonlyArray<{ id: SectionId; label: string; names: string[] }> = [
  {
    id: "harvest",
    label: "Harvest & XP",
    names: [
      "XPMultiplier",
      "KillXPMultiplier",
      "CraftXPMultiplier",
      "HarvestAmountMultiplier",
      "HarvestHealthMultiplier",
      "UseOptimizedHarvestingHealth",
      "ClampResourceHarvestDamage",
      "SupplyCrateLootQualityMultiplier",
      "FishingLootQualityMultiplier",
      "ItemStackSizeMultiplier",
      "ResourcesRespawnPeriodMultiplier",
      "CropGrowthSpeedMultiplier",
    ],
  },
  {
    id: "taming",
    label: "Taming",
    names: [
      "TamingSpeedMultiplier",
      "DinoCharacterFoodDrainMultiplier",
      "PassiveTameIntervalMultiplier",
      "WildDinoCharacterFoodDrainMultiplier",
      "WildDinoTorporDrainMultiplier",
    ],
  },
  {
    id: "breeding",
    label: "Breeding",
    names: [
      "BabyMatureSpeedMultiplier",
      "EggHatchSpeedMultiplier",
      "BabyCuddleIntervalMultiplier",
      "BabyImprintAmountMultiplier",
      "MatingIntervalMultiplier",
      "MatingSpeedMultiplier",
      "AllowAnyoneBabyImprintCuddle",
      "BabyFoodConsumptionSpeedMultiplier",
      "LayEggIntervalMultiplier",
    ],
  },
  {
    id: "dinos",
    label: "Difficulty & dinos",
    names: [
      "DinoCountMultiplier",
      "DinoDamageMultiplier",
      "DinoResistanceMultiplier",
      "TamedDinoDamageMultiplier",
      "TamedDinoResistanceMultiplier",
      "AllowFlyerCarryPvE",
      "MaxTamedDinos",
      "EnableCryoSicknessPVE",
      "OverrideOfficialDifficulty",
      "DifficultyOffset",
    ],
  },
  {
    id: "stats",
    label: "Player & dino stats",
    names: ALL_STAT_SECTION_NAMES,
  },
  {
    id: "building",
    label: "Building",
    names: [
      ...BUILDING_GROUPS.flatMap((g) => [...g.names]),
      "PreventFloatingFoundationsInAir",
      "PreventStructurePainting",
    ],
  },
  {
    id: "world",
    label: "World & rules",
    names: [
      "serverPVE",
      "DayCycleSpeedScale",
      "DayTimeSpeedScale",
      "NightTimeSpeedScale",
      "GlobalSpoilingTimeMultiplier",
      "GlobalItemDecompositionTimeMultiplier",
      "GlobalCorpseDecompositionTimeMultiplier",
      "UseCorpseLifeSpanMultiplier",
      "bUseCorpseLocator",
      "DisableDinoDecayPvE",
      "ShowFloatingDamageText",
      "ShowMapPlayerLocation",
      "ServerCrosshair",
      "AllowThirdPersonPlayer",
      "DisableWeatherFog",
      "bPvEDisableFriendlyFire",
      "bDisableFriendlyFire",
      "bAutoUnlockAllEngrams",
      "CrossARKAllowForeignDinoDownloads",
      "bUseSingleplayerSettings",
    ],
  },
];

export const SECTION_IDS: SectionId[] = SECTIONS.map((s) => s.id);
const SECTION_OF = new Map<string, SectionId>();
for (const s of SECTIONS) {
  for (const n of s.names) {
    const key = n.toLowerCase();
    if (!SECTION_OF.has(key)) SECTION_OF.set(key, s.id);
  }
}

/** Section a setting belongs to, by its name or full key; anything unlisted is a world rule. */
export function sectionOf(keyOrName: string): SectionId {
  return SECTION_OF.get(keyOrName.slice(keyOrName.lastIndexOf("|") + 1).toLowerCase()) ?? "world";
}

/**
 * The few numbers each preset row shows for a section, so presets compare at a glance. "wild" is the wild level cap;
 * a name starting with "=" is a gameplay result from DERIVED.
 */
export const HEADLINES: Record<SectionId | "all", ReadonlyArray<readonly [label: string, name: string]>> = {
  all: [
    ["XP", "XPMultiplier"],
    ["Berries", "=berries"],
    ["Stone/rock", "=stoneRock"],
    ["Flint/rock", "=flintRock"],
    ["Anky metal", "=ankyMetal"],
    ["Taming", "TamingSpeedMultiplier"],
    ["Rex tame", "=rexTame"],
    ["Mature", "BabyMatureSpeedMultiplier"],
    ["Rex raise", "=rexRaise"],
    ["Hatch", "EggHatchSpeedMultiplier"],
    ["Cuddle", "BabyCuddleIntervalMultiplier"],
    ["Wild Lv", "wild"],
  ],
  harvest: [
    ["XP", "XPMultiplier"],
    ["Berries", "=berries"],
    ["Stone/rock", "=stoneRock"],
    ["Flint/rock", "=flintRock"],
    ["Anky metal", "=ankyMetal"],
    ["Pick metal", "=pickMetal"],
    ["Stacks", "ItemStackSizeMultiplier"],
    ["Loot", "SupplyCrateLootQualityMultiplier"],
  ],
  taming: [
    ["Taming", "TamingSpeedMultiplier"],
    ["Rex tame", "=rexTame"],
    ["Argy tame", "=argyTame"],
    ["Giga tame", "=gigaTame"],
    ["Dino food", "DinoCharacterFoodDrainMultiplier"],
    ["Passive", "PassiveTameIntervalMultiplier"],
    ["Torpor drain", "WildDinoTorporDrainMultiplier"],
  ],
  breeding: [
    ["Mature", "BabyMatureSpeedMultiplier"],
    ["Rex raise", "=rexRaise"],
    ["Hatch", "EggHatchSpeedMultiplier"],
    ["Cuddle", "BabyCuddleIntervalMultiplier"],
    ["Imprint", "BabyImprintAmountMultiplier"],
    ["Mating", "MatingIntervalMultiplier"],
  ],
  dinos: [
    ["Wild Lv", "wild"],
    ["Dino dmg", "DinoDamageMultiplier"],
    ["Dino count", "DinoCountMultiplier"],
    ["Flyer carry", "AllowFlyerCarryPvE"],
    ["Cryo sick", "EnableCryoSicknessPVE"],
  ],
  stats: [
    ["Player wt/lv", "PerLevelStatsMultiplier_Player[7]"],
    ["Dino HP/lv", "PerLevelStatsMultiplier_DinoTamed[0]"],
    ["Dino wt/lv", "PerLevelStatsMultiplier_DinoTamed[7]"],
    ["Food drain", "PlayerCharacterFoodDrainMultiplier"],
    ["Respecs", "bAllowUnlimitedRespecs"],
  ],
  building: [
    ["No clip", "bDisableStructurePlacementCollision"],
    ["No-build zones", "bIgnoreStructuresPreventionVolumes"],
    ["Caves", "AllowCaveBuildingPvE"],
    ["Pickup", "AlwaysAllowStructurePickup"],
    ["Platform ×", "PerPlatformMaxStructuresMultiplier"],
  ],
  world: [
    ["PvE", "serverPVE"],
    ["Spoil", "GlobalSpoilingTimeMultiplier"],
    ["Day", "DayTimeSpeedScale"],
    ["Night", "NightTimeSpeedScale"],
    ["Map pin", "ShowMapPlayerLocation"],
  ],
};

/** Wild level cap the game uses for these difficulty values (The Island scale). */
export function wildLevelCap(override: number, offset: number): number {
  const eff = override > 0 ? override : Math.max(0.2, offset * 4);
  return Math.max(30, Math.round(eff * 30));
}

/** What Singleplayer Settings quietly multiplies on top of the ini values. */
export const SP = { xp: 2, taming: 2.5, hatch: 10, mature: 36.799, cuddle: 0.167 } as const;

/** The multipliers the game actually runs with, Singleplayer Settings folded in. */
export interface Rates {
  sp: boolean;
  xp: number;
  killXp: number;
  craftXp: number;
  taming: number;
  dinoFood: number;
  harvest: number;
  harvestHealth: number;
  hatch: number;
  mature: number;
  cuddleInt: number;
  imprintAmt: number;
  wild: number;
}

export function ratesOf(num: (name: string, def: number) => number, flag: (name: string, def: boolean) => boolean): Rates {
  const sp = flag("bUseSingleplayerSettings", false);
  const f = (k: keyof typeof SP) => (sp ? SP[k] : 1);
  return {
    sp,
    xp: num("XPMultiplier", 1) * f("xp"),
    killXp: num("KillXPMultiplier", 1),
    craftXp: num("CraftXPMultiplier", 1),
    taming: num("TamingSpeedMultiplier", 1) * f("taming"),
    dinoFood: num("DinoCharacterFoodDrainMultiplier", 1),
    harvest: num("HarvestAmountMultiplier", 1),
    harvestHealth: num("HarvestHealthMultiplier", 1),
    hatch: num("EggHatchSpeedMultiplier", 1) * f("hatch"),
    mature: num("BabyMatureSpeedMultiplier", 1) * f("mature"),
    cuddleInt: num("BabyCuddleIntervalMultiplier", 1) * f("cuddle"),
    imprintAmt: num("BabyImprintAmountMultiplier", 1),
    wild: wildLevelCap(num("OverrideOfficialDifficulty", 0), num("DifficultyOffset", 1)),
  };
}

// Survivor XP from ark.wiki.gg/wiki/Leveling: total XP to reach a level [multiplayer, Singleplayer Settings],
// base crafting XP per item, and base kill XP at level 1 (it grows 10% of base per wild level).
const LEVEL_XP = { 38: [7030, 7030], 62: [21078, 18970], 74: [85000, 29841], 105: [4098538, 307122] } as const;
const CRAFT_XP = { narcotic: 8, raft: 375 };
const KILL_XP = { rex: 120, alphaRaptor: 1060 };

export type Milestone = keyof typeof LEVEL_XP;
export const MILESTONES: ReadonlyArray<{ level: Milestone; unlock: string }> = [
  { level: 38, unlock: "Pteranodon saddle" },
  { level: 62, unlock: "Argentavis saddle" },
  { level: 74, unlock: "Rex saddle" },
  { level: 105, unlock: "Max level before bosses" },
];

/** How much real play a survivor level costs: crafts or wild kills at the wild level cap. */
export function levelCost(r: Rates, level: Milestone) {
  const xp = LEVEL_XP[level][r.sp ? 1 : 0];
  const craft = Math.max(1e-6, r.xp * r.craftXp);
  const kill = Math.max(1e-6, r.xp * r.killXp * (1 + 0.1 * (r.wild - 1)));
  return {
    xp,
    narcotics: Math.ceil(xp / (CRAFT_XP.narcotic * craft)),
    rafts: Math.ceil(xp / (CRAFT_XP.raft * craft)),
    rexKills: Math.ceil(xp / (KILL_XP.rex * kill)),
    alphaRaptorKills: Math.ceil(xp / (KILL_XP.alphaRaptor * kill)),
  };
}

const byName = (n: string) => CREATURES.find((c) => c.name === n)!;

/** Base yields at 1× official ASE (derived from StoneHarvestComponent_LowHealth, MetalHarvestComponent_Rich & SeedHarvestComponent). */
const BERRY_BUSH = 4;
export function harvestYields(r: Rates) {
  const rockHits = Math.max(1, Math.round(6 * r.harvestHealth));
  const pickHits = Math.max(1, Math.round(14 * r.harvestHealth));
  const ankyHits = Math.max(1, Math.round(4 * r.harvestHealth));
  const nodeScale = r.harvest * r.harvestHealth;
  return {
    rockHits,
    pickHits,
    ankyHits,
    berries: Math.round(BERRY_BUSH * r.harvest),
    stone: Math.round(4 * nodeScale),
    flint: Math.round(11 * nodeScale),
    pickMetal: Math.round(150 * nodeScale),
    ankyMetal: Math.round(240 * nodeScale),
  };
}

/** Gameplay results the preset rows show next to the multipliers, so a row says what you actually get. */
export const DERIVED: Record<string, { label?: (r: Rates) => string; value: (r: Rates) => number; fmt: (v: number) => string; what: string }> = {
  "=berries": { value: (r) => harvestYields(r).berries, fmt: (v) => v.toLocaleString(), what: "Berries from one bush by hand (about 4 at 1×)" },
  "=stoneRock": { value: (r) => harvestYields(r).stone, fmt: (v) => v.toLocaleString(), what: "Stone from one river rock with a stone pick" },
  "=flintRock": { value: (r) => harvestYields(r).flint, fmt: (v) => v.toLocaleString(), what: "Flint from one river rock with a stone pick" },
  "=ankyMetal": { value: (r) => harvestYields(r).ankyMetal, fmt: (v) => v.toLocaleString(), what: "Raw metal from one rich node with an Ankylosaurus at 300% melee" },
  "=pickMetal": { value: (r) => harvestYields(r).pickMetal, fmt: (v) => v.toLocaleString(), what: "Raw metal from one rich node with a metal pick" },
  "=rexTame": tameHeadline("Rex"),
  "=argyTame": tameHeadline("Argentavis", "Argy"),
  "=gigaTame": tameHeadline("Giganotosaurus", "Giga"),
  "=rexRaise": {
    value: (r) => byName("Rex").matureMin / Math.max(0.01, r.mature),
    fmt: durMin,
    what: "Rex baby to adult",
  },
};

function tameHeadline(name: string, short = name) {
  return {
    label: (r: Rates) => `${short} ${r.wild}`,
    value: (r: Rates) => tamingStats(byName(name), r.wild, r.taming, r.dinoFood).kibbleMin,
    fmt: durMin,
    what: `${name} at the wild level cap, on kibble`,
  };
}

/** A mod's own setting, written as one `[section]` of an ini file's extra lines. */
export interface ModOption {
  title: string;
  help: string;
  file: "GameUserSettings.ini" | "Game.ini";
  section: string;
  /** [value, label, the section's lines ("" leaves the section out)] */
  choices: Array<[string, string, string]>;
}

export const CURATED_MODS: Array<{ id: string; name: string; note: string; options?: ModOption[] }> = [
  {
    id: "2182894352",
    name: "Custom Dino Levels",
    note: "Fixes The Island's ~2.5% high-level skew to Ragnarok/high-level odds. Supports WantsHighLevels / WantsRagLevels.",
    options: [
      {
        title: "Spawn curve",
        help: "How often high-level wild dinos spawn",
        file: "GameUserSettings.ini",
        section: "CustomLevelDistrib",
        choices: [
          ["high", "High levels", "WantsHighLevels=True"],
          ["rag", "Ragnarok", "WantsRagLevels=True"],
          ["off", "Mod default", ""],
        ],
      },
    ],
  },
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

const STAT_NAMES: readonly string[] = [
  "Health",
  "Stamina",
  "Torpidity",
  "Oxygen",
  "Food",
  "Water",
  "Temperature",
  "Weight",
  "Melee",
  "Speed",
  "Fortitude",
  "Crafting Speed",
];

function statFriendlyEntries(prefix: string, count: number, fmt: (stat: string) => string): Record<string, string> {
  const out: Record<string, string> = {};
  for (let i = 0; i < count; i++) out[`${prefix}[${i}]`] = fmt(STAT_NAMES[i]);
  return out;
}

export const FRIENDLY_NAMES: Record<string, string> = {
  ...statFriendlyEntries("PerLevelStatsMultiplier_Player", 12, (s) => `Player ${s} / level`),
  ...statFriendlyEntries("PerLevelStatsMultiplier_DinoTamed", 11, (s) => `Tamed Dino ${s} / level`),
  ...statFriendlyEntries("PerLevelStatsMultiplier_DinoTamed_Add", 11, (s) => `Tamed Dino ${s} (Tame Bonus Add)`),
  ...statFriendlyEntries("PerLevelStatsMultiplier_DinoTamed_Affinity", 11, (s) => `Tamed Dino ${s} (Taming Affinity)`),
  ...statFriendlyEntries("PerLevelStatsMultiplier_DinoWild", 11, (s) => `Wild Dino ${s} / level`),
  ...statFriendlyEntries("PlayerBaseStatMultipliers", 12, (s) => `Player Base ${s}`),
  // Build anywhere & structures
  bDisableStructurePlacementCollision: "Build into terrain & rocks (No Clip)",
  bIgnoreStructuresPreventionVolumes: "Ignore no-build prevention zones",
  PvEAllowStructuresAtSupplyDrops: "Build near supply drops (PvE)",
  AllowCaveBuildingPvE: "Build inside caves (PvE)",
  AllowCrateSpawnsOnTopOfStructures: "Allow supply & cave crates on structures",
  OverrideStructurePlatformPrevention: "Allow turrets & anything on platform saddles",
  bAllowPlatformSaddleMultiFloors: "Multi-floor platform saddle builds",
  bFlyerPlatformAllowUnalignedDinoBasing: "Allow unaligned dinos on flyer platforms",
  AlwaysAllowStructurePickup: "Always allow structure pickup",
  StructurePickupTimeAfterPlacement: "Structure pickup window (seconds)",
  StructurePickupHoldDuration: "Structure pickup hold time (seconds)",
  DisableStructureDecayPvE: "Disable structure decay (PvE)",
  PerPlatformMaxStructuresMultiplier: "Platform saddle structure limit",
  PlatformSaddleBuildAreaBoundsMultiplier: "Platform saddle build area",
  MaxPlatformSaddleStructureLimit: "Max platform saddle structures (server)",
  StructureDamageMultiplier: "Structure damage dealt",
  StructureResistanceMultiplier: "Structure damage taken",
  StructurePreventResourceRadiusMultiplier: "Structure resource-blocking radius",
  ResourceNoReplenishRadiusStructures: "Resource respawn distance from structures",
  FuelConsumptionIntervalMultiplier: "Fuel burn duration",
  AllowIntegratedSPlusStructures: "Allow integrated S+ structures",
  ForceAllStructureLocking: "Force all structures lockable",
  bLimitTurretsInRange: "Limit turrets in range",
  LimitTurretsNum: "Max turrets in range",
  TheMaxStructuresInRange: "Max structures in range",
  PreventFloatingFoundationsInAir: "Prevent floating foundations",
  PreventStructurePainting: "Prevent structure painting",
  // Player & dino drain, regen, survival & flyers
  PlayerCharacterFoodDrainMultiplier: "Player Food Drain",
  PlayerCharacterWaterDrainMultiplier: "Player Water Drain",
  PlayerCharacterStaminaDrainMultiplier: "Player Stamina Drain",
  PlayerCharacterHealthRecoveryMultiplier: "Player Health Recovery",
  OxygenSwimSpeedStatMultiplier: "Oxygen Swim Speed",
  PlayerDamageMultiplier: "Player Damage Dealt",
  PlayerResistanceMultiplier: "Player Damage Taken",
  MaxFallSpeedMultiplier: "Max Fall Speed",
  bAllowUnlimitedRespecs: "Unlimited Mindwipes",
  DinoCharacterFoodDrainMultiplier: "Wild & Tamed Dino Food Drain",
  TamedDinoCharacterFoodDrainMultiplier: "Tamed Dino Food Drain",
  WildDinoCharacterFoodDrainMultiplier: "Wild Dino Food Drain",
  DinoCharacterStaminaDrainMultiplier: "Dino Stamina Drain",
  DinoCharacterHealthRecoveryMultiplier: "Dino Health Recovery",
  bAllowFlyerSpeedLeveling: "Allow Flyer Speed Leveling",
  AllowFlyingStaminaRecovery: "Allow Mid-Air Flyer Stamina Recovery",
  bForceCanRideFliers: "Allow Riding Flyers in Caves & No-Fly Maps",
  // World & quality of life
  GlobalSpoilingTimeMultiplier: "Item Spoil Time",
  GlobalItemDecompositionTimeMultiplier: "Dropped Item Bag Lifespan",
  GlobalCorpseDecompositionTimeMultiplier: "Corpse Lifespan",
  UseCorpseLifeSpanMultiplier: "Corpse Decay Multiplier",
  bUseCorpseLocator: "Corpse Death Beam Locator",
  bAutoUnlockAllEngrams: "Auto-Unlock All Engrams",
  bPvEDisableFriendlyFire: "Disable Tribe Friendly Fire (PvE)",
  bDisableFriendlyFire: "Disable Tribe Friendly Fire",
  OverrideMaxExperiencePointsPlayer: "Max Player XP Cap",
  OverrideMaxExperiencePointsDino: "Max Dino XP Cap",
};

const STAT_SEARCH_ALIASES: readonly string[] = [
  "hp life vitality",
  "stam energy",
  "torpor knockout ko",
  "oxy o2 breath air swim underwater",
  "hunger eat starve",
  "thirst drink dehydrate",
  "temp heat cold weather",
  "wt carry encumbrance",
  "dmg damage attack",
  "spd move movement velocity",
  "fort insulation",
  "craft skill",
];

function statAliasEntries(prefix: string, count: number, extra: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (let i = 0; i < count; i++) out[`${prefix}[${i}]`.toLowerCase()] = `${extra} ${STAT_SEARCH_ALIASES[i]}`;
  return out;
}

const SEARCH_ALIASES: Record<string, string> = {
  ...statAliasEntries("PerLevelStatsMultiplier_Player", 12, "player survivor stat level"),
  ...statAliasEntries("PerLevelStatsMultiplier_DinoTamed", 11, "tamed dino tame creature stat level"),
  ...statAliasEntries("PerLevelStatsMultiplier_DinoTamed_Add", 11, "tamed dino tame bonus add stat"),
  ...statAliasEntries("PerLevelStatsMultiplier_DinoTamed_Affinity", 11, "tamed dino taming affinity effectiveness stat"),
  ...statAliasEntries("PerLevelStatsMultiplier_DinoWild", 11, "wild dino creature stat level"),
  ...statAliasEntries("PlayerBaseStatMultipliers", 12, "player starting base stat"),
  bdisablestructureplacementcollision: "build anywhere no clip noclip clipping terrain rocks collision snap building",
  bignorestructurespreventionvolumes: "build anywhere prevention zones no-build no build restricted building",
  pveallowstructuresatsupplydrops: "build anywhere supply drop beacon crate pve building",
  allowcavebuildingpve: "build anywhere cave caves pve building",
  allowcratespawnsontopofstructures: "build anywhere supply cave crate drop beacon building",
  overridestructureplatformprevention: "build anywhere platform saddle turrets quetz bronto raft building",
  ballowplatformsaddlemultifloors: "build anywhere platform saddle multi floor building",
  bflyerplatformallowunaligneddinobasing: "build anywhere flyer platform saddle dino building",
  alwaysallowstructurepickup: "build pickup move demolish building",
  structurepickuptimeafterplacement: "build pickup timer building",
  structurepickupholdduration: "build pickup hold building",
  disablestructuredecaypve: "build decay rot demolish building",
  perplatformmaxstructuresmultiplier: "platform saddle limit building",
  platformsaddlebuildareaboundsmultiplier: "platform saddle area bounds building",
  maxplatformsaddlestructurelimit: "platform saddle limit building",
  structurepreventresourceradiusmultiplier: "resource respawn radius near base building",
  resourcenoreplenishradiusstructures: "resource respawn radius near base building",
  fuelconsumptionintervalmultiplier: "fuel gas gasoline oil burn generator forge torch building",
  playercharacterfooddrainmultiplier: "food hunger starve eat drain player",
  playercharacterwaterdrainmultiplier: "water thirst drink dehydrate drain player",
  playercharacterstaminadrainmultiplier: "stamina stam drain tired sprint player",
  playercharacterhealthrecoverymultiplier: "health hp heal regen recovery player",
  oxygenswimspeedstatmultiplier: "oxy oxygen o2 swim water underwater speed",
  dinocharacterfooddrainmultiplier: "dino food hunger drain taming wild tamed",
  tameddinocharacterfooddrainmultiplier: "tamed dino food hunger drain",
  wilddinocharacterfooddrainmultiplier: "wild dino food hunger drain taming",
  dinocharacterstaminadrainmultiplier: "dino tamed stamina stam drain",
  dinocharacterhealthrecoverymultiplier: "dino tamed health hp heal regen recovery",
  ballowflyerspeedleveling: "flyer flier fly speed bird ptera argy wyvern",
  allowflyingstaminarecovery: "flyer flier fly stamina stam midair recovery",
  bforcecanridefliers: "flyer flier fly ride cave aberration genesis",
  ballowunlimitedrespecs: "mindwipe respec tonic reset stats",
  itemstacksizemultiplier: "stack stacks size inventory weight",
  globalspoilingtimemultiplier: "spoil rot decay food meat prime",
  globalitemdecompositiontimemultiplier: "dropped item bag despawn decay rot",
  globalcorpsedecompositiontimemultiplier: "corpse body death bag despawn decay",
  usecorpselifespanmultiplier: "corpse body death bag decay",
  busecorpselocator: "corpse death beam green light locator",
  bautounlockallengrams: "engram unlock auto",
  enablecryosicknesspve: "cryo cryopod sickness",
  allowflyercarrypve: "flyer flier carry grab pick up pve",
  maxfallspeedmultiplier: "fall damage gravity",
};

/** Multi-word plain-English search matching INI key, friendly label, topic, and common player aliases. */
export function matchesSettingQuery(item: Pick<CatalogItem, "name" | "topic">, rawQuery: string): boolean {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return true;
  const key = item.name.toLowerCase();
  const haystack = `${key} ${friendlyLabel(item.name).toLowerCase()} ${item.topic.toLowerCase()} ${SEARCH_ALIASES[key] ?? ""}`;
  if (haystack.includes(q)) return true;
  const tokens = q.split(/\s+/).filter(Boolean);
  return tokens.length > 1 && tokens.every((t) => haystack.includes(t));
}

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
  // Wildcard permanently baked 4× baseline taming into ASE 1× Official (matches Dododex: Lv150 Rex @ 1× = 17 kibble, ~54m).
  const eff = Math.max(0.1, tamingMult) * 4;
  const foodRate = Math.max(0.01, c.foodPS * Math.max(0.1, dinoFoodMult));
  const kibbleCnt = Math.max(1, Math.ceil(aff / (400 * eff)));
  const primeCnt = Math.max(1, Math.ceil(aff / (187.5 * eff)));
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

/**
 * Multipliers that grow `c` up in `raiseMin` minutes with exactly `imprints` cuddles
 * (the interval leaves half a cuddle of slack before it matures).
 */
export function solveRaise(c: CreatureSpec, raiseMin: number, imprints: number) {
  const matureMult = roundRate(c.matureMin / Math.max(1, raiseMin));
  const matureM = c.matureMin / matureMult;
  const cuddleInt = +Math.max(0.001, matureM / ((Math.max(1, imprints) + 0.5) * 480)).toFixed(4);
  return { matureMult, cuddleInt };
}
