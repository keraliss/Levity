export type Choice = {
  mode: "economy" | "balanced" | "parallel";
  helpers: string[];
  hosted?: boolean;
};
/** Agents that can help the one that leads a chat. */
const defaults = ["claude", "codex", "agy"];
export const members = [...defaults, "codex-api"];
export type Project = Choice & { enabled: boolean };
export function read(raw: string | null): Project {
  const fallback: Project = { mode: "balanced", helpers: [], enabled: true };
  if (raw === null)
    return { ...fallback, hosted: true, helpers: [...defaults] };
  try {
    const parsed = JSON.parse(raw ?? "null");
    if (
      typeof parsed?.enabled !== "boolean" ||
      (parsed.hosted !== undefined && typeof parsed.hosted !== "boolean") ||
      !Array.isArray(parsed.helpers) ||
      !parsed.helpers.every((h: unknown) => members.includes(h as string)) ||
      !["economy", "balanced", "parallel"].includes(parsed.mode)
    )
      return fallback;
    return parsed;
  } catch {
    return fallback;
  }
}

// A queued request can lose permissions while it waits, never gain them.
export function restrict(choice: Choice, current: Project): Choice {
  const rank = ["economy", "balanced", "parallel"];
  return {
    ...(choice.hosted &&
    current.hosted &&
    current.enabled &&
    choice.helpers.includes("agy") &&
    current.helpers.includes("agy")
      ? { hosted: true }
      : {}),
    mode:
      rank.indexOf(current.mode) < rank.indexOf(choice.mode)
        ? current.mode
        : choice.mode,
    helpers: current.enabled
      ? choice.helpers.filter((id) => current.helpers.includes(id))
      : [],
  };
}
