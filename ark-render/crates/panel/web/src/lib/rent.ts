import list from "./games.json";

export interface Game {
  id: string;
  name: string;
  art: string;
  /** Where its picture is cropped on a narrow screen. */
  focus?: string;
  colour: string;
  /** Someone is playing it here now. Everything else has never been run on our host. */
  running?: boolean;
  about: string;
  extra?: string;
}

export const GAMES: Game[] = list;
export const gameById = (id: string) => GAMES.find((g) => g.id === id);

export interface Ask {
  id: string;
  game: string;
  server_name: string;
  players: string;
  note: string;
  from: string;
  email: string;
  at: number;
}

export interface Rent {
  name: string;
  email: string;
  visitor: boolean;
  mine: Ask[];
  all: Ask[] | null;
}
