import type { CSSProperties } from "react";

/** Hue and strength (oklch) of each project color, muted on purpose. */
const colors = [
  [165, 0.068],
  [62, 0.105],
  [335, 0.085],
  [250, 0.085],
  [200, 0.07],
  [25, 0.095],
  [295, 0.085],
  [95, 0.08],
] as const;
const key = "levity.projectColors";

function saved(): Record<string, number> {
  try {
    const value = JSON.parse(localStorage.getItem(key) || "{}");
    return value && typeof value === "object" ? value : {};
  } catch {
    return {};
  }
}

/**
 * The color of a project. A project keeps its color, and a new one gets the
 * color that the fewest others have, so open projects look different.
 */
export function projectColor(path: string): CSSProperties {
  const all = saved();
  let index = all[path];
  if (!Number.isInteger(index) || !colors[index]) {
    const used = colors.map(
      (_, i) => Object.values(all).filter((v) => v === i).length,
    );
    index = used.indexOf(Math.min(...used));
    localStorage.setItem(key, JSON.stringify({ ...all, [path]: index }));
  }
  const [hue, chroma] = colors[index];
  return { "--h": hue, "--c": chroma } as CSSProperties;
}
