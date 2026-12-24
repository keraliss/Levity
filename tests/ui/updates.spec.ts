import { expect, test, type Page } from "@playwright/test";
import { notesSince } from "../../ui/releaseNotes";
import { mockDesktop } from "./mock";

const notes = `## 0.1.10
### New
- Open pictures
- Resolve conflicts

### Fixed
- Fix a crash

## 0.1.9
- Faster start

## 0.1.8
- What you already have`;

test("the notes hold every version after the current one", () => {
  const since = notesSince(notes, "0.1.8");
  expect(since.map((r) => r.version)).toEqual(["0.1.10", "0.1.9"]);
  expect(since[0].groups).toEqual([
    { title: "New", items: ["Open pictures", "Resolve conflicts"] },
    { title: "Fixed", items: ["Fix a crash"] },
  ]);
  expect(since[1].groups).toEqual([{ title: "", items: ["Faster start"] }]);
  expect(notesSince("something else", "0.1.8")).toEqual([]);
});

const start = async (page: Page, test: Record<string, unknown> = {}) => {
  await mockDesktop(page);
  await page.addInitScript(
    ({ notes, test }) => {
      const w = window as any;
      const t = w.__test;
      Object.assign(t, {
        update: { version: "0.1.10", current: "0.1.8", notes, blocked: null },
        installs: [],
        ...test,
      });
      const api = w.__TAURI_INTERNALS__;
      const invoke = api.invoke;
      api.invoke = (command: string, args: any) => {
        if (command !== "update_install") return invoke(command, args);
        t.installs.push(args.version);
        return new Promise((resolve, reject) => {
          t.installed = resolve;
          t.failed = (text: string) => reject(new Error(text));
        });
      };
    },
    { notes, test },
  );
  await page.goto("/");
};
const button = (page: Page) => page.locator(".update-button");
const dialog = (page: Page) =>
  page.getByRole("dialog", { name: "Update Levity" });
const installs = (page: Page) =>
  page.evaluate(() => (window as any).__test.installs);

test("a new version is only a button until the user decides", async ({
  page,
}) => {
  await start(page);
  await expect(button(page)).toBeVisible();
  await expect(dialog(page)).toHaveCount(0);
  await button(page).click();
  await expect(dialog(page)).toContainText("Levity 0.1.10 is out");
  await expect(dialog(page)).toContainText("You have version 0.1.8");
  await expect(dialog(page)).toContainText("Open pictures");
  await expect(dialog(page)).toContainText("Faster start");
  await expect(dialog(page)).not.toContainText("What you already have");
  await page.getByText("Not now").click();
  await expect(dialog(page)).toHaveCount(0);
  await expect(button(page)).toBeVisible();
  expect(await installs(page)).toEqual([]);
});

test("updating shows the progress, and an error leads back", async ({
  page,
}) => {
  await start(page);
  await button(page).click();
  await page.getByText("Update and restart").click();
  await expect(dialog(page)).toContainText("Downloading…");
  const progress = (received: number) =>
    page.evaluate(
      (received) =>
        (window as any).__test.emit("update-progress", {
          received,
          total: 200,
        }),
      received,
    );
  await progress(80);
  await expect(dialog(page)).toContainText("40%");
  await progress(200);
  await expect(dialog(page)).toContainText("Installing…");
  // Nothing closes the window in the middle of it.
  await page.keyboard.press("Escape");
  await expect(page.getByText("Not now")).toBeDisabled();
  await page.evaluate(() => (window as any).__test.failed("No space left"));
  await expect(page.getByRole("alert")).toHaveText("No space left");
  await expect(page.getByText("Update and restart")).toBeEnabled();
  expect(await installs(page)).toEqual(["0.1.10"]);
});

test("a skipped version stays quiet until the user asks", async ({ page }) => {
  await start(page);
  await button(page).click();
  await page.getByText("Skip this version").click();
  await expect(button(page)).toHaveCount(0);
  await page.reload();
  await expect(page.getByTitle("Layout settings")).toBeVisible();
  await expect(button(page)).toHaveCount(0);
  await page.getByTitle("Layout settings").click();
  await page.getByText("Check for updates").click();
  await expect(dialog(page)).toBeVisible();
});

test("the check can be switched off, and answers when asked", async ({
  page,
}) => {
  await start(page, { update: null });
  await page.getByTitle("Layout settings").click();
  await page.getByText("Check for updates").click();
  await expect(page.locator(".update-setting")).toContainText(
    "You have the newest version.",
  );
  await page.evaluate(
    () => ((window as any).__test.updateFails = "Cannot be reached"),
  );
  await page.getByText("Check for updates").click();
  await expect(page.locator(".update-setting")).toContainText(
    "Cannot be reached",
  );
  await page.getByLabel("Tell me about new versions").uncheck();
  await page.reload();
  // The page counts from here on, with an update waiting.
  const checks = await page.evaluate(async () => {
    await new Promise((resolve) => setTimeout(resolve, 300));
    return (window as any).__test.calls.filter(
      (c: any) => c.command === "update_check",
    ).length;
  });
  expect(checks).toBe(0);
});

test("unsaved edits are named, and a copy that cannot update says why", async ({
  page,
}) => {
  await start(page);
  await page.locator(".tree-row", { hasText: "alpha.ts" }).click();
  await page.locator(".cm-content").click();
  await page.keyboard.type("x");
  await button(page).click();
  await expect(dialog(page)).toContainText("unsaved file edits");
  await page.getByText("Not now").click();
  await page.evaluate(() => {
    (window as any).__test.update.blocked = "Move Levity first.";
  });
  await page.getByTitle("Layout settings").click();
  await page.getByText("Check for updates").click();
  await expect(dialog(page)).toContainText("Move Levity first.");
  await expect(page.getByText("Update and restart")).toHaveCount(0);
  await expect(page.getByText("Open the download page")).toBeVisible();
});
