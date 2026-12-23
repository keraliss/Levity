export const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
/** True when the platform's primary shortcut modifier is held. */
export const hasModifier = (e: KeyboardEvent) =>
  isMac ? e.metaKey : e.ctrlKey;
const KEY_NAMES: Record<string, string> = {
  "⌘": "Ctrl",
  "⌥": "Alt",
  "⇧": "Shift",
  "↵": "Enter",
};
/** A shortcut as this platform writes it: "⌘⇧N" stays on a Mac and is "Ctrl+Shift+N" elsewhere. */
export function shortcut(mac: string) {
  if (isMac) return mac;
  const keys = mac.match(/[⌘⌥⇧↵]|[^\s⌘⌥⇧↵]+/g) ?? [];
  return keys
    .map((key) => KEY_NAMES[key] ?? key)
    .join(mac.includes(" ") ? " " : "+");
}
/** Ctrl+Shift+C off a Mac, where Ctrl+C interrupts the program in a terminal. */
export const isTerminalCopy = (e: KeyboardEvent) =>
  !isMac && e.ctrlKey && e.shiftKey && !e.altKey && e.key.toLowerCase() === "c";
/**
 * App-level shortcuts that must keep working while an xterm has focus. Off a Mac, Ctrl with a
 * letter belongs to the shell (Ctrl+W, Ctrl+L, ...), so there they need Shift as well.
 */
export function isAppShortcut(e: KeyboardEvent) {
  if (!hasModifier(e)) return false;
  const key = e.key.toLowerCase();
  if (/^[1-9]$/.test(key) || key === "j") return true;
  if (["b", "k", "p", "t", "w", "l", "n"].includes(key))
    return isMac || e.shiftKey;
  return ["c", "f", "a", "m"].includes(key) && e.shiftKey;
}
