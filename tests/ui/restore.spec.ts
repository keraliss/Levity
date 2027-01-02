import { expect, test, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const sample = { name: "sample", path: "/tmp/sample" };
const wallet = { name: "wallet", path: "/tmp/wallet" };
type Setup = { session?: any; saved?: Record<string, any> };

/** Opens the app the way it starts after `setup` was saved. */
async function launch(page: Page, setup: Setup = {}) {
  await mockDesktop(page);
  await page.addInitScript((setup) => {
    const t = (window as any).__test;
    if (setup.session) t.session = setup.session;
    Object.assign(t.saved, setup.saved);
  }, setup);
  await page.goto("/");
  await expect(page.getByRole("tab", { name: "sample" })).toBeVisible();
}
const session = (page: Page) =>
  page.evaluate(() => (window as any).__test.savedSession);
const saved = (page: Page, path = "/tmp/sample") =>
  page.evaluate((p) => (window as any).__test.saved[p], path);
const calls = (page: Page, command: string) =>
  page.evaluate(
    (command) =>
      (window as any).__test.calls.filter((c: any) => c.command === command)
        .length,
    command,
  );
const message = (page: Page) =>
  page.locator(".local-live:visible").getByLabel("Message");
const alpha = (page: Page) =>
  page.locator(".tree-row", { hasText: "alpha.ts" }).click();

test("a restart brings back projects, drafts, edits, terminals and the commit message", async ({
  page,
  context,
}) => {
  await launch(page);
  await page.evaluate(() => {
    (window as any).__test.pickFolderResult = "/tmp/wallet";
  });
  await message(page).fill("half a thought");
  await page.locator("#commit").fill("Half a commit");
  await page.getByTitle("New terminal").click();
  await alpha(page);
  await page.locator(".cm-content").click();
  await page.keyboard.type("UNSAVED ");
  await page
    .getByRole("button", { name: "Open another project in a new tab" })
    .click();
  await expect(page.getByRole("tab", { name: "wallet" })).toBeVisible();
  await message(page).fill("for the wallet");

  await expect
    .poll(async () => (await saved(page, "/tmp/wallet"))?.tabs[0].draft)
    .toBe("for the wallet");
  const state = {
    session: await session(page),
    saved: {
      "/tmp/sample": await saved(page),
      "/tmp/wallet": await saved(page, "/tmp/wallet"),
    },
  };
  expect(state.session.projects).toEqual(["/tmp/sample", "/tmp/wallet"]);

  const next = await context.newPage();
  await launch(next, {
    saved: state.saved,
    session: {
      projects: [sample, wallet],
      active: "/tmp/sample",
      missing: [],
      ui: state.session.ui,
    },
  });
  await expect(next.getByRole("tab", { name: "wallet" })).toBeVisible();
  await expect(next.locator(".editor-path")).toHaveText("alpha.ts");
  await expect(next.locator(".cm-content")).toContainText("UNSAVED ");
  await expect(next.locator(".editor-dirty")).toBeVisible();
  await expect(next.locator("#commit")).toHaveValue("Half a commit");
  await expect(next.locator(".terminal-tab")).toHaveCount(2);
  await expect(next.locator(".terminal-tab").nth(1)).toHaveClass(/selected/);
  // The edits are saved against the version they were made to.
  await next.locator(".editor-save").click();
  const write = await next.evaluate(
    () =>
      (window as any).__test.calls.find((c: any) => c.command === "write_file")
        .args,
  );
  expect(write.expectedSha256).toBe(
    state.saved["/tmp/sample"].viewers[0].baseSha256,
  );
  await next.getByRole("tab", { name: "wallet" }).click();
  await expect(message(next)).toHaveValue("for the wallet");
  await expect(next.locator(".terminal-tab")).toHaveCount(1);
});

test("a folder that is gone is named and the others open", async ({ page }) => {
  await launch(page, {
    session: {
      projects: [sample],
      active: "/tmp/sample",
      missing: ["/tmp/moved"],
      ui: null,
    },
  });
  await expect(page.getByText(/Could not reopen \/tmp\/moved/)).toBeVisible();
});

test("closing the window saves first and does not ask about edits", async ({
  page,
}) => {
  await launch(page);
  await alpha(page);
  await page.locator(".cm-content").click();
  await page.keyboard.type("UNSAVED ");
  await page.evaluate(() =>
    (window as any).__test.emit("tauri://close-requested", null),
  );
  await expect.poll(() => calls(page, "plugin:window|destroy")).toBe(1);
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
  // The emptied window must not replace what was saved.
  await page.waitForTimeout(600);
  const state = await saved(page);
  expect(state.tabs).toHaveLength(1);
  expect(state.viewers[0].draft).toContain("UNSAVED ");
});

test("discarded edits stay gone", async ({ page }) => {
  await launch(page, {
    session: {
      projects: [sample, wallet],
      active: "/tmp/sample",
      missing: [],
      ui: null,
    },
  });
  await alpha(page);
  await page.locator(".cm-content").click();
  await page.keyboard.type("UNSAVED ");
  await expect
    .poll(async () => (await saved(page))?.viewers[0]?.draft)
    .toContain("UNSAVED ");
  await page.getByRole("button", { name: "Close sample" }).click();
  await page.getByRole("button", { name: "Discard & close" }).click();
  await expect
    .poll(async () => (await saved(page)).viewers[0].draft)
    .toBeUndefined();
});
