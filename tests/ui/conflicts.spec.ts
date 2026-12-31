import { expect, test, type Page } from "@playwright/test";
import { mergedText, parseConflicts } from "../../ui/conflicts";
import { mockDesktop } from "./mock";

const text = [
  "one",
  "<<<<<<< HEAD",
  "my two",
  "=======",
  "their two",
  ">>>>>>> feature",
  "three",
  "<<<<<<< HEAD",
  "=======",
  "their four",
  ">>>>>>> feature",
  "five",
  "",
].join("\n");

test.describe("parsing", () => {
  test("keeps every byte outside the choices", () => {
    const crlf = text.replace(/\n/g, "\r\n");
    const { parts, spots, broken } = parseConflicts(crlf);
    expect([spots, broken]).toEqual([2, false]);
    expect(
      mergedText(parts, { 0: { keep: "both" }, 1: { keep: "ours" } }),
    ).toBe("one\r\nmy two\r\ntheir two\r\nthree\r\nfive\r\n");
    expect(
      mergedText(parts, {
        0: { keep: "edit", text: "new\ntwo" },
        1: { keep: "theirs" },
      }),
    ).toBe("one\r\nnew\r\ntwo\r\nthree\r\ntheir four\r\nfive\r\n");
  });

  test("leaves out the common version and takes other lines as text", () => {
    const { parts } = parseConflicts(
      "Title\n=======\n<<<<<<< a\nx\n||||||| base\nold\n=======\ny\n>>>>>>> b",
    );
    expect(parts).toEqual([
      { text: "Title\n=======\n" },
      { spot: 0, ours: "x\n", theirs: "y\n", oursName: "a", theirsName: "b" },
    ]);
  });

  test("a conflict without an end stays text", () => {
    const cut = "a\n<<<<<<< HEAD\nb\n=======\nc\n";
    expect(parseConflicts(cut)).toEqual({
      parts: [{ text: cut }],
      spots: 0,
      broken: true,
    });
  });
});

test.describe("resolving", () => {
  test.beforeEach(async ({ page }) => {
    await mockDesktop(page);
    await page.addInitScript((conflict) => {
      const w = window as any;
      const t = w.__test;
      t.git = [];
      t.files = {
        "a.ts": { text: conflict, hasOurs: true, hasTheirs: true },
        "logo.png": { text: null, hasOurs: true, hasTheirs: false },
      };
      t.begin = () =>
        (t.merge = {
          kind: "merge",
          other: "feature",
          outside: 0,
          conflicts: [
            { path: "a.ts", code: "UU" },
            { path: "logo.png", code: "UD" },
          ],
        });
      t.onGitStatus = () =>
        `## main...origin/main [ahead 1, behind 1]\0${(t.merge?.conflicts ?? [])
          .map((c: any) => `${c.code} ${c.path}\0`)
          .join("")} M other.ts\0`;
      const api = w.__TAURI_INTERNALS__;
      const invoke = api.invoke;
      api.invoke = async (command: string, args: any) => {
        if (command === "git_branches")
          return { current: "main", branches: ["main", "feature"] };
        if (command === "git_conflict_file")
          return { path: args.path, code: "UU", ...t.files[args.path] };
        if (!/^git_(conflict|merge)_/.test(command) || /state$/.test(command))
          return invoke(command, args);
        t.git.push({ command, ...args });
        if (t.gitFails) throw new Error(t.gitFails);
        if (command === "git_conflict_resolve")
          t.merge = {
            ...t.merge,
            conflicts: t.merge.conflicts.filter(
              (c: any) => c.path !== args.path,
            ),
          };
        else if (command === "git_merge_start") {
          t.begin();
          return { conflicts: true, message: "" };
        } else t.merge = null;
        return command === "git_conflict_resolve" ? null : "Merge finished";
      };
    }, text);
    await page.goto("/");
  });

  const begin = async (page: Page) => {
    await page.evaluate(() => (window as any).__test.begin());
    await page.getByTitle("Refresh changes").click();
    await expect(page.getByLabel("Conflicts", { exact: true })).toBeVisible();
  };
  const calls = (page: Page) =>
    page.evaluate(() => (window as any).__test.git as any[]);
  const spot = (page: Page, n: number) =>
    page.getByLabel(`Conflict ${n}`, { exact: true });

  test("choosing at every spot, then finishing the merge", async ({ page }) => {
    await begin(page);
    const panel = page.getByLabel("Conflicts", { exact: true });
    await expect(panel).toContainText("Merge of feature in progress");
    await expect(panel).toContainText("2 files changed on both sides");
    // Conflicted files are not offered for staging.
    await expect(page.locator(".change-row")).toHaveCount(1);
    await expect(panel.getByText("Finish merge")).toBeDisabled();

    await panel.getByTitle("Resolve a.ts").click();
    const done = page.getByText("Mark as resolved");
    await expect(done).toBeDisabled();
    await spot(page, 1).getByText("Keep both").click();
    await expect(spot(page, 1).locator(".conflict-result")).toHaveText(
      "my two\ntheir two",
    );
    await expect(page.locator(".document-tab")).toContainText(
      "a.ts · conflict •",
    );
    await expect(page.locator(".conflict-viewer")).toContainText("1 of 2 left");
    await spot(page, 2).getByText("Edit").click();
    await page.getByLabel("Text for conflict 2").fill("my own four");
    await done.click();

    // The next file opens by itself; it is no text, so one version stays.
    await expect(page.locator(".conflict-whole")).toContainText(
      "Deleted in theirs, changed in yours.",
    );
    await expect(page.locator(".picture")).toHaveCount(0);
    await page.getByText("Delete the file, like theirs").click();
    await expect(page.locator(".conflict-viewer")).toHaveCount(0);
    await expect(panel).toContainText("No conflicts left");
    await panel.getByText("Finish merge").click();
    await expect(panel).toHaveCount(0);
    await expect(page.locator(".publish-notice")).toContainText(
      "Merge finished",
    );

    const [first, second, third] = await calls(page);
    expect(first).toMatchObject({
      path: "a.ts",
      how: "text",
      text: "one\nmy two\ntheir two\nthree\nmy own four\nfive\n",
    });
    expect(first.baseSha256).toMatch(/^[0-9a-f]{64}$/);
    expect(second).toMatchObject({ path: "logo.png", how: "theirs" });
    expect(third.command).toBe("git_merge_finish");
  });

  test("choices survive another tab, and a changed file starts over", async ({
    page,
  }) => {
    await begin(page);
    await page.getByTitle("Resolve a.ts").click();
    await page.getByText("Keep theirs").first().click();
    await expect(page.locator(".conflict-viewer")).toContainText("0 of 2 left");
    await spot(page, 2).getByText("Choose again").click();
    await expect(page.locator(".conflict-viewer")).toContainText("1 of 2 left");
    await page.locator(".change-row button").first().click();
    await expect(page.locator(".diff-hunk")).toBeVisible();
    await page.getByTitle("Resolve a.ts").click();
    await expect(page.locator(".conflict-viewer")).toContainText("1 of 2 left");

    // An agent resolved the file in the meantime.
    await page.evaluate(() => {
      (window as any).__test.files["a.ts"].text = "one\ntwo\n";
      (window as any).__test.emit("fs-changed", {
        paths: ["a.ts"],
        git: false,
      });
    });
    await expect(page.locator(".conflict-viewer")).toContainText(
      "No conflict markers are left",
    );
    await page.getByText("Mark as resolved").click();
    await expect
      .poll(() => calls(page))
      .toMatchObject([{ path: "a.ts", how: "text", text: "one\ntwo\n" }]);
  });

  test("an error keeps the choices", async ({ page }) => {
    await begin(page);
    await page.getByTitle("Resolve a.ts").click();
    await page.getByText("Keep yours").first().click();
    await page.evaluate(() => {
      (window as any).__test.gitFails = "CONFLICT: File has changed on disk";
    });
    await page.getByText("Mark as resolved").click();
    await expect(page.getByRole("alert")).toHaveText(
      "File has changed on disk",
    );
    await expect(page.locator(".conflict-viewer")).toContainText("0 of 2 left");
  });

  test("a merge starts from the branch list and can be cancelled", async ({
    page,
  }) => {
    await page.getByTitle("Switch branch (main)").click();
    await page.getByLabel("Merge feature into main").click();
    await page
      .getByRole("alertdialog")
      .getByText("Merge", { exact: true })
      .click();
    const panel = page.getByLabel("Conflicts", { exact: true });
    await expect(panel).toBeVisible();
    await panel.getByText("Cancel").click();
    await page.getByRole("alertdialog").getByText("Cancel merge").click();
    await expect(panel).toHaveCount(0);
    expect((await calls(page)).map((c) => [c.command, c.branch])).toEqual([
      ["git_merge_start", "feature"],
      ["git_merge_abort", undefined],
    ]);
  });

  test("a pull that needs a merge offers it", async ({ page }) => {
    await page.evaluate(() => {
      (window as any).__test.onGitAction = () => {
        throw new Error("fatal: Not possible to fast-forward, aborting.");
      };
    });
    await page.getByText("Pull ↓1").click();
    const dialog = page.getByRole("alertdialog");
    await expect(dialog).toContainText("both have new commits");
    await dialog.getByText("Merge", { exact: true }).click();
    await expect(page.getByLabel("Conflicts", { exact: true })).toBeVisible();
    expect((await calls(page))[0].branch).toBeUndefined();
  });

  test("an agent gets the files and the rules", async ({ page }) => {
    await begin(page);
    await page
      .getByLabel("Conflicts", { exact: true })
      .getByText("Let agent resolve")
      .click();
    const sent = page.locator(".local-live:visible");
    await expect(sent).toContainText("A git merge of");
    await expect(sent).toContainText("logo.png");
    await expect(sent).toContainText("Do not stage, commit");
  });
});
