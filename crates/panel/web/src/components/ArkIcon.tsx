import { useState } from "react";

const DOSSIER_SLUGS = new Set([
  "rex",
  "giga",
  "theri",
  "argy",
  "anky",
  "raptor",
  "dodo",
  "quetzal",
  "wyvern",
]);

export function ArkIcon({
  slug,
  size = "md",
  className = "",
}: {
  slug: string;
  size?: "sm" | "md" | "lg";
  className?: string;
}) {
  const [failed, setFailed] = useState(false);
  if (failed) return null;
  const isDossier = DOSSIER_SLUGS.has(slug);
  const dim =
    size === "sm"
      ? "w-5 h-5 p-0.5 rounded"
      : size === "lg"
        ? "w-9 h-9 p-1 rounded-md"
        : "w-7 h-7 p-0.5 rounded-md";
  return (
    <img
      src={`/icons/${slug}.png`}
      alt={slug.replace(/_/g, " ")}
      loading="lazy"
      onError={() => setFailed(true)}
      className={`object-contain shrink-0 inline-block ${dim} ${
        isDossier ? "ico-dossier" : "ico-item"
      } ${className}`}
    />
  );
}

export function MapThumb({
  map,
  title,
  online,
}: {
  map: string;
  title: string;
  online: boolean;
}) {
  const [failed, setFailed] = useState(false);
  return (
    <div
      className={`relative w-20 h-11 rounded-md overflow-hidden shrink-0 border ${
        online ? "border-emerald-500/50" : "border-[#232d39]"
      } bg-[#121821]`}
    >
      {!failed ? (
        <img
          src={`/maps-art/${map}.jpg`}
          alt={title}
          loading="lazy"
          onError={() => setFailed(true)}
          className="w-full h-full object-cover"
        />
      ) : (
        <div className="w-full h-full flex items-center justify-center text-[10px] font-mono text-[#6b7b8e] px-1 text-center">
          {title.slice(0, 6)}
        </div>
      )}
    </div>
  );
}
