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
export type SectionId = "harvest" | "taming" | "breeding" | "dinos" | "stats" | "world";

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
    names: [
      "PerLevelStatsMultiplier_Player[7]",
      "PerLevelStatsMultiplier_Player[0]",
      "PerLevelStatsMultiplier_Player[1]",
      "PerLevelStatsMultiplier_Player[3]",
      "PerLevelStatsMultiplier_Player[4]",
      "PerLevelStatsMultiplier_Player[5]",
      "PerLevelStatsMultiplier_Player[8]",
      "PerLevelStatsMultiplier_Player[9]",
      "PerLevelStatsMultiplier_Player[10]",
      "PerLevelStatsMultiplier_Player[11]",
      "PerLevelStatsMultiplier_DinoTamed[7]",
      "PerLevelStatsMultiplier_DinoTamed[1]",
      "PlayerDamageMultiplier",
      "PlayerResistanceMultiplier",
      "bAllowUnlimitedRespecs",
    ],
  },
  {
    id: "world",
    label: "World & rules",
    names: [
      "serverPVE",
      "AlwaysAllowStructurePickup",
      "AllowCaveBuildingPvE",
      "bDisableStructurePlacementCollision",
      "DayCycleSpeedScale",
      "DayTimeSpeedScale",
      "NightTimeSpeedScale",
      "GlobalSpoilingTimeMultiplier",
      "DisableStructureDecayPvE",
      "DisableDinoDecayPvE",
      "ShowFloatingDamageText",
      "ShowMapPlayerLocation",
      "ServerCrosshair",
      "CrossARKAllowForeignDinoDownloads",
      "bUseSingleplayerSettings",
    ],
  },
];

export const SECTION_IDS: SectionId[] = SECTIONS.map((s) => s.id);
const SECTION_OF = new Map(SECTIONS.flatMap((s) => s.names.map((n) => [n.toLowerCase(), s.id] as const)));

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
    ["Weight/lv", "PerLevelStatsMultiplier_Player[7]"],
    ["Dino wt/lv", "PerLevelStatsMultiplier_DinoTamed[7]"],
    ["Player dmg", "PlayerDamageMultiplier"],
    ["Respecs", "bAllowUnlimitedRespecs"],
  ],
  world: [
    ["PvE", "serverPVE"],
    ["Spoil", "GlobalSpoilingTimeMultiplier"],
    ["Day", "DayTimeSpeedScale"],
    ["Night", "NightTimeSpeedScale"],
    ["Pickup", "AlwaysAllowStructurePickup"],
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

export const FRIENDLY_NAMES: Record<string, string> = {
  "PerLevelStatsMultiplier_Player[0]": "Player Health / level",
  "PerLevelStatsMultiplier_Player[1]": "Player Stamina / level",
  "PerLevelStatsMultiplier_Player[3]": "Player Oxygen / level",
  "PerLevelStatsMultiplier_Player[4]": "Player Food / level",
  "PerLevelStatsMultiplier_Player[5]": "Player Water / level",
  "PerLevelStatsMultiplier_Player[7]": "Player Weight / level",
  "PerLevelStatsMultiplier_Player[8]": "Player Melee / level",
  "PerLevelStatsMultiplier_Player[9]": "Player Speed / level",
  "PerLevelStatsMultiplier_Player[10]": "Player Fortitude / level",
  "PerLevelStatsMultiplier_Player[11]": "Player Crafting Speed / level",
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
