import type { Me } from "./types";

/** What the signed-in person may do on one server. The server enforces the same; this hides what would be refused. */
export const canManage = (me: Me, id: string) => me.own || (me.grants ?? []).some((g) => (!g.server || g.server === id) && g.role !== "Helper");
export const isOwner = (me: Me, id: string) => me.own || (me.grants ?? []).some((g) => (!g.server || g.server === id) && g.role === "Owner");
