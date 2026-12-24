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

test("publishes a local repository without a remote to GitHub", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    (window as any).__test.remoteInfo = {
      remotes: [],
      hasUpstream: false,
      hasCommits: true,
    };
  });
  await page.goto("/");

  const publishBtn = page.getByRole("button", { name: /Publish repository/ });
  await expect(publishBtn).toBeVisible();
  await publishBtn.click();

  const dialog = page.getByRole("dialog", { name: "Publish repository" });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText("Signed in to GitHub as octocat");
  // Public every time the dialog opens, whatever was chosen before.
  const isPublic = dialog.getByRole("radio", { name: "Public" });
  await expect(isPublic).toBeChecked();
  await dialog.getByRole("radio", { name: "Private" }).click();
  await expect(isPublic).not.toBeChecked();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await publishBtn.click();
  await expect(isPublic).toBeChecked();
  await dialog.getByRole("button", { name: /Create & push/ }).click();

  await expect(dialog).toHaveCount(0);
  expect(await calls(page, "git_publish_github")).toEqual([
    {
      command: "git_publish_github",
      args: {
        name: "sample",
        visibility: "public",
        push: true,
      },
    },
  ]);
  await expect(
    page.getByRole("button", { name: "Push", exact: true }),
  ).toBeVisible();
  await expect(page.locator(".publish-notice")).toContainText(
    "Repository created on GitHub and pushed.",
  );
});

test("links an existing remote URL from the publish modal", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    (window as any).__test.remoteInfo = {
      remotes: [],
      hasUpstream: false,
      hasCommits: true,
    };
  });
  await page.goto("/");

  await page.getByRole("button", { name: /Publish repository/ }).click();
  const dialog = page.getByRole("dialog", { name: "Publish repository" });
  await dialog.getByRole("tab", { name: /Link remote URL/ }).click();
  await dialog
    .getByPlaceholder(/https:\/\/github\.com/)
    .fill("git@github.com:octocat/sample.git");
  await dialog.getByRole("button", { name: /Add remote & push/ }).click();

  await expect(dialog).toHaveCount(0);
  expect(await calls(page, "git_add_remote")).toEqual([
    {
      command: "git_add_remote",
      args: {
        name: "origin",
        url: "git@github.com:octocat/sample.git",
        push: true,
      },
    },
  ]);
  await expect(
    page.getByRole("button", { name: "Push", exact: true }),
  ).toBeVisible();
});

test("automatic pull requests are off until switched on per project", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const toggle = page.getByRole("switch", { name: /Open PRs automatically/ });
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  await expect(toggle).toContainText("Off");
  expect(await calls(page, "auto_pr_set")).toHaveLength(0);

  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  expect(await calls(page, "auto_pr_set")).toEqual([
    {
      command: "auto_pr_set",
      args: { projectPath: "/tmp/sample", on: true },
    },
  ]);
  await toggle.click();
  await expect(toggle).toContainText("Off");
});
