import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
/**
 * Text size (Cmd + and -) changes the text and leaves the layout alone, so every
 * font size of our own styles in px is multiplied by --text-scale.
 */
const scaleText = {
  postcssPlugin: "levity-text-scale",
  Declaration(rule: {
    prop: string;
    value: string;
    source?: { input: { file?: string } };
  }) {
    if (
      (rule.prop === "font-size" || rule.prop === "font") &&
      !rule.value.includes("--text-scale") &&
      !rule.source?.input.file?.includes("node_modules")
    )
      rule.value = rule.value.replace(
        /\b[\d.]+px\b/g,
        "calc($& * var(--text-scale, 1))",
      );
  },
};

export default defineConfig({
  plugins: [react()],
  css: { postcss: { plugins: [scaleText] } },
  clearScreen: false,
  build: {
    rollupOptions: {
      output: {
        manualChunks: { terminal: ["@xterm/xterm", "@xterm/addon-fit"] },
      },
    },
  },
  server: { strictPort: true },
  envPrefix: ["VITE_", "TAURI_ENV_"],
});
