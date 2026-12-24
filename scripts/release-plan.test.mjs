import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import {
  changesApp,
  lastRelease,
  mergesSince,
  nextVersion,
  plan,
  pointsOf,
} from "./release-plan.mjs";

const HOUR = 60 * 60 * 1000;
const NOW = Date.UTC(2027, 0, 20);
const app = (title = "App change", labels = [], daysAgo = 1) => ({
  title,
  files: ["ui/main.tsx"],
  labels,
  mergedAt: NOW - daysAgo * 24 * HOUR,
});
const docs = (title = "Docs", labels = [], daysAgo = 1) => ({
  ...app(title, labels, daysAgo),
  files: ["README.md"],
});
const decide = (merges, manual = false, hoursSinceRelease = 72) =>
  plan({
    merges,
    manual,
    lastVersion: "v0.1.1",
    configVersion: "0.1.0",
    releasedAt: NOW - hoursSinceRelease * HOUR,
    now: NOW,
  });

test("only files that reach the app count", () => {
  for (const file of [
    "README.md",
    "docs/M0.md",
    "tests/ui/v7.spec.ts",
    "src-tauri/tests/cli.rs",
    "LICENSE",
    ".github/workflows/ci.yml",
    "scripts/release-plan.mjs",
    ".gitignore",
    "playwright.config.ts",
  ])
    assert.equal(changesApp([file]), false, file);
  for (const file of [
    "ui/main.tsx",
    "src/lib.rs",
    "src-tauri/src/lib.rs",
    "src-tauri/tauri.conf.json",
    "package-lock.json",
    "index.html",
  ])
    assert.equal(changesApp([file]), true, file);
  assert.equal(changesApp(["README.md", "ui/main.tsx"]), true);
  assert.equal(changesApp([]), false);
});

test("five small changes make a release", () => {
  const four = Array.from({ length: 4 }, () => app());
  assert.equal(decide(four).release, false);
  assert.match(decide(four).reason, /^4 of 5/);
  assert.deepEqual(
    [decide([...four, app()]).release, decide([...four, app()]).version],
    [true, "0.1.2"],
  );
});

test("documentation alone never makes a release", () => {
  assert.equal(decide(Array.from({ length: 20 }, () => docs())).release, false);
  assert.equal(decide([app(), app(), app(), app(), docs()]).release, false);
});

test("the release label releases right away with everything that waits", () => {
  const result = decide([app("Big one", ["release"]), app(), docs()]);
  assert.equal(result.release, true);
  assert.equal(result.waiting.length, 2);
  assert.equal(decide([app("Small", ["bug"])]).release, false);
});

test("labels decide the points, and the highest one counts", () => {
  const points = (...labels) => pointsOf(app("Change", labels));
  assert.equal(points(), 1);
  assert.equal(points("good first issue"), 1);
  assert.equal(points("internal"), 0);
  assert.equal(points("bug"), 2);
  assert.equal(points("performance"), 2);
  assert.equal(points("enhancement"), 3);
  assert.equal(points("major"), 4);
  assert.equal(points("internal", "bug", "enhancement"), 3);
  assert.equal(pointsOf(docs("Docs", ["enhancement"])), 0);
});

test("a feature and a bug fix together make a release", () => {
  const feature = app("Feature", ["enhancement"]);
  assert.equal(decide([feature]).release, false);
  assert.match(decide([feature]).reason, /^3 of 5 points/);
  assert.equal(decide([feature, app()]).release, false);
  assert.equal(decide([feature, app("Fix", ["bug"])]).release, true);
});

test("a normal release waits 48 hours after the last one", () => {
  const enough = [app("A", ["major"]), app("B", ["bug"])];
  assert.equal(decide(enough, false, 47).release, false);
  assert.match(decide(enough, false, 47).reason, /2027-01-20 01:00 UTC/);
  assert.equal(decide(enough, false, 48).release, true);
});

test("critical fixes, the release label and a start by hand skip the wait", () => {
  assert.equal(decide([app("Fix", ["critical"])], false, 1).release, true);
  assert.equal(decide([app("Any", ["release"])], false, 1).release, true);
  assert.equal(decide([app()], true, 1).release, true);
});

test("a change that users notice waits at most 14 days", () => {
  assert.equal(decide([app("Small", [], 13.9)]).release, false);
  assert.equal(decide([app("New"), app("Small", [], 14)]).release, true);
  assert.equal(decide([app("Small", [], 14)], false, 47).release, false);
  assert.equal(decide([app("Tidy up", ["internal"], 30)]).release, false);
  assert.equal(decide([docs("Docs", [], 30)]).release, false);
});

test("the first release has no last one to wait for", () => {
  const first = { manual: false, configVersion: "0.1.0", now: NOW };
  const merges = [app("Everything", ["major"]), app()];
  assert.equal(plan({ ...first, merges }).version, "0.1.0");
});

test("a release by hand needs something new", () => {
  assert.equal(decide([app()], true).release, true);
  assert.equal(decide([], true).release, false);
});

test("the version follows the last release or a higher one in the config", () => {
  assert.equal(nextVersion("v0.1.9", "0.1.0"), "0.1.10");
  assert.equal(nextVersion("v0.1.9", "0.2.0"), "0.2.0");
  assert.equal(nextVersion("v0.2.0", "0.2.0"), "0.2.1");
  assert.equal(nextVersion("v1.0.0", "0.9.9"), "1.0.1");
  assert.equal(nextVersion(undefined, "0.1.0"), "0.1.0");
});

test("reads merged pull requests from real git history", () => {
  const folder = mkdtempSync(join(tmpdir(), "release-plan-"));
  const start = process.cwd();
  const git = (...args) =>
    execFileSync(
      "git",
      [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
        ...args,
      ],
      { encoding: "utf8" },
    );
  const commit = (file, message) => {
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, message);
    git("add", file);
    git("commit", "-q", "-m", message);
  };
  try {
    process.chdir(folder);
    git("init", "-q", "-b", "main");
    commit("ui/a.ts", "First");
    assert.equal(lastRelease(), undefined);
    assert.equal(mergesSince(undefined, () => []).length, 1);
    git("tag", "v0.1.9");
    git("tag", "v0.1.10");
    git("tag", "vnext");
    assert.equal(lastRelease(), "v0.1.10");
    assert.deepEqual(
      mergesSince("v0.1.10", () => []),
      [],
    );

    git("switch", "-q", "-c", "feature");
    commit("ui/b.ts", "One");
    commit("docs/ü b.txt", "Two");
    git("switch", "-q", "main");
    commit("README.md", "Meanwhile on main");
    git("merge", "-q", "--no-ff", "-m", "Merge feature", "feature");

    const merges = mergesSince("v0.1.10", (sha) => [sha.length]);
    assert.deepEqual(
      merges.map((merge) => merge.title),
      ["Merge feature", "Meanwhile on main"],
    );
    assert.deepEqual(merges[0].files, ["docs/ü b.txt", "ui/b.ts"]);
    assert.deepEqual(merges[1].files, ["README.md"]);
    assert.deepEqual(merges[0].labels, [40]);
    assert.ok(Math.abs(Date.now() - merges[0].mergedAt) < 60_000);
  } finally {
    process.chdir(start);
    rmSync(folder, { recursive: true, force: true });
  }
});
