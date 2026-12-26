// The pinned graphics profile every captured picture is made at, read by the client scorer's recorder
// (truth-pack/record.ts). Nothing here starts ARK.

/** Jon's settings (ask 96 screenshot): the one benchmark profile. Audio is off because the rig must stay silent. */
export const PROFILE: Record<string, string> = {
  ResolutionSizeX: "1920",
  ResolutionSizeY: "1080",
  LastUserConfirmedResolutionSizeX: "1920",
  LastUserConfirmedResolutionSizeY: "1080",
  FullscreenMode: "1",
  LastConfirmedFullscreenMode: "1",
  bUseDesktopResolutionForFullscreen: "False",
  bUseVSync: "False",
  FrameRateLimit: "0.000000",
  TrueSkyQuality: "1.000000",
  FOVMultiplier: "1.250000",
  GroundClutterDensity: "1.000000",
  LODScalar: "1.000000",
  GraphicsQuality: "4",
  ActiveLingeringWorldTiles: "7",
  ClientNetQuality: "3",
  bFilmGrain: "False",
  bMotionBlur: "True",
  bUseDistanceFieldAmbientOcclusion: "False",
  bUseSSAO: "True",
  bForceDisableSuperDetailMode: "True",
  bDistanceFieldShadowing: "True",
  HighQualityMaterials: "True",
  HighQualitySurfaces: "True",
  bLowQualityVFX: "False",
  bUseSimpleDistanceMovement: "False",
  bHighQualityAnisotropicFiltering: "True",
  bUseLowQualityLevelStreaming: "False",
  bHighQualityLODs: "True",
  bExtraLevelStreamingDistance: "True",
  bEnableColorGrading: "True",
  bDisableBloom: "False",
  bDisableLightShafts: "False",
  bLowQualityAnimations: "False",
  bAllowAnimationStaggering: "False",
  "sg.ResolutionQuality": "100",
  "sg.ViewDistanceQuality": "3",
  "sg.AntiAliasingQuality": "3",
  "sg.ShadowQuality": "3",
  "sg.PostProcessQuality": "3",
  "sg.TextureQuality": "3",
  "sg.EffectsQuality": "3",
  "sg.TrueSkyQuality": "3",
  "sg.GroundClutterQuality": "3",
  "sg.IBLQuality": "1",
  "sg.HeightFieldShadowQuality": "3",
  "sg.GroundClutterRadius": "20000",
  MasterAudioVolume: "0.000000",
};

/** Ends a run whose picture isn't the profile's size: with the monitor asleep the game once drew at 1024x768 for hours. */
export function checkSize(png: Uint8Array): void {
  const at = (i: number) => new DataView(png.buffer, png.byteOffset).getUint32(i);
  const got = `${at(16)}x${at(20)}`;
  const want = `${PROFILE.ResolutionSizeX}x${PROFILE.ResolutionSizeY}`;
  if (got !== want) throw new Error(`the game draws at ${got}, not the profile's ${want}: these numbers would not count`);
}
