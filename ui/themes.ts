export type ThemeId =
  | "levity"
  | "paper"
  | "graphite"
  | "aurora"
  | "tokyo"
  | "emerald"
  | "ember"
  | "porcelain";

export type ThemeMeta = {
  id: ThemeId;
  name: string;
  tagline: string;
  mode: "dark" | "light";
  swatches: [string, string, string];
};

export const THEMES: ThemeMeta[] = [
  {
    id: "levity",
    name: "Levity Dark",
    tagline: "Takes on the color of the project",
    mode: "dark",
    swatches: ["#17191a", "#8fc7b0", "#e8a56c"],
  },
  {
    id: "paper",
    name: "Levity Light",
    tagline: "Warm paper, with the color of the project",
    mode: "light",
    swatches: ["#fbf7ef", "#3b7159", "#84527a"],
  },
  {
    id: "graphite",
    name: "Graphite",
    tagline: "Cool charcoal and soft lavender",
    mode: "dark",
    swatches: ["#111219", "#b9a6f9", "#a5a6b7"],
  },
  {
    id: "aurora",
    name: "Obsidian Aurora",
    tagline: "Midnight sapphire, electric indigo & sky cyan",
    mode: "dark",
    swatches: ["#090c14", "#818cf8", "#38bdf8"],
  },
  {
    id: "tokyo",
    name: "Tokyo Dusk",
    tagline: "Velvet plum, neon rose & electric violet",
    mode: "dark",
    swatches: ["#0e0b16", "#f472b6", "#a78bfa"],
  },
  {
    id: "emerald",
    name: "Emerald Noir",
    tagline: "Deep obsidian pine, luminous jade & teal",
    mode: "dark",
    swatches: ["#070f0e", "#34d399", "#2dd4bf"],
  },
  {
    id: "ember",
    name: "Warm Ember",
    tagline: "Roasted charcoal, glowing copper & amber",
    mode: "dark",
    swatches: ["#110d0b", "#fb923c", "#f59e0b"],
  },
  {
    id: "porcelain",
    name: "Porcelain Light",
    tagline: "Crisp architectural white, royal indigo & sky",
    mode: "light",
    swatches: ["#f6f7fb", "#4f46e5", "#0284c7"],
  },
];

// A new key moves existing installs onto the new default once; any theme can
// still be picked.
const STORAGE_KEY = "levity.theme.v3";

export function loadTheme(): ThemeId {
  try {
    const raw = localStorage.getItem(STORAGE_KEY) as ThemeId | null;
    if (raw && THEMES.some((t) => t.id === raw)) return raw;
  } catch {
    /* ignore */
  }
  return "levity";
}

export function applyTheme(id: ThemeId) {
  const meta = THEMES.find((t) => t.id === id) ?? THEMES[0];
  document.documentElement.dataset.theme = meta.id;
  document.documentElement.dataset.mode = meta.mode;
  document.documentElement.style.colorScheme = meta.mode;
  try {
    localStorage.setItem(STORAGE_KEY, meta.id);
  } catch {
    /* ignore */
  }
}
