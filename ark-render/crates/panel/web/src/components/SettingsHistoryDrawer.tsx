// History & one-tap undo drawer for server settings changes (times in Detroit 12-hour format).
import { useEffect, useState } from "react";
import { ArrowRight, RotateCcw, X } from "lucide-react";
import type { SettingsHistoryEntry } from "../lib/types";
import { api, post } from "../lib/api";
import { friendlyLabel } from "../lib/arkData";
import { track } from "../lib/notify";
import { Button } from "./ui";

function fmtDetroitTime(unixSecs: number): string {
  try {
    return new Intl.DateTimeFormat("en-US", {
      timeZone: "America/Detroit",
      month: "short",
      day: "numeric",
      hour: "numeric",
      minute: "2-digit",
      hour12: true,
    }).format(new Date(unixSecs * 1000));
  } catch {
    return new Date(unixSecs * 1000).toLocaleString();
  }
}

export function SettingsHistoryDrawer({
  open,
  owner,
  onClose,
  onUndone,
}: {
  open: boolean;
  owner: boolean;
  onClose: () => void;
  onUndone: () => Promise<void>;
}) {
  const [entries, setEntries] = useState<SettingsHistoryEntry[]>([]);
  const [loading, setLoading] = useState(false);

  const refresh = async () => {
    setLoading(true);
    try {
      const r = await api<{ entries: SettingsHistoryEntry[] }>("/api/settings/history?limit=30");
      setEntries(r.entries || []);
    } catch {
      setEntries([]);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (open) void refresh();
  }, [open]);

  if (!open) return null;

  const undo = (entry: SettingsHistoryEntry) =>
    track(
      "Reverting settings live…",
      async () => {
        await post("/api/settings/undo", { id: entry.id });
        await onUndone();
        await refresh();
        return true;
      },
      { title: "Settings reverted live", description: `Undid ${entry.changes.length} change(s) from ${entry.who}.` },
    );

  return (
    <div className="fixed inset-0 z-50 flex justify-end bg-black/60" onClick={onClose}>
      <div
        className="flex h-full w-full max-w-md flex-col border-l border-line bg-surface shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-line px-4 py-3">
          <div>
            <h2 className="text-sm font-semibold text-fg">Settings history & undo</h2>
            <p className="text-xs text-muted">Every live change with one-tap revert (Detroit time)</p>
          </div>
          <button type="button" onClick={onClose} aria-label="Close history" className="rounded p-1 text-muted hover:bg-hover hover:text-fg">
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-2.5 overflow-y-auto p-4">
          {loading && <div className="py-8 text-center text-xs text-muted">Loading history…</div>}
          {!loading && entries.length === 0 && (
            <div className="rounded-lg border border-line bg-surface-2 p-4 text-center text-xs text-muted">
              No settings changes recorded yet.
            </div>
          )}
          {entries.map((e) => (
            <div key={e.id} className="rounded-lg border border-line bg-surface-2 p-3 text-xs">
              <div className="flex items-center justify-between gap-2">
                <div>
                  <span className="font-semibold text-fg">{e.who}</span>{" "}
                  <span className="text-muted">· {fmtDetroitTime(e.ts)}</span>
                </div>
                {e.undone_at ? (
                  <span className="text-[11px] text-subtle">Undone by {e.undone_by || "owner"}</span>
                ) : (
                  owner && (
                    <Button variant="ghost" size="sm" onClick={() => void undo(e)}>
                      <RotateCcw className="h-3.5 w-3.5" />
                      Undo
                    </Button>
                  )
                )}
              </div>
              <div className="mt-2 space-y-1">
                {e.changes.map((c, idx) => (
                  <div key={`${c.key}-${idx}`} className="flex items-center justify-between gap-2 text-[11px]">
                    <span className="truncate text-fg-2">
                      {friendlyLabel(c.name)}
                      {c.scope !== "cluster" && <span className="text-subtle"> ({c.scope})</span>}
                    </span>
                    <span className="flex shrink-0 items-center gap-1 font-mono">
                      <span className="text-subtle">{c.from || "default"}</span>
                      <ArrowRight className="h-3 w-3 text-subtle" />
                      <span className="text-fg">{c.to || "default"}</span>
                    </span>
                  </div>
                ))}
              </div>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
