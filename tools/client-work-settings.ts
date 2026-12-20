import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const user = "[/Script/ShooterGame.ShooterGameUserSettings]";
const scale = "[ScalabilityGroups]";
const graphics = new Set(
  (
    "ResolutionSizeX ResolutionSizeY LastUserConfirmedResolutionSizeX LastUserConfirmedResolutionSizeY " +
    "FullscreenMode LastConfirmedFullscreenMode bUseDesktopResolutionForFullscreen bUseVSync " +
    "TrueSkyQuality FOVMultiplier GroundClutterDensity bFilmGrain bMotionBlur bUseDistanceFieldAmbientOcclusion " +
    "bUseSSAO GraphicsQuality ClientNetQuality bDistanceFieldShadowing LODScalar HighQualityMaterials " +
    "HighQualitySurfaces bLowQualityVFX bUseSimpleDistanceMovement bHighQualityAnisotropicFiltering " +
    "bUseLowQualityLevelStreaming bHighQualityLODs bExtraLevelStreamingDistance bDisableBloom bLowQualityAnimations " +
    "bUseDFAO bUseLightShafts bDisableLightShafts bUseDynamicTessellation bUseColorGrading bCameraViewBob " +
    "bUseSubSurfaceScattering bUseSimpleSky bUseHighQualityVFX bUseGroundClutter"
  ).split(" "),
);
export const coreGroups = [
  "ResolutionQuality",
  "ViewDistanceQuality",
  "AntiAliasingQuality",
  "ShadowQuality",
  "PostProcessQuality",
  "TextureQuality",
  "EffectsQuality",
].map((s) => "sg." + s);

export type Preset = Record<string, string>;

// No credentials, identity, server rules, input bindings or personal audio levels travel to the rig.
export function playerPreset(text: string): Preset {
  let section = "";
  const selected: Preset = {};
  for (const raw of text.replace(/^\uFEFF/, "").split(/\r?\n/)) {
    const line = raw.trim();
    if (line.startsWith("[")) section = line;
    const pair = /^([^=]+)=(.*)$/.exec(line);
    if (!pair) continue;
    const key = pair[1].trim(),
      value = pair[2].trim();
    if (!(section === user && graphics.has(key)) && !(section === scale && /^sg\.\w+$/.test(key))) continue;
    if (Object.hasOwn(selected, key) || !/^(true|false|-?\d+(\.\d+)?)$/i.test(value)) throw Error("Invalid setting " + key);
    selected[key] = value;
  }
  for (const key of ["ResolutionSizeX", "ResolutionSizeY", "FullscreenMode", ...coreGroups]) {
    if (!Object.hasOwn(selected, key) || !Number.isFinite(Number(selected[key]))) throw Error("Missing or invalid " + key);
  }
  if (!(
    Number(selected.ResolutionSizeX) > 0 &&
    Number(selected.ResolutionSizeY) > 0 &&
    Number(selected["sg.ResolutionQuality"]) > 0
  ))
    throw Error("Invalid player resolution");
  return selected;
}

export function applyPreset(text: string, preset: Preset) {
  const lines = text.replace(/^\uFEFF/, "").split(/\r?\n/);
  for (const section of [user, scale]) {
    const start = lines.findIndex((l) => l.trim() === section);
    if (start < 0) throw Error("Missing rig section " + section);
    const entries = Object.entries(preset).filter(([key]) => key.startsWith("sg.") === (section === scale));
    if (section === user) entries.push(["FrameRateLimit", "60.000000"]);
    const replace = new Set(entries.map(([k]) => k.toLowerCase()));
    for (let i = start + 1; i < lines.length && !lines[i].trim().startsWith("[");) {
      if (replace.has(lines[i].split("=", 1)[0].trim().toLowerCase())) lines.splice(i, 1);
      else i++;
    }
    lines.splice(start + 1, 0, ...entries.map(([k, v]) => k + "=" + v));
  }
  return lines.join("\r\n");
}

export function settingsFile(dir: string) {
  return join(dir, "ShooterGame", "Saved", "Config", "WindowsNoEditor", "GameUserSettings.ini");
}

// Caller holds the slot lease and has verified that the game is down. Keep the original
// outside the game's writes even if the rig file was a hardlink.
export function stagePreset(file: string, preset: Preset) {
  const backup = file + ".before-client-work";
  if (existsSync(backup)) throw Error("Unrestored rig settings at " + backup);
  const staged = applyPreset(readFileSync(file, "utf8"), preset);
  renameSync(file, backup);
  const restore = () => renameSync(backup, file);
  try {
    writeFileSync(file, staged, { flag: "wx" });
  } catch (e) {
    restore();
    throw e;
  }
  return restore;
}

export function liveDifferences(preset: Preset, settings: Record<string, string>, quality: Record<string, number>) {
  const failures: string[] = [];
  const norm = (v: string) => (/^(true|false)$/i.test(v) ? Number(v.toLowerCase() === "true") : Number(v));
  for (const k of [...new Set(["ResolutionSizeX", "ResolutionSizeY", "FullscreenMode", ...Object.keys(settings)])]) {
    if (Object.hasOwn(preset, k) && !(Math.abs(norm(preset[k]) - norm(settings[k])) < 0.0001)) failures.push(k);
  }
  for (const k of coreGroups) if (quality[k] !== Number(preset[k])) failures.push(k);
  if (quality["r.ScreenPercentage"] !== Number(preset["sg.ResolutionQuality"])) failures.push("r.ScreenPercentage");
  return failures;
}
