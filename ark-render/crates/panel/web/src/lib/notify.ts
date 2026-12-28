import { toast } from "sonner";

/** Every status the panel shows goes through the one toast stack (bottom right). */
export const notify = {
  ok: (title: string, description?: string) => toast.success(title, { description }),
  err: (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)),
};

export interface Done {
  title: string;
  description?: string;
  action?: { label: string; onClick: () => void };
  warn?: boolean;
}

/**
 * Shows `loading` while `fn` runs, then turns the same toast into the result or the error.
 * Resolves to undefined on error, so callers that need to know return a value from `fn`.
 */
export async function track<T>(
  loading: string,
  fn: () => Promise<T>,
  done: string | Done | ((r: T) => Done),
): Promise<T | undefined> {
  const id = toast.loading(loading);
  try {
    const r = await fn();
    const d: Done = typeof done === "string" ? { title: done } : typeof done === "function" ? done(r) : done;
    const show = d.warn ? toast.warning : toast.success;
    show(d.title, {
      id,
      description: d.description,
      action: d.action,
      duration: d.action ? 9000 : 4000,
    });
    return r;
  } catch (e) {
    const why = e instanceof Error ? e.message : String(e);
    toast.error(why, { id, duration: Math.max(7000, why.length * 90) });
    return undefined;
  }
}
