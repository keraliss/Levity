import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const calls = (page: Page, command: string) =>
  page.evaluate(
    (command) =>
      (window as any).__test.calls.filter((c: any) => c.command === command),
    command,
  );
const openMenu = (page: Page) =>
  page
    .getByRole("button", { name: /sample/ })
    .first()
    .click();

test("folder dropdown lists windows and focuses another", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await openMenu(page);
  await expect(
    page.getByRole("menuitemradio", { name: /sample/ }),
  ).toHaveAttribute("aria-checked", "true");
  await page.getByRole("menuitemradio", { name: /portal/ }).click();
  expect(await calls(page, "window_focus")).toEqual([
    { command: "window_focus", args: { label: "w2" } },
  ]);
});

test("New window and the shortcut call window_open", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await openMenu(page);
  await page.getByRole("menuitem", { name: /^New window/ }).click();
  expect(await calls(page, "window_open")).toHaveLength(1);
  await page.keyboard.press("Meta+Shift+N");
  await page.keyboard.press("Control+Shift+N");
  await expect
    .poll(async () => (await calls(page, "window_open")).length)
    .toBeGreaterThanOrEqual(2);
  await openMenu(page);
  await page
    .getByRole("menuitem", { name: /Open folder in new window/ })
    .click();
  const last = (await calls(page, "window_open")).pop();
  expect(last.args).toEqual({ path: "/tmp/sample" });
});

test("scratch space opens in this window when empty, else a new one", async ({
  page,
}) => {
  await mockDesktop(page, false);
  await page.goto("/");
  await page.getByRole("button", { name: /Scratch space/ }).click();
  expect(await calls(page, "scratch_folder")).toHaveLength(1);
  expect(await calls(page, "open_path")).toEqual([
    { command: "open_path", args: { path: "/tmp/Levity Scratch" } },
  ]);
  expect(await calls(page, "window_open")).toHaveLength(0);

  await page.locator(".workspace-button").click();
  await page.getByRole("menuitem", { name: /Scratch space/ }).click();
  expect((await calls(page, "window_open")).pop().args).toEqual({
    path: "/tmp/Levity Scratch",
  });
});
