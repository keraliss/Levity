import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const calls = (page: Page, command: string) =>
  page.evaluate(
    (command) =>
      (window as any).__test.calls.filter((c: any) => c.command === command),
    command,
  );

test("opens a standalone chat without any project open and sends with empty cwd", async ({
  page,
}) => {
  await mockDesktop(page, false);
  await page.goto("/");

  // Open standalone chat from the topbar button.
  await page.getByRole("button", { name: "New chat", exact: true }).click();

  await expect(page.getByRole("tab", { name: "Chat" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(page.locator(".chat-head-folder:visible")).toHaveText(
    "No project",
  );
  await expect(
    page.getByRole("button", { name: /Move to project/ }),
  ).toBeVisible();
  // Project sidebars and terminal are hidden in standalone Chat.
  await expect(page.locator(".files-panel")).toHaveCount(0);
  await expect(page.locator(".terminal-panel")).toBeHidden();
  await expect(page.locator(".footer-workspace")).toHaveText(
    "Chat (no project)",
  );

  // Send a message: cwd is explicitly "" so it is not bound to any project.
  const composer = page.getByRole("textbox", { name: "Message", exact: true });
  await composer.fill("Let's brainstorm an app idea");
  await composer.press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(1);
  expect((await calls(page, "chat_send"))[0].args.cwd).toBe("");
  expect(await calls(page, "open_path")).toHaveLength(0);
});

test("opens standalone chat from the top dropdown alongside an open project", async ({
  page,
}) => {
  await mockDesktop(page, true);
  await page.goto("/");

  await page.locator(".workspace-button").click();
  await page.getByRole("menuitem", { name: "New chat" }).click();

  // Both the original project and the Chat tab are present in the topbar.
  await expect(page.getByRole("tab", { name: /sample/ })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Chat" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(page.locator(".chat-head-folder:visible")).toHaveText(
    "No project",
  );

  // Sending in Chat does not leak the other project's path.
  const composer = page.getByRole("textbox", { name: "Message", exact: true });
  await composer.fill("Discuss architecture before creating a repo");
  await composer.press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(1);
  expect((await calls(page, "chat_send"))[0].args.cwd).toBe("");

  // Switching back to the project restores its sidebars.
  await page.getByRole("tab", { name: /sample/ }).click();
  await expect(page.locator(".files-panel")).toBeVisible();
});

test("moves a standalone chat into a newly created project and preserves the conversation", async ({
  page,
}) => {
  await mockDesktop(page, false);
  await page.goto("/");

  await page.getByRole("button", { name: "New chat", exact: true }).click();
  const composer = page.getByRole("textbox", { name: "Message", exact: true });
  await composer.fill("Plan a new CLI tool");
  await composer.press("Enter");
  await expect(page.locator(".chat-scroll:visible")).toContainText(
    "Plan a new CLI tool",
  );
  // Wait for the mocked turn to finish before sending the next message.
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(1);

  // Move the chat to a newly created project.
  await page.getByRole("button", { name: /Move to project/ }).click();
  const moveDialog = page.getByRole("dialog", { name: "Move chat to project" });
  await expect(moveDialog).toBeVisible();
  await moveDialog.getByRole("button", { name: /Create new project/ }).click();

  const repoDialog = page.getByRole("dialog", {
    name: "New project / repository",
  });
  await expect(repoDialog).toBeVisible();
  await repoDialog.getByPlaceholder("my-new-app").fill("idea-cli");
  await repoDialog.getByRole("button", { name: /Create & Move/ }).click();

  // The empty Chat topbar tab is removed and replaced by the new project tab.
  await expect(page.getByRole("tab", { name: "Chat" })).toHaveCount(0);
  await expect(page.getByRole("tab", { name: /idea-cli/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  // The conversation is still mounted with its earlier message intact.
  await expect(page.locator(".chat-scroll:visible")).toContainText(
    "Plan a new CLI tool",
  );
  await expect(page.locator(".chat-head-folder:visible")).toHaveText(
    "idea-cli",
  );
  await expect(
    page.getByRole("button", { name: /Move to project/ }),
  ).toHaveCount(0);

  // Next message sends the new project's cwd.
  await composer.fill("Now scaffold the repo");
  await composer.press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(2);
  expect((await calls(page, "chat_send"))[1].args.cwd).toContain("idea-cli");
});
