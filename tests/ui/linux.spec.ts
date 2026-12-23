import { expect, test } from "@playwright/test";
import { calls, mockDesktop } from "./mock";

const quickOpen = "Find a file";

test.beforeEach(async ({ page }) => {
  await mockDesktop(page, true, "Linux x86_64");
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("sample");
  // The terminal takes the focus once it is running.
  await expect
    .poll(async () => (await calls(page, "terminal_resize")).length)
    .toBeGreaterThan(0);
});

test("shortcuts are written with the keys of a PC keyboard", async ({
  page,
}) => {
  await expect(page.getByTitle("Command palette (Ctrl+K)")).toContainText(
    "Ctrl K",
  );
  await expect(page.getByTitle("Focus mode (Ctrl+Shift+M)")).toBeVisible();
  await expect(page.locator("body")).not.toContainText("⌘");
});

test("a focused terminal keeps Ctrl with a letter for the shell", async ({
  page,
}) => {
  const terminal = page.locator(".terminal-panel .xterm-helper-textarea");
  const input = page.getByRole("textbox", { name: quickOpen });
  await terminal.focus();
  for (const key of ["p", "w", "l", "c"])
    await page.keyboard.press(`Control+${key}`);
  await expect
    .poll(async () =>
      (await calls(page, "terminal_write")).map((c) => c.args.data).join(""),
    )
    .toBe("\x10\x17\x0c\x03");
  await expect(input).toHaveCount(0);
  await expect(page.locator(".agent-tab")).toHaveCount(1);
  // With Shift the app gets them, and Ctrl+J is always the app's.
  await page.keyboard.press("Control+Shift+P");
  await expect(input).toBeVisible();
  await page.keyboard.press("Escape");
  await terminal.focus();
  await page.keyboard.press("Control+j");
  await expect(page.locator(".terminal-bar-hint")).toHaveText("Ctrl J");
});

test("Ctrl+Shift+C in a terminal copies instead of going to the commit box", async ({
  page,
}) => {
  await page.locator(".terminal-panel .xterm-helper-textarea").focus();
  await page.keyboard.press("Control+Shift+C");
  await expect(page.locator("#commit")).not.toBeFocused();
  await page.locator(".folder-label").first().focus();
  await page.evaluate(() => (document.activeElement as HTMLElement).blur());
  await page.keyboard.press("Control+Shift+C");
  await expect(page.locator("#commit")).toBeFocused();
});

test("outside the terminal Ctrl is the shortcut key", async ({ page }) => {
  await page.evaluate(() => (document.activeElement as HTMLElement).blur());
  await page.keyboard.press("Control+p");
  await expect(page.getByRole("textbox", { name: quickOpen })).toBeVisible();
});
