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
} from "./release-plan.mjs";

const app = (title = "App change", labels = []) => ({
  title,
  files: ["ui/main.tsx"],
  labels,
});
const docs = (title = "Docs", labels = []) => ({
  title,
  files: ["README.md"],
  labels,
});
const decide = (merges, manual = false) =>
  plan({ merges, manual, lastVersion: "v0.1.1", configVersion: "0.1.0" });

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

test("the fifth change to the app makes a release", () => {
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
  } finally {
    process.chdir(start);
    rmSync(folder, { recursive: true, force: true });
  }
});
