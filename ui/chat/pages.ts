import type { UiItem } from "./Message";

/** A turn starts with a user message, or when the agent woke up by itself. */
export const startsTurn = (item: UiItem) =>
  item.type === "user" || (item.type === "notice" && Boolean(item.wake));

/** Page by whole turns. Always show the latest turn, however long it is. */
export function pageStart(items: UiItem[], end = items.length) {
  let turns = 0;
  let start = end;
  for (let i = end - 1; i >= 0; i--) {
    if (turns && end - i > 160) return start;
    if (i && !startsTurn(items[i])) continue;
    start = i;
    if (++turns >= 12 || end - i >= 160) break;
  }
  return start;
}
