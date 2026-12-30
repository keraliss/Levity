import { test, expect, type Page } from "@playwright/test";
import { calls, mockDesktop } from "./mock";

/** Lets a chat report what it is doing, the way ChatPanel does. */
const report = (page: Page, index: number, state: string, note?: object) =>
  page.evaluate(
    ([index, state, note]) => {
      const el = document.querySelectorAll(".local-live")[index as number];
      const key = Object.keys(el).find((k) => k.startsWith("__reactProps$"))!;
      (el as any)[key].children.props.onState(state, note);
    },
    [index, state, note] as const,
  );
const openWallet = async (page: Page) => {
  await page.evaluate(
    () => ((window as any).__test.pickFolderResult = "/tmp/wallet"),
  );
  await page
    .getByRole("button", { name: "Open another project in a new tab" })
    .click();
  await expect(page.getByRole("tab", { name: "wallet" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
};
const nav = (page: Page) =>
  page.getByRole("navigation", { name: "Project sessions" });

test("a session that waits moves up and is counted on its project", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await openWallet(page);
  const needs = nav(page).getByRole("list", { name: "Needs you" });
  const count = page.getByRole("tab", { name: "sample" }).locator(".count");
  await expect(needs).toHaveCount(0);

  await report(page, 0, "working");
  await expect(
    nav(page).getByRole("list", { name: "Working" }).getByRole("button"),
  ).toHaveCount(1);
  await report(page, 0, "waiting", { kind: "question", text: "Which one?" });
  await expect(needs.getByRole("button")).toContainText(
    "Claude asks: Which one?",
  );
  await expect(count).toHaveText("1");

  // The click goes to the other project; the question stays until answered.
  await needs.getByRole("button").click();
  await expect(page.getByRole("tab", { name: "sample" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(needs.getByRole("button")).toHaveAttribute(
    "aria-current",
    "true",
  );
  await report(page, 0, "working");
  await expect(needs).toHaveCount(0);
  await expect(count).toHaveCount(0);
});

test("work that ends out of sight stays listed until it is opened", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await openWallet(page);
  const needs = nav(page).getByRole("list", { name: "Needs you" });
  await report(page, 0, "working");
  await report(page, 0, "done", { kind: "answer", text: "All tests pass." });
  await expect(needs.getByRole("button")).toContainText(
    "Claude is done: All tests pass.",
  );
  await needs.getByRole("button").click();
  await expect(needs).toHaveCount(0);
  await expect(nav(page).locator("[aria-current=true]")).toBeVisible();

  // Work that ends in front of the user needs no reminder.
  await report(page, 0, "working");
  await report(page, 0, "done", { kind: "answer", text: "Again." });
  await expect(nav(page).getByRole("list", { name: "Working" })).toHaveCount(0);
  await expect(needs).toHaveCount(0);
});

test("the first message names a session", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  const row = nav(page).locator(".session-link");
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await expect(row).toContainText("Claude 1");
  await box.fill("Fix the\n  greeting");
  await box.press("Enter");
  await expect(row).toContainText("Fix the greeting");
  await expect(page.locator(".turn-footer")).toBeVisible();
  await box.fill("Now the tests");
  await box.press("Enter");
  await expect(row).toContainText("Fix the greeting");
});

test("every project gets its own color and keeps it", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.getByRole("tab", { name: "sample" })).toBeVisible();
  await openWallet(page);
  const hue = (name: string) =>
    page
      .getByRole("tab", { name })
      .evaluate((el) => getComputedStyle(el).getPropertyValue("--h"));
  const window = () =>
    page.evaluate(() =>
      getComputedStyle(document.documentElement).getPropertyValue("--h"),
    );
  const [sample, wallet] = [await hue("sample"), await hue("wallet")];
  expect(sample).not.toBe(wallet);
  expect(await window()).toBe(wallet);
  await page.getByRole("tab", { name: "sample" }).click();
  await expect.poll(window).toBe(sample);
  await page.reload();
  await expect.poll(() => hue("sample")).toBe(sample);
});

test("the latest commits are listed below the changes", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const w = window as any;
    const invoke = w.__TAURI_INTERNALS__.invoke;
    w.__TAURI_INTERNALS__.invoke = async (command: string, args: any) => {
      const result = await invoke(command, args).catch(() => undefined);
      return command === "git_log"
        ? [
            {
              id: "a1",
              subject: "Add a scale",
              author: "Ada",
              time: Math.floor(Date.now() / 1000) - 7300,
            },
          ]
        : result;
    };
  });
  await page.goto("/");
  const list = page.getByRole("region", { name: "Recent commits" });
  await expect(list.getByRole("listitem")).toHaveText("Add a scale2 h");
  expect((await calls(page, "git_log"))[0].args).toEqual({
    projectPath: "/tmp/sample",
  });
});
