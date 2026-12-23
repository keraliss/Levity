// Decides whether the current commit on main becomes a release, and with which version.
// Run without GitHub's variables it only prints the decision, so it is safe to try locally.
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const CHANGES_PER_RELEASE = 5;
export const RELEASE_LABEL = "release";

// Files that never reach the people who use the app.
const NOT_IN_APP = [
  /\.md$/i,
  /^docs\//,
  /^tests\//,
  /^src-tauri\/tests\//,
  /^\.github\//,
  /^scripts\//,
  /^LICENSE$/,
  /^\.gitignore$/,
  /^playwright\.config\.ts$/,
];

export const changesApp = (files) =>
  files.some((file) => !NOT_IN_APP.some((pattern) => pattern.test(file)));

const parse = (version) => version.replace(/^v/, "").split(".").map(Number);

const isNewer = (a, b) => {
  const [left, right] = [parse(a), parse(b)];
  const index = left.findIndex((part, i) => part !== right[i]);
  return index !== -1 && left[index] > right[index];
};

// The next patch version, unless the app's config already asks for a higher one.
export function nextVersion(lastVersion, configVersion) {
  if (!lastVersion) return configVersion;
  const [major, minor, patch] = parse(lastVersion);
  const next = `${major}.${minor}.${patch + 1}`;
  return isNewer(configVersion, next) ? configVersion : next;
}

// merges: everything merged since the last release, as { title, files, labels }.
export function plan({ merges, manual, lastVersion, configVersion }) {
  const waiting = merges.filter((merge) => changesApp(merge.files));
  const labelled = merges.find((merge) => merge.labels.includes(RELEASE_LABEL));
  const count = `${waiting.length} of ${CHANGES_PER_RELEASE} changes`;
  const decide = (release, reason) => ({
    release,
    reason,
    waiting,
    version: release ? nextVersion(lastVersion, configVersion) : "",
  });

  if (merges.length === 0)
    return decide(false, "Nothing was merged since the last release.");
  if (manual) return decide(true, `Started by hand with ${count} waiting.`);
  if (labelled)
    return decide(true, `"${labelled.title}" has the ${RELEASE_LABEL} label.`);
  if (waiting.length >= CHANGES_PER_RELEASE)
    return decide(true, `${count} are waiting.`);
  return decide(false, `${count} are waiting, so there is no release yet.`);
}

const run = (command, args) =>
  execFileSync(command, args, { encoding: "utf8" }).trim();

export function lastRelease() {
  const tags = run("git", [
    "tag",
    "--merged",
    "HEAD",
    "--sort=-v:refname",
    "--list",
    "v*",
  ]);
  return tags.split("\n").find((tag) => /^v\d+\.\d+\.\d+$/.test(tag));
}

// Follows only the first parent, so a merged pull request is one entry, not one per commit.
export function mergesSince(tag, labelsOf) {
  const range = tag ? `${tag}..HEAD` : "HEAD";
  const log = run("git", ["log", "--first-parent", "--format=%H %s", range]);
  return log
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      const sha = line.slice(0, 40);
      const files = run("git", [
        "show",
        "-m",
        "--first-parent",
        "--no-renames",
        "--name-only",
        "--format=",
        "-z",
        sha,
      ])
        .split("\0")
        .filter(Boolean);
      return { title: line.slice(41), files, labels: labelsOf(sha) };
    });
}

function labelsFromGitHub(sha) {
  const repository = process.env.GITHUB_REPOSITORY;
  if (!repository) return [];
  // Only the pull request that produced this commit, not others that contain it.
  const query = `[.[] | select(.merge_commit_sha == "${sha}") | .labels[].name]`;
  return JSON.parse(
    run("gh", [
      "api",
      `repos/${repository}/commits/${sha}/pulls`,
      "--jq",
      query,
    ]),
  );
}

function main() {
  const { GITHUB_EVENT_NAME, GITHUB_REF, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY } =
    process.env;
  const manual = GITHUB_EVENT_NAME === "workflow_dispatch";
  if (GITHUB_REF && GITHUB_REF !== "refs/heads/main") {
    throw new Error("Releases are only made from main.");
  }

  const tag = lastRelease();
  const { version: configVersion } = JSON.parse(
    readFileSync("src-tauri/tauri.conf.json", "utf8"),
  );
  const result = plan({
    merges: mergesSince(tag, labelsFromGitHub),
    manual,
    lastVersion: tag,
    configVersion,
  });

  const summary = [
    result.release ? `## Releasing v${result.version}` : "## No release",
    "",
    result.reason,
    "",
    `Changes to the app since ${tag ?? "the beginning"}:`,
    ...(result.waiting.length
      ? result.waiting.map((merge) => `- ${merge.title}`)
      : ["- none"]),
  ].join("\n");
  console.log(summary);

  if (GITHUB_STEP_SUMMARY) appendFileSync(GITHUB_STEP_SUMMARY, `${summary}\n`);
  if (GITHUB_OUTPUT) {
    appendFileSync(
      GITHUB_OUTPUT,
      `release=${result.release}\nversion=${result.version}\ntag=v${result.version}\n`,
    );
  }
  // Someone pressed the button, so a green run without a release would be misleading.
  if (manual && !result.release) process.exitCode = 1;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href)
  main();
