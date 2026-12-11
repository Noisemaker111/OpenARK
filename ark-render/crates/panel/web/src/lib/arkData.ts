// ARK settings knowledge for the panel: presets, the Rates & Rules pages and their groups, plain-English names and search, and the in-game math.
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

/**
 * What presets and templates apply and save by. A saved template's note stores these ids, so they never change;
 * the pages below decide which settings each one holds.
 */
export type SectionId = "harvest" | "taming" | "breeding" | "dinos" | "stats" | "building" | "world";
export const SECTION_IDS: SectionId[] = ["harvest", "taming", "breeding", "dinos", "stats", "building", "world"];

export interface SettingGroup {
  id: string;
  section: SectionId;
  title: string;
  note?: string;
  /** Rarely tuned, so it starts folded. */
  folded?: boolean;
  names: readonly string[];
}

export type PageId = "rates" | "breeding" | "stats" | "dinos" | "building" | "world";

export interface SettingsPage {
  id: PageId;
  label: string;
  /** Short enough that every page fits across a phone. */
  short: string;
  sections: readonly SectionId[];
  groups: ReadonlyArray<SettingGroup>;
}

/** The six placement rules the Build anywhere switch flips together. */
export const BUILD_ANYWHERE_KEYS = [
  "bDisableStructurePlacementCollision",
  "bIgnoreStructuresPreventionVolumes",
  "PvEAllowStructuresAtSupplyDrops",
  "AllowCaveBuildingPvE",
  "AllowCrateSpawnsOnTopOfStructures",
  "OverrideStructurePlatformPrevention",
] as const;

/**
 * Rows of the stat grid, by their index in every per-stat ini array. `perPoint` is what one survivor point gives at 1×
 * (ark.wiki.gg/wiki/Attributes). Dinos have no Crafting line, and their Water and Fortitude lines do nothing.
 * Torpidity [2] and Temperature [6] can't be levelled, so they are only under All settings.
 */
export const STAT_ROWS: ReadonlyArray<{ index: number; label: string; dino: boolean; perPoint: readonly [amount: number, unit: string] }> = [
  { index: 0, label: "Health", dino: true, perPoint: [10, ""] },
  { index: 1, label: "Stamina", dino: true, perPoint: [10, ""] },
  { index: 3, label: "Oxygen", dino: true, perPoint: [20, ""] },
  { index: 4, label: "Food", dino: true, perPoint: [10, ""] },
  { index: 5, label: "Water", dino: false, perPoint: [10, ""] },
  { index: 7, label: "Weight", dino: true, perPoint: [10, ""] },
  { index: 8, label: "Melee", dino: true, perPoint: [5, "%"] },
  { index: 9, label: "Speed", dino: true, perPoint: [1.5, "%"] },
  { index: 10, label: "Fortitude", dino: false, perPoint: [2, ""] },
  { index: 11, label: "Crafting", dino: false, perPoint: [10, "%"] },
];

export type StatView = "level" | "tame";

/** Columns of the stat grid, three per view so the grid fits a phone. `count` is how many lines the ini array has. */
export const STAT_COLUMNS: ReadonlyArray<{ id: string; prefix: string; count: number; view: StatView; title: string; hint: string; dino: boolean }> = [
  { id: "player", prefix: "PerLevelStatsMultiplier_Player", count: 12, view: "level", title: "Player", hint: "per point", dino: false },
  { id: "tamed", prefix: "PerLevelStatsMultiplier_DinoTamed", count: 11, view: "level", title: "Tamed dino", hint: "points after taming", dino: true },
  { id: "wild", prefix: "PerLevelStatsMultiplier_DinoWild", count: 11, view: "level", title: "Wild dino", hint: "per wild level", dino: true },
  { id: "add", prefix: "PerLevelStatsMultiplier_DinoTamed_Add", count: 11, view: "tame", title: "Tame bonus", hint: "flat, on taming", dino: true },
  { id: "affinity", prefix: "PerLevelStatsMultiplier_DinoTamed_Affinity", count: 11, view: "tame", title: "Affinity", hint: "taming effectiveness", dino: true },
  { id: "base", prefix: "PlayerBaseStatMultipliers", count: 12, view: "tame", title: "Player base", hint: "starting stats", dino: false },
];

const STAT_KEYS: string[] = STAT_COLUMNS.flatMap((c) => Array.from({ length: c.count }, (_, i) => `${c.prefix}[${i}]`));

export const PAGES: ReadonlyArray<SettingsPage> = [
  {
    id: "rates",
    label: "Rates",
    short: "Rates",
    sections: ["harvest", "taming"],
    groups: [
      {
        id: "harvest",
        section: "harvest",
        title: "Harvesting",
        names: [
          "HarvestAmountMultiplier",
          "HarvestHealthMultiplier",
          "UseOptimizedHarvestingHealth",
          "ClampResourceHarvestDamage",
          "PlayerHarvestingDamageMultiplier",
          "DinoHarvestingDamageMultiplier",
          "ResourcesRespawnPeriodMultiplier",
          "CropGrowthSpeedMultiplier",
        ],
      },
      {
        id: "xp",
        section: "harvest",
        title: "XP",
        names: ["XPMultiplier", "KillXPMultiplier", "HarvestXPMultiplier", "CraftXPMultiplier", "GenericXPMultiplier", "SpecialXPMultiplier"],
      },
      {
        id: "taming",
        section: "taming",
        title: "Taming",
        names: [
          "TamingSpeedMultiplier",
          "PassiveTameIntervalMultiplier",
          "DinoCharacterFoodDrainMultiplier",
          "WildDinoCharacterFoodDrainMultiplier",
          "WildDinoTorporDrainMultiplier",
        ],
      },
      {
        id: "loot",
        section: "harvest",
        title: "Loot & stacks",
        names: ["SupplyCrateLootQualityMultiplier", "FishingLootQualityMultiplier", "ItemStackSizeMultiplier", "bDisableLootCrates", "RandomSupplyCratePoints"],
      },
      {
        id: "rates-overrides",
        section: "harvest",
        title: "Level caps & per-item overrides",
        folded: true,
        names: [
          "OverrideMaxExperiencePointsPlayer",
          "OverrideMaxExperiencePointsDino",
          "OverridePlayerLevelEngramPoints",
          "LevelExperienceRampOverrides",
          "HarvestResourceItemAmountClassMultipliers",
          "ConfigOverrideSupplyCrateItems",
          "CraftingSkillBonusMultiplier",
        ],
      },
    ],
  },
  {
    id: "breeding",
    label: "Breeding",
    short: "Breeding",
    sections: ["breeding"],
    groups: [
      {
        id: "babies",
        section: "breeding",
        title: "Hatching, growing & imprinting",
        names: [
          "EggHatchSpeedMultiplier",
          "BabyMatureSpeedMultiplier",
          "BabyCuddleIntervalMultiplier",
          "BabyImprintAmountMultiplier",
          "BabyCuddleGracePeriodMultiplier",
          "BabyCuddleLoseImprintQualitySpeedMultiplier",
          "BabyImprintingStatScaleMultiplier",
          "BabyFoodConsumptionSpeedMultiplier",
          "AllowAnyoneBabyImprintCuddle",
          "DisableImprintDinoBuff",
        ],
      },
      {
        id: "mating",
        section: "breeding",
        title: "Mating & eggs",
        names: [
          "MatingIntervalMultiplier",
          "MatingSpeedMultiplier",
          "LayEggIntervalMultiplier",
          "PreventMateBoost",
          "bDisableDinoBreeding",
          "PreventBreedingForClassNames",
        ],
      },
    ],
  },
  {
    id: "stats",
    label: "Player & dino stats",
    short: "Stats",
    sections: ["stats"],
    groups: [
      {
        id: "player-drain",
        section: "stats",
        title: "Player drain, regen & combat",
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
        id: "dino-drain",
        section: "stats",
        title: "Dino drain & regen",
        names: [
          "DinoCharacterFoodDrainMultiplier",
          "TamedDinoCharacterFoodDrainMultiplier",
          "DinoCharacterStaminaDrainMultiplier",
          "DinoCharacterHealthRecoveryMultiplier",
          "TamedDinoTorporDrainMultiplier",
        ],
      },
      {
        id: "flyers",
        section: "stats",
        title: "Flyers",
        names: ["bAllowFlyerSpeedLeveling", "AllowFlyingStaminaRecovery", "bForceCanRideFliers"],
      },
    ],
  },
  {
    id: "dinos",
    label: "Creatures & difficulty",
    short: "Dinos",
    sections: ["dinos"],
    groups: [
      {
        id: "difficulty",
        section: "dinos",
        title: "Wild levels & spawns",
        names: ["OverrideOfficialDifficulty", "DifficultyOffset", "DinoCountMultiplier", "ServerAutoForceRespawnWildDinosInterval"],
      },
      {
        id: "dino-combat",
        section: "dinos",
        title: "Damage & resistance",
        names: ["DinoDamageMultiplier", "DinoResistanceMultiplier", "TamedDinoDamageMultiplier", "TamedDinoResistanceMultiplier"],
      },
      {
        id: "tames",
        section: "dinos",
        title: "Tames",
        names: [
          "MaxTamedDinos",
          "MaxPersonalTamedDinos",
          "DestroyTamesOverLevelClamp",
          "AllowFlyerCarryPvE",
          "bDisableDinoRiding",
          "bDisableDinoTaming",
          "bAllowUnclaimDinos",
          "bUseDinoLevelUpAnimations",
          "PreventSpawnAnimations",
          "AllowRaidDinoFeeding",
          "RaidDinoCharacterFoodDrainMultiplier",
          "bPassiveDefensesDamageRiderlessDinos",
        ],
      },
      {
        id: "cryo",
        section: "dinos",
        title: "Cryopods",
        names: ["EnableCryoSicknessPVE", "EnableCryopodNerf", "CryopodNerfDuration", "CryopodNerfDamageMult", "CryopodNerfIncomingDamageMultPercent"],
      },
      {
        id: "dino-overrides",
        section: "dinos",
        title: "Spawn & species overrides",
        folded: true,
        names: [
          "DinoSpawnWeightMultipliers",
          "NPCReplacements",
          "ConfigAddNPCSpawnEntriesContainer",
          "ConfigOverrideNPCSpawnEntriesContainer",
          "ConfigSubtractNPCSpawnEntriesContainer",
          "DinoClassDamageMultipliers",
          "DinoClassResistanceMultipliers",
          "TamedDinoClassDamageMultipliers",
          "TamedDinoClassResistanceMultipliers",
          "PreventDinoTameClassNames",
          "FreezeReaperPregnancy",
          "NPCNetworkStasisRangeScalePlayerCountStart",
          "NPCNetworkStasisRangeScalePlayerCountEnd",
          "NPCNetworkStasisRangeScalePercentEnd",
        ],
      },
    ],
  },
  {
    id: "building",
    label: "Building",
    short: "Building",
    sections: ["building"],
    groups: [
      {
        id: "build-anywhere",
        section: "building",
        title: "Build anywhere",
        note: "One switch for the six rules below: clip into terrain, ignore no-build zones, and build at supply drops, in caves, under crate spawns and on platform saddles.",
        names: BUILD_ANYWHERE_KEYS,
      },
      {
        id: "pickup",
        section: "building",
        title: "Pickup",
        names: ["AlwaysAllowStructurePickup", "StructurePickupTimeAfterPlacement", "StructurePickupHoldDuration"],
      },
      {
        id: "platforms",
        section: "building",
        title: "Platform saddles & rafts",
        names: [
          "PerPlatformMaxStructuresMultiplier",
          "PlatformSaddleBuildAreaBoundsMultiplier",
          "MaxPlatformSaddleStructureLimit",
          "bAllowPlatformSaddleMultiFloors",
          "bFlyerPlatformAllowUnalignedDinoBasing",
          "MaxGateFrameOnSaddles",
          "PersonalTamedDinosSaddleStructureCost",
        ],
      },
      {
        id: "structure-decay",
        section: "building",
        title: "Structure decay",
        names: [
          "DisableStructureDecayPvE",
          "PvEStructureDecayPeriodMultiplier",
          "PvPStructureDecay",
          "AutoDestroyOldStructuresMultiplier",
          "OnlyAutoDestroyCoreStructures",
          "FastDecayUnsnappedCoreStructures",
          "OnlyDecayUnsnappedCoreStructures",
          "FastDecayInterval",
          "DestroyUnconnectedWaterPipes",
        ],
      },
      {
        id: "structure-damage",
        section: "building",
        title: "Damage & turrets",
        names: [
          "StructureDamageMultiplier",
          "StructureResistanceMultiplier",
          "PvPZoneStructureDamageMultiplier",
          "StructureDamageRepairCooldown",
          "DinoTurretDamageMultiplier",
          "bLimitTurretsInRange",
          "LimitTurretsNum",
          "LimitTurretsRange",
          "bHardLimitTurretsInRange",
          "AllowMultipleAttachedC4",
        ],
      },
      {
        id: "building-rules",
        section: "building",
        title: "Fuel, locks & other rules",
        names: [
          "FuelConsumptionIntervalMultiplier",
          "AllowIntegratedSPlusStructures",
          "ForceAllStructureLocking",
          "PreventStructurePainting",
          "PreventFloatingFoundationsInAir",
          "StructurePreventResourceRadiusMultiplier",
          "ResourceNoReplenishRadiusStructures",
        ],
      },
      {
        id: "structure-limits",
        section: "building",
        title: "Structure limits",
        folded: true,
        names: [
          "TheMaxStructuresInRange",
          "MaxStructuresInRange",
          "NewMaxStructuresInRange",
          "MaxStructuresInSmallRadius",
          "RadiusStructuresInSmallRadius",
          "MaxStructuresToProcess",
          "IgnoreLimitMaxStructuresInRangeTypeFlag",
          "ResourceNoReplenishRadiusPlayers",
          "AllowDeprecatedStructures",
          "EnableExtraStructurePreventionVolumes",
          "AllowCaveBuildingPvP",
          "bUseTameLimitForStructuresOnly",
          "TribeLogDestroyedEnemyStructures",
        ],
      },
    ],
  },
  {
    id: "world",
    label: "World & rules",
    short: "World",
    sections: ["world"],
    groups: [
      {
        id: "mode",
        section: "world",
        title: "Game mode",
        names: ["serverPVE", "ServerHardcore", "bPvEDisableFriendlyFire", "bDisableFriendlyFire", "bAutoUnlockAllEngrams", "bUseSingleplayerSettings"],
      },
      {
        id: "day",
        section: "world",
        title: "Day & night",
        names: ["DayCycleSpeedScale", "DayTimeSpeedScale", "NightTimeSpeedScale", "DisableWeatherFog", "BaseTemperatureMultiplier"],
      },
      {
        id: "spoil",
        section: "world",
        title: "Spoiling, corpses & decay",
        names: [
          "GlobalSpoilingTimeMultiplier",
          "ClampItemSpoilingTimes",
          "GlobalItemDecompositionTimeMultiplier",
          "GlobalCorpseDecompositionTimeMultiplier",
          "UseCorpseLifeSpanMultiplier",
          "bUseCorpseLocator",
          "DisableDinoDecayPvE",
          "PvEDinoDecayPeriodMultiplier",
          "PvPDinoDecay",
          "AutoDestroyDecayedDinos",
          "CropDecaySpeedMultiplier",
          "PoopIntervalMultiplier",
          "HairGrowthSpeedMultiplier",
          "NonPermanentDiseases",
          "PreventDiseases",
          "GlobalPoweredBatteryDurabilityDecreasePerSecond",
          "LimitNonPlayerDroppedItemsCount",
          "LimitNonPlayerDroppedItemsRange",
        ],
      },
      {
        id: "hud",
        section: "world",
        title: "HUD, map & voice",
        names: [
          "ShowMapPlayerLocation",
          "ServerCrosshair",
          "ShowFloatingDamageText",
          "AllowHitMarkers",
          "AllowThirdPersonPlayer",
          "ServerForceNoHUD",
          "DisablePvEGamma",
          "EnablePvPGamma",
          "globalVoiceChat",
          "ProximityChat",
          "AlwaysNotifyPlayerLeft",
          "DontAlwaysNotifyPlayerJoined",
        ],
      },
      {
        id: "travel",
        section: "world",
        title: "Cluster travel",
        names: [
          "CrossARKAllowForeignDinoDownloads",
          "noTributeDownloads",
          "PreventDownloadSurvivors",
          "PreventDownloadItems",
          "PreventDownloadDinos",
          "PreventUploadSurvivors",
          "PreventUploadItems",
          "PreventUploadDinos",
          "MaxTributeCharacters",
          "MaxTributeDinos",
          "MaxTributeItems",
          "TributeCharacterExpirationSeconds",
          "TributeDinoExpirationSeconds",
          "TributeItemExpirationSeconds",
          "MinimumDinoReuploadInterval",
          "PreventTransferForClassNames",
        ],
      },
      {
        id: "tribes",
        section: "world",
        title: "Tribes & PvP timers",
        folded: true,
        names: [
          "MaxNumberOfPlayersInTribe",
          "PreventTribeAlliances",
          "MaxAlliancesPerTribe",
          "MaxTribesPerAlliance",
          "MaxTribeLogs",
          "TribeNameChangeCooldown",
          "TribeSlotReuseCooldown",
          "TribeMergeAllowed",
          "TribeMergeCooldown",
          "PreventOutOfTribePinCodeUse",
          "bPvEAllowTribeWar",
          "bPvEAllowTribeWarCancel",
          "PreventOfflinePvP",
          "PreventOfflinePvPInterval",
          "PreventOfflinePvPConnectionInvincibleInterval",
          "bAutoPvETimer",
          "bAutoPvEUseSystemTime",
          "AutoPvEStartTimeSeconds",
          "AutoPvEStopTimeSeconds",
          "bIncreasePvPRespawnInterval",
          "IncreasePvPRespawnIntervalBaseAmount",
          "IncreasePvPRespawnIntervalCheckPeriod",
          "IncreasePvPRespawnIntervalMultiplier",
        ],
      },
      {
        id: "engrams",
        section: "world",
        title: "Engrams & crafting",
        folded: true,
        names: [
          "bOnlyAllowSpecifiedEngrams",
          "EngramEntryAutoUnlocks",
          "OverrideEngramEntries",
          "OverrideNamedEngramEntries",
          "ConfigOverrideItemCraftingCosts",
          "ConfigOverrideItemMaxQuantity",
          "bAllowCustomRecipes",
          "CustomRecipeEffectivenessMultiplier",
          "CustomRecipeSkillMultiplier",
          "ClampItemStats",
          "ExcludeItemIndices",
          "bHexStoreAllowOnlyEngramTradeOption",
        ],
      },
      {
        id: "events",
        section: "world",
        title: "Genesis, Extinction & map events",
        folded: true,
        names: [
          "AllowTekSuitPowersInGenesis",
          "bDisableGenesisMissions",
          "bGenesisUseStructuresPreventionVolumes",
          "bDisableHexagonStore",
          "MaxHexagonsPerCharacter",
          "BaseHexagonRewardMultiplier",
          "HexagonCostMultiplier",
          "AdjustableMutagenSpawnDelayMultiplier",
          "ExtinctionEventTimeInterval",
          "bDisableDefaultMapItemSets",
          "bDisableWorldBuffs",
          "bEnableWorldBuffScaling",
          "WorldBuffScalingEfficacy",
        ],
      },
      {
        id: "chat",
        section: "world",
        title: "Message of the day & chat",
        folded: true,
        names: [
          "Message",
          "Duration",
          "bFilterChat",
          "bFilterCharacterNames",
          "bFilterTribeNames",
          "BadWordListURL",
          "BadWordWhiteListURL",
          "LogChatMessages",
          "ChatLogFileSplitIntervalSeconds",
          "ChatLogFlushIntervalSeconds",
          "ChatLogMaxAgeInDays",
          "bShowCreativeMode",
        ],
      },
      {
        id: "server",
        section: "world",
        title: "Server admin",
        folded: true,
        names: [
          "AutoSavePeriodMinutes",
          "KickIdlePlayersPeriod",
          "EnableAFKKickPlayerCountPercent",
          "AllowSharedConnections",
          "AdminLogging",
          "AllowHideDamageSourceFromLogs",
          "RCONServerGameLogBuffer",
          "SpectatorPassword",
          "UseExclusiveList",
          "BanListURL",
          "AllowedCheatersURL",
          "UpdateAllowedCheatersInterval",
          "EnableMeshBitingProtection",
          "ServerEnableMeshChecking",
          "DontRestoreBackup",
          "ActiveTotalConversion",
          "CustomDynamicConfigUrl",
          "CustomLiveTuningUrl",
          "ListenServerTetherDistanceMultiplier",
        ],
      },
    ],
  },
];

/** Every setting a page shows, the stat grid's lines included. */
export const PAGE_NAMES = Object.fromEntries(
  PAGES.map((p) => [p.id, [...new Set([...(p.id === "stats" ? STAT_KEYS : []), ...p.groups.flatMap((g) => [...g.names])])]]),
) as Record<PageId, string[]>;

const SECTION_OF = new Map<string, SectionId>();
const PLACE_OF = new Map<string, string>();
for (const k of STAT_KEYS) SECTION_OF.set(k.toLowerCase(), "stats");
for (const p of PAGES) {
  for (const g of p.groups) {
    for (const n of g.names) {
      const key = n.toLowerCase();
      // A setting shown on two pages belongs to the first one.
      if (!SECTION_OF.has(key)) SECTION_OF.set(key, g.section);
      PLACE_OF.set(key, `${PLACE_OF.get(key) ?? ""} ${p.label} ${g.title}`.toLowerCase());
    }
  }
}

/** Section a setting belongs to, by its name or full key; anything not on a page is a world rule. */
export function sectionOf(keyOrName: string): SectionId {
  return SECTION_OF.get(keyOrName.slice(keyOrName.lastIndexOf("|") + 1).toLowerCase()) ?? "world";
}

/** Sections a page (or "all") stands for when applying a preset or saving a template. */
export function sectionsOfPage(page: PageId | "all"): SectionId[] {
  return page === "all" ? SECTION_IDS : [...(PAGES.find((p) => p.id === page)?.sections ?? [])];
}

export function sectionsLabel(ids: readonly SectionId[]): string {
  if (ids.length === 0) return "nothing";
  if (SECTION_IDS.every((s) => ids.includes(s))) return "everything";
  const pages = PAGES.filter((p) => p.sections.some((s) => ids.includes(s)));
  return pages.length <= 2 ? pages.map((p) => p.label).join(" + ") : `${pages.length} pages`;
}

// A template saved for only some sections says which in its note. Notes written before the pages were regrouped
// ("sections: …") came from shorter section lists, so only "sections@2: …" ones are trusted to hold every set
// value of their sections; applying an older one must not reset settings it never saw.
const TEMPLATE_NOTE = /^sections(@2)?: ([a-z,]+)$/;

export function templateNote(sections: readonly SectionId[]): string {
  return SECTION_IDS.every((s) => sections.includes(s)) ? "" : `sections@2: ${sections.join(",")}`;
}

export function templateScope(note: string): { covers: SectionId[]; exact: boolean } {
  const m = TEMPLATE_NOTE.exec(note);
  if (!m) return { covers: SECTION_IDS, exact: true };
  const ids = m[2].split(",");
  return { covers: SECTION_IDS.filter((id) => ids.includes(id)), exact: Boolean(m[1]) };
}

/** Two ini values that mean the same thing: "True"/"true", "1.0"/"1". */
export function sameSetting(a: string, b: string): boolean {
  if (a.toLowerCase() === b.toLowerCase()) return true;
  const x = Number(a);
  const y = Number(b);
  return a !== "" && b !== "" && Number.isFinite(x) && Number.isFinite(y) && Math.abs(x - y) < 1e-9;
}

/**
 * The few numbers each preset shows for what it would apply, so presets compare at a glance. "wild" is the wild level cap;
 * a name starting with "=" is a gameplay result from DERIVED.
 */
export const HEADLINES: Record<PageId | "all", ReadonlyArray<readonly [label: string, name: string]>> = {
  all: [
    ["XP", "XPMultiplier"],
    ["Berries", "=berries"],
    ["Anky metal", "=ankyMetal"],
    ["Rex tame", "=rexTame"],
    ["Rex raise", "=rexRaise"],
    ["Wild Lv", "wild"],
  ],
  rates: [
    ["XP", "XPMultiplier"],
    ["Berries", "=berries"],
    ["Stone/rock", "=stoneRock"],
    ["Anky metal", "=ankyMetal"],
    ["Pick metal", "=pickMetal"],
    ["Stacks", "ItemStackSizeMultiplier"],
    ["Rex tame", "=rexTame"],
    ["Argy tame", "=argyTame"],
    ["Giga tame", "=gigaTame"],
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
  // Rates, breeding & difficulty
  HarvestHealthMultiplier: "Resource Node Health",
  ResourcesRespawnPeriodMultiplier: "Resource Respawn Time",
  PlayerHarvestingDamageMultiplier: "Player Harvesting Damage",
  DinoHarvestingDamageMultiplier: "Dino Harvesting Damage",
  SupplyCrateLootQualityMultiplier: "Supply Crate Loot Quality",
  BabyCuddleIntervalMultiplier: "Imprint Cuddle Interval",
  BabyImprintAmountMultiplier: "Imprint Per Cuddle",
  BabyImprintingStatScaleMultiplier: "Imprint Stat Bonus",
  OverrideOfficialDifficulty: "Difficulty Override (level cap ÷ 30)",
  serverPVE: "PvE Server",
  bUseSingleplayerSettings: "Singleplayer Settings Boost",
  DayCycleSpeedScale: "Day Cycle Speed",
  DayTimeSpeedScale: "Daytime Speed",
  NightTimeSpeedScale: "Night Speed",
  Message: "Message of the Day",
  Duration: "Message of the Day Duration (seconds)",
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
  xpmultiplier: "xp experience exp level leveling",
  harvestamountmultiplier: "gather gathering farm farming yield resources",
  harvesthealthmultiplier: "node health hits gather gathering",
  resourcesrespawnperiodmultiplier: "resource respawn regrow trees rocks",
  tamingspeedmultiplier: "tame taming speed",
  supplycratelootqualitymultiplier: "drop beacon crate loot quality blueprint",
  fishinglootqualitymultiplier: "fishing rod loot quality",
  egghatchspeedmultiplier: "egg hatch incubate gestation baby",
  babymaturespeedmultiplier: "baby raise grow growth mature",
  babycuddleintervalmultiplier: "imprint cuddle care interval baby",
  babyimprintamountmultiplier: "imprint cuddle amount baby",
  matingintervalmultiplier: "mating mate breed cooldown",
  overrideofficialdifficulty: "wild level cap max level 150 difficulty",
  difficultyoffset: "wild level cap max level difficulty",
  dinocountmultiplier: "dino count spawn spawns population",
  maxtameddinos: "tame limit cap tribe",
  maxpersonaltameddinos: "tame limit cap personal",
  serverpve: "pve pvp mode",
  daycyclespeedscale: "day night time length cycle",
  daytimespeedscale: "day night time length daylight",
  nighttimespeedscale: "day night time length dark",
  disableweatherfog: "fog weather",
  showmapplayerlocation: "gps map marker position location",
  showfloatingdamagetext: "damage numbers popup",
  servercrosshair: "crosshair reticle aim",
  allowthirdpersonplayer: "third person 3rd camera",
  disabledinodecaypve: "dino decay claim unclaim timer",
  message: "motd welcome message of the day",
  duration: "motd welcome message of the day",
};

/** Multi-word plain-English search over the INI key, friendly label, topic, the page and group it sits in, and player aliases. */
export function matchesSettingQuery(item: Pick<CatalogItem, "name" | "topic">, rawQuery: string): boolean {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return true;
  const key = item.name.toLowerCase();
  const haystack = `${key} ${friendlyLabel(item.name).toLowerCase()} ${item.topic.toLowerCase()} ${PLACE_OF.get(key) ?? ""} ${SEARCH_ALIASES[key] ?? ""}`;
  if (haystack.includes(q)) return true;
  // "day & night" and "day night" are the same search.
  const tokens = q.split(/\s+/).filter((t) => /[a-z0-9]/.test(t));
  return tokens.length > 1 && tokens.every((t) => haystack.includes(t));
}

/** Best matches first: 0 when a word of the friendly name starts with the query, 1 when the name or INI key contains it, 2 for alias, group and topic matches. */
export function settingSearchRank(item: Pick<CatalogItem, "name">, rawQuery: string): number {
  const q = rawQuery.trim().toLowerCase();
  const label = friendlyLabel(item.name).toLowerCase();
  if (label.startsWith(q) || label.includes(` ${q}`)) return 0;
  const named = `${label} ${item.name.toLowerCase()}`;
  const tokens = q.split(/\s+/).filter((t) => /[a-z0-9]/.test(t));
  return named.includes(q) || (tokens.length > 1 && tokens.every((t) => named.includes(t))) ? 1 : 2;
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
    // The × or % beside the value already says it is a multiplier.
    .replace(/(.) Multiplier$/, "$1")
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
