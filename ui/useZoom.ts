import { useEffect, useState } from "react";
import { desktop } from "./ipc";
import { hasModifier } from "./keys";
import { nextZoom, zoomAction, zoomPercent, type ZoomAction } from "./zoom";

// The name is from when this zoomed the whole window. Kept, so that the size
// someone chose then still counts.
const key = "levity.windowZoom";

/** Changes the size of the text only: panels keep the width they were given. */
export function useZoom() {
  const [percent, setPercent] = useState(() =>
    zoomPercent(localStorage.getItem(key)),
  );
  function change(action: ZoomAction) {
    setPercent((n) => nextZoom(n, action));
  }
  useEffect(() => {
    if (!desktop) return;
    // Capture before the terminal or composer consumes the keystroke.
    const handle = (e: KeyboardEvent) => {
      const action = zoomAction(e, hasModifier(e));
      if (
        !action ||
        (e.target instanceof Element && e.target.closest(".editor-viewer"))
      )
        return;
      e.preventDefault();
      e.stopPropagation();
      change(action);
    };
    window.addEventListener("keydown", handle, true);
    return () => window.removeEventListener("keydown", handle, true);
  }, []);
  useEffect(() => {
    // Every font size in the styles is multiplied by this (vite.config.ts).
    document.documentElement.style.setProperty(
      "--text-scale",
      String(percent / 100),
    );
    localStorage.setItem(key, String(percent));
  }, [percent]);
  return change;
}

export const textScale = () =>
  Number(document.documentElement.style.getPropertyValue("--text-scale") || 1);
