export type Side = "ours" | "theirs";
/** What to keep at one spot. `edit` keeps text the user wrote. */
export type Choice = { keep: Side | "both" } | { keep: "edit"; text: string };
/** The choices made so far, by spot, for the file text they belong to. */
export type ConflictWork = { base: string; choices: Record<number, Choice> };

export type Spot = {
  ours: string;
  theirs: string;
  /** What git writes next to the markers, like `HEAD` or `feature`. */
  oursName: string;
  theirsName: string;
};
export type Part = { text: string } | ({ spot: number } & Spot);

const marker = (line: string, sign: string) => {
  const text = line.replace(/\r?\n$/, "");
  return text === sign.repeat(7) || text.startsWith(`${sign.repeat(7)} `)
    ? text.slice(8)
    : null;
};

/**
 * A file split at its conflict markers. Joined again, the parts give the same
 * text, line endings included. Without its closing marker a conflict is left
 * as text, and `broken` is true.
 */
export function parseConflicts(text: string) {
  const lines = text.match(/[^\n]*\n|[^\n]+$/g) ?? [];
  const parts: Part[] = [];
  let plain = "";
  let spots = 0;
  let broken = false;
  for (let i = 0; i < lines.length; i++) {
    const oursName = marker(lines[i], "<");
    if (oursName === null) {
      plain += lines[i];
      continue;
    }
    let section: "ours" | "base" | "theirs" = "ours";
    const side = { ours: "", base: "", theirs: "" };
    let theirsName: string | null = null;
    let end = i + 1;
    for (; end < lines.length; end++) {
      const line = lines[end];
      if (marker(line, "<") !== null) break;
      if (section === "ours" && marker(line, "|") !== null) section = "base";
      else if (section !== "theirs" && marker(line, "=") !== null)
        section = "theirs";
      else if (
        section === "theirs" &&
        (theirsName = marker(line, ">")) !== null
      )
        break;
      else side[section] += line;
    }
    if (theirsName === null) {
      broken = true;
      plain += lines[i];
      continue;
    }
    if (plain) parts.push({ text: plain });
    plain = "";
    parts.push({
      spot: spots++,
      ours: side.ours,
      theirs: side.theirs,
      oursName,
      theirsName,
    });
    i = end;
  }
  if (plain) parts.push({ text: plain });
  return { parts, spots, broken };
}

/** The text a choice puts in the place of the conflict. */
export function chosenText(spot: Spot, choice: Choice) {
  if (choice.keep === "both") return spot.ours + spot.theirs;
  if (choice.keep !== "edit") return spot[choice.keep];
  const { text } = choice;
  // The next line of the file starts on its own line.
  const whole = text && !text.endsWith("\n") ? `${text}\n` : text;
  return (spot.ours + spot.theirs).includes("\r\n")
    ? whole.replace(/\r?\n/g, "\r\n")
    : whole;
}

/** The whole file with every choice in place. */
export const mergedText = (parts: Part[], choices: Record<number, Choice>) =>
  parts
    .map((part) =>
      "text" in part ? part.text : chosenText(part, choices[part.spot]),
    )
    .join("");
