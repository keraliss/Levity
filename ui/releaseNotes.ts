const KEY = "levity.updates";

export type UpdateChoices = {
  /** Look for new versions while the app is open. */
  look: boolean;
  /** A version the user does not want to hear about. */
  skipped: string;
};

export function loadChoices(): UpdateChoices {
  const defaults = { look: true, skipped: "" };
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem(KEY) || "{}") };
  } catch {
    return defaults;
  }
}
export const saveChoices = (choices: UpdateChoices) =>
  localStorage.setItem(KEY, JSON.stringify(choices));

const numbers = (version: string) =>
  version.replace(/^v/, "").split(".").map(Number);
const isNewer = (a: string, b: string) => {
  const [left, right] = [numbers(a), numbers(b)];
  const at = left.findIndex((part, i) => part !== (right[i] ?? 0));
  return at >= 0 && left[at] > (right[at] ?? 0);
};

export type ReleaseNotes = {
  version: string;
  groups: { title: string; items: string[] }[];
}[];

/**
 * What changed after version `current`. The notes hold a `## 0.1.2` part for
 * each of the last versions, with `### New` groups and `- ` lines in them.
 */
export function notesSince(notes: string, current: string): ReleaseNotes {
  const releases: ReleaseNotes = [];
  for (const line of notes.split(/\r?\n/)) {
    const release = releases[releases.length - 1];
    const version = line.match(/^## v?(\d+(?:\.\d+)*)\s*$/)?.[1];
    if (version) releases.push({ version, groups: [] });
    else if (release && line.startsWith("### "))
      release.groups.push({ title: line.slice(4).trim(), items: [] });
    else if (release && /^[-*] /.test(line)) {
      if (!release.groups.length) release.groups.push({ title: "", items: [] });
      release.groups[release.groups.length - 1].items.push(
        line.slice(2).trim(),
      );
    }
  }
  return releases.filter((release) => isNewer(release.version, current));
}
