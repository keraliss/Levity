export type ZoomAction = "in" | "out" | "reset";

export function zoomAction(
  e: Pick<KeyboardEvent, "key" | "altKey" | "isComposing" | "defaultPrevented">,
  primary: boolean,
): ZoomAction | undefined {
  if (!primary || e.altKey || e.isComposing || e.defaultPrevented) return;
  switch (e.key) {
    case "+":
    case "=":
      return "in";
    case "-":
      return "out";
    case "0":
      return "reset";
  }
}

export function zoomPercent(raw: string | null) {
  const n = Number(raw);
  return Number.isInteger(n) && n >= 75 && n <= 150 && n % 5 === 0 ? n : 100;
}

export function nextZoom(n: number, action: ZoomAction) {
  if (action === "reset") return 100;
  return Math.min(150, Math.max(75, n + (action === "in" ? 5 : -5)));
}
