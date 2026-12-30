import { useEffect, useState } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { desktop } from "./ipc";
import { hasModifier } from "./keys";
import { nextZoom, zoomAction, zoomPercent, type ZoomAction } from "./zoom";

const key = "levity.windowZoom";

export function useZoom(report: (message: string) => void) {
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
    if (!desktop) return;
    let current = true;
    getCurrentWebview()
      .setZoom(percent / 100)
      .then(() => {
        if (current) localStorage.setItem(key, String(percent));
      })
      .catch((e) => {
        if (current) report("Could not change window zoom. " + String(e));
      });
    return () => {
      current = false;
    };
  }, [percent, report]);
  return change;
}
