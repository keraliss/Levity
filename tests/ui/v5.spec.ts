import { test, expect, type Page } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });

const emit = (page: Page, event: unknown) =>
  page.evaluate((event) => (window as any).__test.send(event), event);

/** Start a Claude turn that hangs (only `status` events) so a session exists. */
async function startStuck(page: Page) {
  await expect(message(page)).toBeEnabled();
  await message(page).fill("stuck turn");
  await message(page).press("Enter");
  await expect(page.locator(".chat-working")).toBeVisible();
}

const lastUpdate = async (page: Page) =>
  (await calls(page, "chat_update")).at(-1)?.args.config;

test("the working line shows elapsed time and the latest status, cleared by progress", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await startStuck(page);
  const working = page.locator(".chat-working");
  await expect(working.locator(".working-status")).toHaveText(
    /^Retrying API request \(attempt 3\/10\): getaddrinfo ENOTFOUND/,
  );
  await expect(working.locator(".working-elapsed")).toHaveText(/^0s$/);
  await expect(working.locator(".working-elapsed")).toHaveText(/^[1-9]\d*s$/, {
    timeout: 3000,
  });

  // A tool call shows up as a row right away and clears the status.
  await emit(page, {
    type: "tool_call",
    callId: "t1",
    name: "Bash",
    args: { command: "cargo build" },
    summary: "cargo build",
  });
  await expect(page.locator(".tool-row")).toHaveCount(1);
  await expect(page.locator(".tool-row")).toContainText("cargo build");
  await expect(working.locator(".working-status")).toHaveCount(0);
  await expect(working).toContainText("Working…");

  await emit(page, { type: "status", text: "Compacting conversation" });
  await expect(working.locator(".working-status")).toHaveText(
    "Compacting conversation",
  );
  await emit(page, { type: "assistant_start", id: "x1" });
  await emit(page, { type: "delta", id: "x1", text: "Built fine." });
  await expect(working.locator(".working-status")).toHaveCount(0);
  await expect(page.locator(".msg-assistant").last()).toContainText(
    "Built fine.",
  );
  // Status events are never stored in the transcript.
  await expect(
    page.locator(".chat-scroll, .chat-panel").first(),
  ).not.toContainText("Compacting conversation");

  await emit(page, { type: "assistant_end", id: "x1" });
  await emit(page, { type: "turn_end", ms: 1000 });
  await emit(page, { type: "state", state: "idle" });
  await expect(working).toHaveCount(0);
});

test("the Claude permission chip is per tab and works while working", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const chip = page.getByLabel("Permission mode");
  await expect(chip).toHaveValue("auto");
  await expect(chip).not.toHaveAttribute("title", /new sessions/);
  await startStuck(page);
  expect((await calls(page, "chat_start"))[0].args.config).toMatchObject({
    agent: "claude",
    permissionMode: "auto",
    effort: "",
  });
  await expect(chip).toBeEnabled();
  await chip.selectOption("plan");
  await expect(chip).toHaveValue("plan");
  await expect
    .poll(() => lastUpdate(page))
    .toMatchObject({
      agent: "claude",
      permissionMode: "plan",
    });
  expect(await calls(page, "settings_set")).toHaveLength(0);
});

test("the Claude model chip lists cli_models labels and sends the value", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const chip = page.getByLabel("Claude model");
  await expect(chip.locator("option")).toHaveText([
    "Default (Opus 5.5)",
    "Opus (claude-opus-5-5)",
    "Sonnet (claude-sonnet-5)",
    "Haiku (claude-haiku-5-5)",
    "Fable 5.1",
    "Refresh models",
  ]);
  await expect(chip.locator("option").first()).toHaveAttribute(
    "title",
    "Opus 5.5 for complex work",
  );
  await expect(
    page.locator(".chip-select", { has: chip }).locator(".chip-select-label"),
  ).toHaveText("Default (Opus 5.5)");
  await startStuck(page);
  await chip.selectOption({ label: "Fable 5.1" });
  await expect
    .poll(() => lastUpdate(page))
    .toMatchObject({
      model: "claude-fable-5-1",
    });
  await expect(
    page.locator(".chip-select", { has: chip }).locator(".chip-select-label"),
  ).toHaveText("Fable 5.1");

  // Refresh asks the backend to bypass its cache and keeps the model.
  await chip.selectOption({ label: "Refresh models" });
  await expect
    .poll(async () =>
      (await calls(page, "cli_models")).some((c) => c.args.refresh === true),
    )
    .toBe(true);
  await expect(chip).toHaveValue("claude-fable-5-1");
});

test("the effort chip follows the model's efforts", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  const effort = page.getByLabel("Effort", { exact: true });
  await expect(effort.locator("option")).toHaveText([
    "Default effort (high)",
    "Low effort",
    "Medium effort",
    "High effort",
    "Extra high effort",
  ]);
  await startStuck(page);
  await effort.selectOption("xhigh");
  await expect.poll(() => lastUpdate(page)).toMatchObject({ effort: "xhigh" });

  // Sonnet has no xhigh: the effort resets to the default.
  await page.getByLabel("Claude model").selectOption("sonnet");
  await expect
    .poll(() => lastUpdate(page))
    .toMatchObject({
      model: "sonnet",
      effort: "",
    });
  await expect(effort).toHaveValue("");
  await effort.selectOption("medium");
  await expect.poll(() => lastUpdate(page)).toMatchObject({ effort: "medium" });

  // Haiku has no effort control at all.
  await page.getByLabel("Claude model").selectOption("haiku");
  await expect(effort).toHaveCount(0);
  await expect
    .poll(() => lastUpdate(page))
    .toMatchObject({
      model: "haiku",
      effort: "",
    });
});

test("the model chip falls back to the built-in list when cli_models fails", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    (window as any).__test.cliModelsFail = true;
  });
  await page.goto("/");
  const options = page.getByLabel("Claude model").locator("option");
  await expect(options).toContainText(["Default", "Opus", "Sonnet", "Haiku"]);
  await expect(page.getByLabel("Effort", { exact: true })).toHaveCount(0);
});

test("the Codex sandbox chip is per tab", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  await expect(page.getByLabel("Codex model").locator("option")).toHaveText([
    "Default",
    "GPT-5 Codex",
    "Refresh models",
  ]);
  const sandbox = page.getByLabel("Sandbox");
  await expect(sandbox).toHaveValue("workspace-write");
  await startStuck(page);
  expect((await calls(page, "chat_start")).at(-1)?.args.config).toMatchObject({
    agent: "codex",
    sandbox: "workspace-write",
  });
  await sandbox.selectOption("read-only");
  await expect
    .poll(() => lastUpdate(page))
    .toMatchObject({
      agent: "codex",
      sandbox: "read-only",
    });
  expect(await calls(page, "settings_set")).toHaveLength(0);
});
