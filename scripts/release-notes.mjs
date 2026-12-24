// Writes what is new in a release, for the release page and for the update window in the app,
// and latest.json, the file in which the app looks for new versions.
//   node scripts/release-notes.mjs <folder with the built files>
// Without GitHub's variables it only prints the notes, so it is safe to try locally.
import { execFileSync } from "node:child_process";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import {
  labelsFromGitHub,
  lastRelease,
  mergesSince,
  pointsOf,
} from "./release-plan.mjs";

const HEADING = "## What is new";
// Someone who skipped versions sees what they brought, too.
const EARLIER_RELEASES = 20;

const groupOf = ({ labels }) => {
  const has = (...names) => names.some((name) => labels.includes(name));
  if (has("enhancement", "major")) return "New";
  if (has("bug", "critical")) return "Fixed";
  return "Improved";
};

// The merged pull requests in words, without those that users do not notice.
export function whatIsNew(merges) {
  const noticed = merges.filter((merge) => pointsOf(merge) > 0);
  const groups = ["New", "Improved", "Fixed"].map((name) => {
    const items = noticed
      .filter((merge) => groupOf(merge) === name)
      .map(({ title, number }) => `- ${title}${number ? ` (#${number})` : ""}`);
    return items.length ? `### ${name}\n${items.join("\n")}` : "";
  });
  return groups.filter(Boolean).join("\n\n") || "- Small improvements";
}

// The part that whatIsNew wrote into the text of an earlier release.
export function partOf(releaseText) {
  const text = releaseText.replaceAll("\r\n", "\n");
  const start = text.indexOf(`${HEADING}\n`);
  if (start < 0) return "";
  const rest = text.slice(start + HEADING.length + 1);
  const end = rest.search(/^## /m);
  return (end < 0 ? rest : rest.slice(0, end)).trim();
}

// The app shows the parts of all versions after its own, without pull request numbers.
export const appNotes = (releases) =>
  releases
    .filter(({ notes }) => notes)
    .map(
      ({ version, notes }) =>
        `## ${version}\n${notes.replace(/ \(#\d+\)$/gm, "")}`,
    )
    .join("\n\n");

// Which file each kind of installation takes. The names of the platforms are Tauri's.
export const filesOf = (version) => ({
  "darwin-aarch64": `Levity_${version}_aarch64.app.tar.gz`,
  "darwin-x86_64": `Levity_${version}_x64.app.tar.gz`,
  "linux-x86_64": `Levity_${version}_amd64.AppImage`,
  "linux-x86_64-deb": `Levity_${version}_amd64.deb`,
  "linux-aarch64": `Levity_${version}_aarch64.AppImage`,
  "linux-aarch64-deb": `Levity_${version}_arm64.deb`,
});

export function manifest({ version, notes, date, repository, signatureOf }) {
  const base = `https://github.com/${repository}/releases/download/v${version}`;
  const platforms = Object.entries(filesOf(version)).map(([platform, file]) => [
    platform,
    { url: `${base}/${file}`, signature: signatureOf(file) },
  ]);
  return {
    version,
    notes,
    pub_date: date,
    platforms: Object.fromEntries(platforms),
  };
}

function earlierReleases(repository) {
  const raw = execFileSync(
    "gh",
    ["api", `repos/${repository}/releases?per_page=${EARLIER_RELEASES}`],
    { encoding: "utf8" },
  );
  return JSON.parse(raw)
    .filter((release) => !release.draft)
    .map((release) => ({
      version: release.tag_name.replace(/^v/, ""),
      notes: partOf(release.body ?? ""),
    }));
}

function main(folder) {
  const { GITHUB_REPOSITORY: repository, VERSION: version } = process.env;
  const tag = lastRelease();
  const notes = whatIsNew(mergesSince(tag, labelsFromGitHub));
  if (!repository || !folder || !version) {
    console.log(notes);
    return;
  }

  const compare = tag
    ? `\n\n[All changes since ${tag}](https://github.com/${repository}/compare/${tag}...v${version})`
    : "";
  writeFileSync("release-notes.md", `${HEADING}\n${notes}${compare}\n`);

  // A missing signature stops the release here: the app would refuse the file later.
  const signatureOf = (file) => {
    const path = join(folder, `${file}.sig`);
    const signature = readFileSync(path, "utf8").trim();
    rmSync(path);
    return signature;
  };
  const latest = manifest({
    version,
    notes: appNotes([{ version, notes }, ...earlierReleases(repository)]),
    date: new Date().toISOString(),
    repository,
    signatureOf,
  });
  writeFileSync(
    join(folder, "latest.json"),
    `${JSON.stringify(latest, null, 2)}\n`,
  );
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href)
  main(process.argv[2]);
