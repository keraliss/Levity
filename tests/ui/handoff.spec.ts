import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const calls = (page: Page, command: string) =>
  page.evaluate(
    (cmd) => (window as any).__test.calls.filter((c: any) => c.command === cmd),
    command,
  );

test("one-click message handoff forwards response and touched files to another agent", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");

  // Run a Claude turn (default tab is Claude 1) which edits src/main.rs and replies.
  const composer = page.getByRole("textbox", { name: "Message", exact: true });
  await composer.fill("fix the greeting helper");
  await composer.press("Enter");

  const finalMsg = page.locator(".msg-assistant.final").last();
  await expect(finalMsg).toContainText("All 3 tests pass.");

  // Open the menu on the assistant message and pick Antigravity.
  await finalMsg.hover();
  await finalMsg
    .getByRole("button", { name: "Continue with another agent" })
    .click();
  const menu = page.getByRole("menu", { name: "Continue with another agent" });
  await expect(menu).toBeVisible();
  // Claude (current tab) should not be listed as a target.
  await expect(menu.getByRole("menuitem", { name: "Claude Code" })).toHaveCount(
    0,
  );
  await menu.getByRole("menuitem", { name: "Antigravity" }).click();

  // Antigravity starts at once, with the answer and the touched files.
  await expect(
    page.locator(".agent-tab.selected").getByRole("img", {
      name: "Antigravity",
    }),
  ).toBeVisible();
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(2);
  const text = (await calls(page, "chat_send"))[1].args.text;
  expect(text).toMatch(/^Continue this work from Claude\./);
  expect(text).toContain("src/main.rs");
  expect(text).toContain("All **3 tests** pass.");
});

test("@agent composer prefix autocompletes and routes directly to target agent", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");

  // Open an Antigravity tab so we can route to Claude via @claude.
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Antigravity" }).click();
  await expect(page.locator(".agent-tab.selected")).toContainText(
    "Antigravity",
  );

  const agyComposer = page
    .locator(".local-live:visible textarea[aria-label='Message']")
    .first();
  await agyComposer.pressSequentially("@cl");

  // Start-of-composer autocomplete offers @claude.
  const listbox = page.getByRole("listbox");
  await expect(listbox).toBeVisible();
  await expect(listbox.getByRole("option").first()).toContainText("@claude");
  await agyComposer.press("Enter");
  await expect(agyComposer).toHaveValue("@claude ");

  // Finish the prompt and submit -> routes straight to Claude 1 and sends the prompt there.
  await agyComposer.pressSequentially("review the auth diff");
  await agyComposer.press("Enter");

  const selected = page.locator(".agent-tab.selected");
  await expect(selected.getByRole("img", { name: "Claude" })).toBeVisible();
  await expect(selected).toContainText("review the auth diff");
  await expect
    .poll(async () => (await calls(page, "chat_send")).at(-1)?.args.text)
    .toBe("review the auth diff");
});

test("ModelSettings displays live Agent-to-Agent MCP bridge status", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");

  await page.getByTitle(/^Settings/).click();
  await page.getByRole("tab", { name: "Models & agents" }).click();

  await expect(page.locator(".mcp-bridge-card")).toBeVisible();
  await expect(page.locator(".mcp-bridge-card")).toContainText(
    "Levity MCP bridge active",
  );
  await expect(page.locator(".mcp-bridge-url")).toHaveText(
    "http://127.0.0.1:43210/mcp",
  );
  await expect(page.locator(".mcp-agent-pill")).toHaveCount(3);
});
