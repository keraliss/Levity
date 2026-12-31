import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const calls = (page: Page, command: string) =>
  page.evaluate(
    (command) =>
      (window as any).__test.calls
        .filter((c: any) => c.command === command)
        .map((c: any) => c.args),
    command,
  );
const pr = (number: number, title: string, more: object = {}) => ({
  number,
  title,
  url: `https://github.com/me/app/pull/${number}`,
  body: "Costs were hard to compare.\n\nVerified: `npm test`",
  isDraft: false,
  mergeable: "MERGEABLE",
  headRefName: `topic-${number}`,
  baseRefName: "main",
  additions: 1278,
  deletions: 157,
  updatedAt: "2026-12-30T15:00:00Z",
  isCrossRepository: false,
  author: { login: "me" },
  files: [
    { path: "ui/Usage.tsx", additions: 1200, deletions: 150 },
    {
      path: "src-tauri/src/a/very/long/folder/name/that/goes/on/usage_prices.rs",
      additions: 78,
      deletions: 7,
    },
  ],
  checks: { total: 2, failed: [], running: [] },
  ...more,
});
const samples = [
  pr(33, "Keep menus inside the window and explain the Team options", {
    checks: { total: 2, failed: [], running: ["Test (macOS): in progress"] },
  }),
  pr(32, "Show final answers in the app font", { mergeable: "CONFLICTING" }),
  pr(31, "Add voice input to the message box", {
    checks: { total: 2, failed: ["Test (Linux): failure"], running: [] },
  }),
  pr(30, "Show estimated API value for subscription usage in Insights"),
  pr(29, "Keep one branch of work in one pull request", {
    isDraft: true,
    headRefName: "main",
  }),
];
async function show(page: Page, prs: object[] = samples) {
  await mockDesktop(page);
  await page.addInitScript((prs) => {
    const w = window as any;
    w.__test.prs = { unavailable: null, canMerge: true, prs };
  }, prs);
  await page.goto("/");
  await page.getByRole("tab", { name: /Pull requests/ }).click();
}
const card = (page: Page, number: number) =>
  page.getByRole("article", { name: `Pull request ${number}` });

test("the Changes panel shows every open pull request and its state", async ({
  page,
}) => {
  await show(page);
  await expect(page.getByRole("tab", { name: /Pull requests/ })).toContainText(
    "5",
  );
  for (const [number, text] of [
    [33, "1 check still running"],
    [32, "Conflicts with main"],
    [31, "1 check failed"],
    [30, "Ready to merge"],
    [29, "Draft"],
  ] as const)
    await expect(card(page, number)).toContainText(text);
  await expect(card(page, 29)).toContainText("In this folder");
  for (const number of [32, 29])
    await expect(
      card(page, number).getByRole("button", { name: "Merge" }),
    ).toBeDisabled();

  await card(page, 30).getByRole("button", { expanded: false }).click();
  await expect(card(page, 30)).toContainText("Costs were hard to compare.");
  await expect(card(page, 30)).toContainText("ui/Usage.tsx");
  await card(page, 30)
    .getByRole("button", { name: "Open pull request 30 on GitHub" })
    .click();
  expect(await calls(page, "open_url")).toEqual([
    { url: "https://github.com/me/app/pull/30" },
  ]);
  // The commit form belongs to the other tab.
  await expect(page.getByText("COMMIT MESSAGE")).toBeHidden();
  await page.getByRole("tab", { name: "Changes" }).click();
  await expect(page.getByText("COMMIT MESSAGE")).toBeVisible();
});

test("merging asks first and says when checks did not pass", async ({
  page,
}) => {
  await show(page);
  await card(page, 30).getByRole("button", { name: "Merge" }).click();
  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toContainText("Merge #30 into main?");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(await calls(page, "pr_merge")).toEqual([]);

  await card(page, 30).getByRole("button", { name: "Merge" }).click();
  await dialog.getByRole("button", { name: "Merge", exact: true }).click();
  await expect(card(page, 30)).toBeHidden();
  await expect(page.getByText("Merged #30")).toBeVisible();

  await card(page, 31).getByRole("button", { name: "Merge" }).click();
  await expect(dialog).toContainText("Test (Linux): failure");
  await dialog.getByRole("button", { name: "Merge anyway" }).click();
  await expect(card(page, 31)).toBeHidden();
  expect(await calls(page, "pr_merge")).toEqual([
    { projectPath: "/tmp/sample", number: 30, ignoreChecks: false },
    { projectPath: "/tmp/sample", number: 31, ignoreChecks: true },
  ]);
});

test("the agent button names its job and starts it in a session of its own", async ({
  page,
}) => {
  await show(page);
  const button = (number: number, name: string) =>
    card(page, number).getByRole("button", { name, exact: true });
  await expect(button(32, "Fix conflicts")).toBeVisible();
  await expect(button(31, "Fix checks")).toBeVisible();
  for (const number of [33, 30, 29])
    await expect(button(number, "Review")).toBeVisible();

  const sent = async () =>
    (await calls(page, "chat_send")).map((c: any) => c.text as string);
  // The unused session on screen takes the first job.
  await button(32, "Fix conflicts").click();
  await expect.poll(async () => (await sent()).length).toBe(1);
  expect((await sent())[0]).toMatch(
    /^Resolve the conflicts of pull request #32 with main\..*branch topic-32, not to a new pull request\..*separate git worktree/,
  );
  await expect(page.locator(".agent-tab")).toHaveCount(1);
  await expect(page.locator(".turn-footer:visible")).toBeVisible();

  await button(31, "Fix checks").click();
  await expect.poll(async () => (await sent()).length).toBe(2);
  expect((await sent())[1]).toContain("#31: Test (Linux): failure.");
  await expect(page.locator(".agent-tab")).toHaveCount(2);
  await expect(page.locator(".agent-tab.selected")).toContainText("Claude 2");

  await button(30, "Review").click();
  await expect.poll(async () => (await sent()).length).toBe(3);
  expect((await sent())[2]).toMatch(/^Review pull request #30\./);
  // Others can write titles, so a title never becomes part of a request.
  expect((await sent()).join()).not.toContain("Show estimated");

  await button(30, "Switch").click();
  await expect
    .poll(async () => (await calls(page, "git_checkout"))[0]?.branch)
    .toBe("topic-30");
});

test("a pull request from a fork is only reviewed", async ({ page }) => {
  await show(page, [
    pr(40, "From a fork", {
      mergeable: "CONFLICTING",
      isCrossRepository: true,
    }),
  ]);
  await expect(
    card(page, 40).getByRole("button", { name: "Review" }),
  ).toBeVisible();
  await expect(
    card(page, 40).getByRole("button", { name: "Fix conflicts" }),
  ).toHaveCount(0);
});

test("it says why there is nothing to show", async ({ page }) => {
  await show(page, []);
  await expect(page.getByText("No open pull requests.")).toBeVisible();
  await page.evaluate(() => {
    (window as any).__test.prError = "offline";
  });
  await page.getByRole("button", { name: "Refresh pull requests" }).click();
  await expect(page.getByText(/could not be reached: offline/)).toBeVisible();
  await page.evaluate(() => {
    const t = (window as any).__test;
    t.prError = "";
    t.prs.unavailable = "the GitHub CLI (gh) is not installed";
  });
  await page.getByRole("button", { name: "Refresh pull requests" }).click();
  await expect(page.getByText(/\(gh\) is not installed\./)).toBeVisible();
});

for (const theme of ["graphite", "aurora", "porcelain"])
  for (const width of [960, 1440])
    test(`nothing is cut off in ${theme} at ${width}px`, async ({ page }) => {
      await page.setViewportSize({ width, height: 640 });
      await show(page);
      await page.evaluate((theme) => {
        document.documentElement.dataset.theme = theme;
      }, theme);
      await card(page, 30).getByRole("button", { expanded: false }).click();
      if (process.env.SHOTS)
        await page.screenshot({
          path: `${process.env.SHOTS}/prs-${theme}-${width}.png`,
        });
      const outside = await page.locator(".changes-panel").evaluate((panel) => {
        const box = panel.getBoundingClientRect();
        return [
          ...panel.querySelectorAll(".pr-list *, .changes-tabs *"),
        ].filter((e) => {
          const r = e.getBoundingClientRect();
          return r.width && (r.right > box.right + 1 || r.left < box.left);
        }).length;
      });
      expect(outside).toBe(0);
      for (const button of await page.locator(".pr-actions button").all())
        expect(
          await button.evaluate((b) => b.scrollWidth <= b.clientWidth + 1),
        ).toBe(true);
      // The buttons of a pull request stay in one row.
      for (const number of [32, 31, 30]) {
        const rows = await card(page, number)
          .locator(".pr-actions button")
          .evaluateAll(
            (all) => new Set(all.map((b) => (b as HTMLElement).offsetTop)).size,
          );
        expect(rows).toBe(1);
      }
    });
