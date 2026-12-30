export type Choice = {
  mode: "economy" | "balanced" | "parallel";
  helpers: string[];
};
export type Project = Choice & { enabled: boolean };
export function read(raw: string | null): Project {
  const fallback: Project = { mode: "balanced", helpers: [], enabled: true };
  if (raw === null) return { ...fallback, helpers: ["claude", "agy"] };
  try {
    const parsed = JSON.parse(raw ?? "null");
    if (
      typeof parsed?.enabled !== "boolean" ||
      !Array.isArray(parsed.helpers) ||
      !parsed.helpers.every((h: unknown) => h === "agy" || h === "claude") ||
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
    mode:
      rank.indexOf(current.mode) < rank.indexOf(choice.mode)
        ? current.mode
        : choice.mode,
    helpers: current.enabled
      ? choice.helpers.filter((id) => current.helpers.includes(id))
      : [],
  };
}
