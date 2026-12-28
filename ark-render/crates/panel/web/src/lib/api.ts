export class AuthRequiredError extends Error {
  constructor() {
    super("Sign in required");
  }
}

export async function api<T = unknown>(path: string, opts: RequestInit = {}): Promise<T> {
  const res = await fetch(path, {
    ...opts,
    headers: {
      "Content-Type": "application/json",
      "X-Ark-Panel": "1",
      ...(opts.headers || {}),
    },
  });
  const body = await res.json().catch(() => ({}));
  if (res.status === 401) throw new AuthRequiredError();
  if (!res.ok) throw new Error(body.error || res.statusText || "Request failed");
  return body as T;
}

export const post = <T = unknown>(path: string, body?: unknown) =>
  api<T>(path, { method: "POST", body: JSON.stringify(body ?? {}) });

export const put = <T = unknown>(path: string, body?: unknown) =>
  api<T>(path, { method: "PUT", body: JSON.stringify(body ?? {}) });

export const del = <T = unknown>(path: string) => api<T>(path, { method: "DELETE" });

/** Rejects when a running map does not hold what was saved, so reload the settings either way (`.finally`). */
export const putSettings = <T = unknown>(body: unknown) =>
  api<T>("/api/settings", { method: "PUT", body: JSON.stringify(body) });

export function durSec(s: number): string {
  const x = Math.max(0, Math.floor(s));
  const d = Math.floor(x / 86400);
  const h = Math.floor((x % 86400) / 3600);
  const m = Math.floor((x % 3600) / 60);
  if (d) return `${d}d ${h}h`;
  if (h) return `${h}h ${m}m`;
  if (m) return `${m}m`;
  return `${x}s`;
}

export function durMin(min: number): string {
  if (!Number.isFinite(min) || min <= 0) return "< 1m";
  if (min < 1) return `${Math.max(1, Math.round(min * 60))}s`;
  const total = Math.round(min);
  if (total < 60) return `${total}m`;
  const h = Math.floor(total / 60);
  const m = total % 60;
  if (h < 48) return m ? `${h}h ${m}m` : `${h}h`;
  const d = Math.floor(h / 24);
  const remH = h % 24;
  return remH ? `${d}d ${remH}h` : `${d}d`;
}

export function formatGb(mb: number): string {
  return `${(mb / 1024).toFixed(1)} GB`;
}

export function extractWorkshopId(s: string): string {
  return (String(s).match(/(\d{6,20})/) || [])[1] || "";
}
