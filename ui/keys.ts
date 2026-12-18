export const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
/** True when the platform's primary shortcut modifier is held. */
export const hasModifier = (e: KeyboardEvent) =>
  isMac ? e.metaKey : e.ctrlKey;
/** App-level shortcuts that must keep working while an xterm has focus. */
export function isAppShortcut(e: KeyboardEvent) {
  if (!hasModifier(e)) return false;
  const key = e.key.toLowerCase();
  if (["b", "j", "k", "p", "t", "w", "l", "n"].includes(key)) return true;
  if (["c", "f", "a", "m"].includes(key) && e.shiftKey) return true;
  return /^[1-9]$/.test(e.key);
}
