import { useState } from "react";

const DOSSIER_SLUGS = new Set(["rex", "giga", "theri", "argy", "anky", "raptor", "dodo", "quetzal", "wyvern"]);

export function ArkIcon({ slug, size = "md", className = "" }: { slug: string; size?: "sm" | "md" | "lg"; className?: string }) {
  const [failed, setFailed] = useState(false);
  if (failed) return null;
  const dim = size === "sm" ? "w-5 h-5 p-0.5 rounded" : size === "lg" ? "w-9 h-9 p-1 rounded-md" : "w-7 h-7 p-0.5 rounded-md";
  return (
    <img
      src={`/icons/${slug}.png`}
      alt={slug.replace(/_/g, " ")}
      loading="lazy"
      onError={() => setFailed(true)}
      className={`object-contain shrink-0 inline-block ${dim} ${DOSSIER_SLUGS.has(slug) ? "ico-dossier" : "ico-item"} ${className}`}
    />
  );
}

export function MapThumb({ map, title, dim = false }: { map: string; title: string; dim?: boolean }) {
  const [failed, setFailed] = useState(false);
  return (
    <div className={`relative h-10 w-[72px] shrink-0 overflow-hidden rounded border border-line bg-surface-2 ${dim ? "opacity-50 grayscale" : ""}`}>
      {!failed ? (
        <img src={`/maps-art/${map}.jpg`} alt={title} loading="lazy" onError={() => setFailed(true)} className="h-full w-full object-cover" />
      ) : (
        <div className="flex h-full w-full items-center justify-center px-1 text-center text-[10px] text-subtle">{title.slice(0, 6)}</div>
      )}
    </div>
  );
}
