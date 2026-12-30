// Decides whether the current commit on main becomes a release, and with which version.
// Run without GitHub's variables it only prints the decision, so it is safe to try locally.
import { execFileSync } from "node:child_process";
import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const POINTS_PER_RELEASE = 5;
export const PAUSE_HOURS = 48;
export const LONGEST_WAIT_DAYS = 14;

// Labels of a pull request. Without one of them a change to the app is a small improvement.
export const UNLABELLED_POINTS = 1;
export const LABEL_POINTS = {
  internal: 0,
  bug: 2,
  performance: 2,
  enhancement: 3,
  major: 4,
  critical: 5,
};
// These release right after merging, without the pause.
export const RELEASE_NOW = ["critical", "release"];

const HOUR = 60 * 60 * 1000;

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

// What a merged pull request adds towards the next release. Of several labels the highest counts.
export function pointsOf({ files, labels }) {
  if (!changesApp(files)) return 0;
  const points = labels.map((label) => LABEL_POINTS[label] ?? -1);
  const highest = Math.max(-1, ...points);
  return highest < 0 ? UNLABELLED_POINTS : highest;
}

const day = (time) =>
  new Date(time).toISOString().slice(0, 16).replace("T", " ");

// merges: everything merged since the last release, as { title, files, labels, mergedAt }.
// Times are in milliseconds; releasedAt is empty before the first release.
export function plan({
  merges,
  manual,
  lastVersion,
  configVersion,
  releasedAt,
  now,
}) {
  const waiting = merges
    .map((merge) => ({ ...merge, points: pointsOf(merge) }))
    .filter((merge) => merge.points > 0);
  const total = waiting.reduce((sum, merge) => sum + merge.points, 0);
  const count = `${total} of ${POINTS_PER_RELEASE} points`;
  const decide = (release, reason) => ({
    release,
    reason,
    waiting,
    version: release ? nextVersion(lastVersion, configVersion) : "",
  });

  if (merges.length === 0)
    return decide(false, "Nothing was merged since the last release.");
  if (manual) return decide(true, `Started by hand with ${count}.`);
  for (const label of RELEASE_NOW) {
    const urgent = merges.find((merge) => merge.labels.includes(label));
    if (urgent)
      return decide(true, `"${urgent.title}" has the ${label} label.`);
  }

  const oldest = Math.min(...waiting.map((merge) => merge.mergedAt));
  const waitedLong = now - oldest >= LONGEST_WAIT_DAYS * 24 * HOUR;
  if (total < POINTS_PER_RELEASE && !waitedLong)
    return decide(false, `${count}, so there is no release yet.`);

  const pauseEnds = releasedAt ? releasedAt + PAUSE_HOURS * HOUR : 0;
  if (now < pauseEnds)
    return decide(
      false,
      `${count}, but the last release is less than ${PAUSE_HOURS} hours old. The first daily check after ${day(pauseEnds)} UTC releases it.`,
    );
  return decide(
    true,
    total >= POINTS_PER_RELEASE
      ? `${count}.`
      : `${count}, and a change has waited ${LONGEST_WAIT_DAYS} days.`,
  );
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
  const log = run("git", [
    "log",
    "--first-parent",
    "--format=%H%x1f%ct%x1f%s%x1f%b%x1e",
    range,
  ]);
  return log
    .split("\x1e")
    .map((entry) => entry.trim())
    .filter(Boolean)
    .map((entry) => {
      const [sha, seconds, subject, body] = entry.split("\x1f");
      // GitHub puts the title of a pull request below its own line.
      const number = subject.match(/^Merge pull request #(\d+) from /)?.[1];
      const title = (number && body.trim().split("\n")[0]) || subject;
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
      return {
        title,
        number,
        files,
        labels: labelsOf(sha),
        mergedAt: Number(seconds) * 1000,
      };
    });
}

export function labelsFromGitHub(sha) {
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

// When the release was published. Without GitHub, the time of its commit comes close.
function releaseTime(tag) {
  if (!tag) return undefined;
  const repository = process.env.GITHUB_REPOSITORY;
  if (!repository)
    return Number(run("git", ["log", "-1", "--format=%ct", tag])) * 1000;
  const path = `repos/${repository}/releases/tags/${tag}`;
  return Date.parse(run("gh", ["api", path, "--jq", ".published_at"]));
}

function main() {
  const { GITHUB_EVENT_NAME, GITHUB_REF, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY } =
    process.env;
  const manual = GITHUB_EVENT_NAME === "workflow_dispatch";
  if (GITHUB_REF && GITHUB_REF !== "refs/heads/main") {
    throw new Error("Releases are only made from main.");
  }

  if (existsSync(".github/release-hold.md")) {
    const message = "Releases paused. See .github/release-hold.md for the resume checklist.";
    console.log(message);
    if (GITHUB_STEP_SUMMARY) appendFileSync(GITHUB_STEP_SUMMARY, message + "\n");
    if (GITHUB_OUTPUT) appendFileSync(GITHUB_OUTPUT, "release=false\n");
    if (manual) process.exitCode = 1;
    return;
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
    releasedAt: releaseTime(tag),
    now: Date.now(),
  });

  const summary = [
    result.release ? `## Releasing v${result.version}` : "## No release",
    "",
    result.reason,
    "",
    `Points since ${tag ?? "the beginning"}:`,
    ...(result.waiting.length
      ? result.waiting.map((merge) => `- ${merge.points}: ${merge.title}`)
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
