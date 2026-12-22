/** Each map's picture and the colour taken from it. A custom map has neither. */
const COLOUR: Record<string, string> = {
  TheIsland: "#a9cf6a",
  Ragnarok: "#eeae45",
  Aberration_P: "#c49cf2",
  Extinction: "#e3d3a8",
  Genesis: "#63cfc9",
  Gen2: "#f2956c",
};

export const mapArt = (map: string) => (map in COLOUR ? `/art/${map}.jpg` : undefined);
export const mapThumbArt = (map: string) => (map in COLOUR ? `/art/${map}-s.jpg` : undefined);
export const mapColour = (map: string) => COLOUR[map] ?? "#eeae45";
