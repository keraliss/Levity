import { test, expect, type Page } from "@playwright/test";
import { historyUrl } from "../../ui/historyUrl";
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
    nav(page).getByRole("list", { name: "Working" }).locator(".session-link"),
  ).toHaveCount(1);
  await report(page, 0, "waiting", { kind: "question", text: "Which one?" });
  await expect(needs.locator(".session-link")).toContainText(
    "Claude asks: Which one?",
  );
  await expect(count).toHaveText("1");

  // The click goes to the other project; the question stays until answered.
  await needs.locator(".session-link").click();
  await expect(page.getByRole("tab", { name: "sample" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(needs.locator(".session-link")).toHaveAttribute(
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
  await expect(needs.locator(".session-link")).toContainText(
    "Claude is done: All tests pass.",
  );
  await needs.locator(".session-link").click();
  await expect(needs).toHaveCount(0);
  await expect(nav(page).locator("[aria-current=true]")).toBeVisible();

  // Work that ends in front of the user needs no reminder.
  await report(page, 0, "working");
  await report(page, 0, "done", { kind: "answer", text: "Again." });
  await expect(nav(page).getByRole("list", { name: "Working" })).toHaveCount(0);
  await expect(needs).toHaveCount(0);
});

/** The small model of the agent names the chat of the only session. */
const nameChat = async (page: Page, title: string) => {
  const session = (await calls(page, "chat_send"))[0].args.id;
  await page.evaluate(
    ([session, title]) =>
      (window as any).__test.emit("chat-event", {
        session,
        event: { type: "title", title },
      }),
    [session, title],
  );
};

test("a session is called by its agent until its topic is known", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const row = nav(page).locator(".session-link");
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await box.fill("Fix the\n  greeting");
  await box.press("Enter");
  await expect(page.locator(".turn-footer")).toBeVisible();
  await expect(row).toContainText("Claude 1");
  await nameChat(page, "Greeting fix");
  await expect(row).toContainText("Greeting fix");
  await expect(page.locator(".agent-tab")).toContainText("Greeting fix");
});

test("the user can name a session, also before its first message", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const row = nav(page).locator(".session-link");
  const field = page.getByRole("textbox", { name: "Chat name" });
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await row.hover();
  await page.getByRole("button", { name: "Rename Claude 1" }).click();
  await expect(field).toHaveValue("Claude 1");
  await field.fill(" Wallet   work ");
  await field.press("Enter");
  await expect(row).toContainText("Wallet work");
  await box.fill("yo");
  await box.press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_rename")).map((c) => c.args))
    .toEqual([{ id: expect.any(String), title: "Wallet work" }]);

  await row.hover();
  await page.getByRole("button", { name: "Rename Wallet work" }).click();
  await field.fill("Something else");
  await field.press("Escape");
  await expect(field).toHaveCount(0);
  await expect(row).toContainText("Wallet work");
  await page.getByRole("button", { name: "Rename Wallet work" }).click();
  await field.fill("Send screen");
  await field.press("Enter");
  await expect(row).toContainText("Send screen");
  expect(await calls(page, "chat_rename")).toHaveLength(2);
});

test("a chat can be renamed in the history", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "Past" }).click();
  await page
    .getByRole("button", { name: "Rename Earlier chat about Rust" })
    .click();
  const field = page.getByRole("textbox", { name: "Chat name" });
  await field.fill("Rust lifetimes");
  await field.press("Enter");
  await expect(page.locator(".history-title")).toHaveText("Rust lifetimes");
  expect((await calls(page, "chat_rename"))[0].args).toEqual({
    id: "old-1",
    title: "Rust lifetimes",
  });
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
        ? ["Add a scale", "Two", "Three", "Four", "Five", "Six", "Seven"].map(
            (subject, i) => ({
              id: "a" + i,
              subject,
              author: "Ada",
              time: Math.floor(Date.now() / 1000) - 7300,
            }),
          )
        : result;
    };
  });
  await page.goto("/");
  const list = page.getByRole("region", { name: "Recent commits" });
  await expect(list.getByRole("listitem")).toHaveCount(5);
  await expect(list.getByRole("listitem").first()).toHaveText("Add a scale2 h");
  const history = list.getByRole("button", { name: "Full history on GitHub" });
  await expect(history).toHaveCount(0);
  await list.getByRole("button", { name: "Show more" }).click();
  await expect(list.getByRole("listitem")).toHaveCount(7);
  await history.click();
  await expect
    .poll(async () => JSON.stringify(await calls(page, "open_url")))
    .toContain("https://github.com/u/sample/commits");
  await list.getByRole("button", { name: "Show fewer" }).click();
  await expect(list.getByRole("listitem")).toHaveCount(5);
  expect((await calls(page, "git_log"))[0].args).toEqual({
    projectPath: "/tmp/sample",
  });
});

test("only a GitHub remote has a history page", () => {
  const page = "https://github.com/ada/sample.app/commits";
  for (const remote of [
    "https://github.com/ada/sample.app.git",
    "https://token@github.com/ada/sample.app",
    "git@github.com:ada/sample.app.git",
    "ssh://git@github.com/ada/sample.app.git",
  ])
    expect(historyUrl(remote)).toBe(page);
  for (const remote of [
    undefined,
    "/tmp/sample.git",
    "https://gitlab.com/ada/sample.git",
    "https://example.com/github.com/ada/sample",
  ])
    expect(historyUrl(remote)).toBeUndefined();
});
