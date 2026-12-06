import { useEffect, useMemo, useRef, useState } from "react";
import { Search, Terminal, SlidersHorizontal, Server, Sparkles } from "lucide-react";
import type { CatalogItem, MapStatus } from "../lib/types";
import { PRESETS, friendlyLabel } from "../lib/arkData";

interface Props {
  open: boolean;
  onClose: () => void;
  maps: MapStatus[];
  catalog: CatalogItem[];
  onJumpMap: (map: string) => void;
  onJumpSetting: (name: string) => void;
  onApplyPreset: (presetId: string) => void;
  onQuickCmd: (cmd: string) => void;
}

export function CommandPalette({
  open,
  onClose,
  maps,
  catalog,
  onJumpMap,
  onJumpSetting,
  onApplyPreset,
  onQuickCmd,
}: Props) {
  const [q, setQ] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (open) {
      setQ("");
      setTimeout(() => inputRef.current?.focus(), 10);
    }
  }, [open]);

  const items = useMemo(() => {
    const s = q.trim().toLowerCase();
    const out: Array<{
      id: string;
      kind: "action" | "map" | "preset" | "setting";
      label: string;
      sub: string;
      run: () => void;
    }> = [];

    const actions = [
      { label: "Wipe wild dinos", sub: "Every running map", cmd: "DestroyWildDinos" },
      { label: "Save every world", sub: "Every running map", cmd: "SaveWorld" },
      { label: "List players", sub: "Every running map", cmd: "ListPlayers" },
    ];
    for (const a of actions) {
      if (!s || a.label.toLowerCase().includes(s)) {
        out.push({ id: "act-" + a.cmd, kind: "action", label: a.label, sub: a.sub, run: () => onQuickCmd(a.cmd) });
      }
    }
    for (const m of maps) {
      if (!s || m.title.toLowerCase().includes(s) || m.map.toLowerCase().includes(s)) {
        out.push({
          id: "map-" + m.map,
          kind: "map",
          label: m.title,
          sub: `${m.state} · ${m.players.length} playing · ${m.address}`,
          run: () => onJumpMap(m.map),
        });
      }
    }
    for (const p of PRESETS) {
      if (!s || p.name.toLowerCase().includes(s) || p.tag.toLowerCase().includes(s)) {
        out.push({
          id: "pre-" + p.id,
          kind: "preset",
          label: `Preset: ${p.name}`,
          sub: p.tag,
          run: () => onApplyPreset(p.id),
        });
      }
    }
    if (s.length >= 2) {
      for (const c of catalog) {
        const lbl = friendlyLabel(c.name);
        if (lbl.toLowerCase().includes(s) || c.name.toLowerCase().includes(s)) {
          out.push({
            id: "set-" + c.file + c.name,
            kind: "setting",
            label: lbl,
            sub: c.apply_mode === "restart" ? "Needs restart" : "Setting",
            run: () => onJumpSetting(c.name),
          });
          if (out.length >= 26) break;
        }
      }
    }
    return out.slice(0, 20);
  }, [q, maps, catalog, onJumpMap, onJumpSetting, onApplyPreset, onQuickCmd]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 bg-black/60 backdrop-blur-[2px] flex items-start justify-center pt-[12vh] px-3"
      onClick={onClose}
    >
      <div
        className="w-full max-w-xl bg-surface border border-line-strong rounded-xl overflow-hidden shadow-2xl shadow-black/60"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center gap-2.5 px-4 py-3 border-b border-line">
          <Search className="w-4 h-4 text-subtle shrink-0" />
          <input
            ref={inputRef}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") onClose();
              if (e.key === "Enter" && items[0]) {
                items[0].run();
                onClose();
              }
            }}
            placeholder={`Search maps, presets, commands and ${catalog.length} settings`}
            className="w-full bg-transparent text-sm text-fg placeholder:text-subtle focus:outline-none"
          />
          <kbd className="text-[11px] font-mono text-subtle border border-line-strong rounded px-1.5 py-0.5">
            ESC
          </kbd>
        </div>
        <div className="max-h-80 overflow-y-auto p-1">
          {items.length === 0 ? (
            <div className="px-4 py-6 text-center text-sm text-muted">No match</div>
          ) : (
            items.map((it) => (
              <button
                key={it.id}
                type="button"
                onClick={() => {
                  it.run();
                  onClose();
                }}
                className="w-full rounded-md px-3 py-2 flex items-center justify-between gap-3 text-left hover:bg-hover transition-colors"
              >
                <div className="flex items-center gap-2.5 min-w-0">
                  {it.kind === "action" && <Terminal className="w-3.5 h-3.5 text-subtle shrink-0" />}
                  {it.kind === "map" && <Server className="w-3.5 h-3.5 text-subtle shrink-0" />}
                  {it.kind === "preset" && <Sparkles className="w-3.5 h-3.5 text-subtle shrink-0" />}
                  {it.kind === "setting" && <SlidersHorizontal className="w-3.5 h-3.5 text-subtle shrink-0" />}
                  <span className="text-sm text-fg truncate">{it.label}</span>
                </div>
                <span className="text-xs text-subtle shrink-0 truncate max-w-[45%]">{it.sub}</span>
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
