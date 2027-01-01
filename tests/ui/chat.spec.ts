import { test, expect, type Page } from "@playwright/test";
import { mockDesktop, calls, expandWork } from "./mock";

async function newLocal(page: Page) {
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: /^New Local/ }).click();
  await expect(
    page.getByRole("textbox", { name: "Message", exact: true }),
  ).toBeEnabled();
}

test("sending a message streams markdown, tools and turn stats", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await expect(page.getByLabel("Model", { exact: true })).toContainText(
    "Qwen3.5-9B-Uncensored",
  );
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await box.fill("hello there");
  await box.press("Enter");
  await expect(page.locator(".bubble")).toHaveCount(1);
  await expect(page.locator(".md strong").first()).toHaveText("bold");
  await expect(page.locator(".md-inline-code").first()).toHaveText("code");
  await expect(page.locator(".md-code pre")).toContainText("const x = 1;");
  await expect(page.locator(".md-code-head")).toContainText("ts");
  await expect(page.locator(".md li")).toHaveCount(2);
  await expect(page.locator(".md table td").first()).toHaveText("1");
  await expect(page.locator(".thinking")).toContainText("Thought");
  await expect(page.locator(".thinking-text")).toHaveCount(0);
  await page.locator(".thinking button").click();
  await expect(page.locator(".thinking-text")).toContainText("Plan the reply");
  await expect(page.locator(".tool-row").first()).toContainText("Read");
  await expect(page.locator(".tool-row").first()).toContainText("alpha.ts");
  await page.locator(".tool-row").first().locator(".tool-toggle").click();
  await expect(page.locator(".tool-row").first()).toContainText(
    "export const value",
  );
  const sends = await calls(page, "chat_send");
  expect(sends).toHaveLength(1);
  expect(sends[0].args.text).toBe("hello there");
  expect((await calls(page, "chat_start"))[0].args.config).toMatchObject({
    provider: "local",
    model: "/models/Qwen3.5-9B-Uncensored.gguf",
    tools: true,
  });
  await page.getByRole("button", { name: "Allow" }).click();
  await expect(page.locator(".msg-assistant").last()).toContainText("Done.");
  await expect(page.locator(".chat-stats")).toContainText("1.5k tokens");
  await expect(page.locator(".bubble")).toHaveCount(1);
});

test("a pending tool call can be approved or denied", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await box.fill("run the tests");
  await box.press("Enter");
  await expect(page.getByRole("button", { name: "Allow" })).toBeVisible();
  await expect(page.locator(".agent-dot.state-waiting")).toBeVisible();
  await page.getByRole("button", { name: "Deny" }).click();
  const approvals = await calls(page, "chat_approve");
  expect(approvals[0].args).toMatchObject({ callId: "c2", allow: false });
  await expandWork(page);
  await expect(page.locator(".tool-denied").first()).toBeVisible();
  await expect(page.locator(".msg-assistant").last()).toContainText("Done.");
  await expect(page.getByRole("button", { name: "Send" })).toBeVisible();
});

test("Stop and Escape cancel a running turn; mode and model changes call chat_update", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await box.fill("something long");
  await box.press("Enter");
  await expect(page.getByRole("button", { name: "Stop" })).toBeVisible();
  await expect(page.locator(".msg-assistant")).toContainText("Working on it");
  await page.getByRole("button", { name: "Stop" }).click();
  expect(await calls(page, "chat_stop")).toHaveLength(1);
  await expect(page.getByRole("button", { name: "Send" })).toBeVisible();
  await box.fill("again long");
  await box.press("Enter");
  await expect(page.getByRole("button", { name: "Stop" })).toBeVisible();
  await box.press("Escape");
  await expect
    .poll(async () => (await calls(page, "chat_stop")).length)
    .toBe(2);
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await page.getByLabel("Model", { exact: true }).click();
  await page.getByRole("option", { name: /Llama-3.2-3B/ }).click();
  await expect
    .poll(async () => (await calls(page, "chat_update")).length)
    .toBe(2);
  const last = (await calls(page, "chat_update")).at(-1);
  expect(last.args.config).toMatchObject({
    model: "/models/Llama-3.2-3B.gguf",
    tools: false,
  });
});

test("an unreachable model server shows how to start it", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    (window as any).__test.modelsFail = true;
    (window as any).__test.settings.defaultProvider = "ollama";
  });
  await page.goto("/");
  await newLocal(page);
  await expect(page.getByRole("status")).toContainText("ollama serve");
  await expect(page.getByRole("status")).toContainText(
    "ollama pull qwen3-coder",
  );
});

test("provider settings load and save through IPC", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByTitle(/^Settings/).click();
  await page.getByRole("tab", { name: "Models & agents" }).click();
  await expect(page.getByLabel("Provider name")).toHaveCount(3);
  await page.getByRole("button", { name: "Add provider" }).click();
  await page.getByLabel("Provider name").last().fill("My server");
  await page.getByLabel("Provider API key").last().fill("secret");
  await page.getByLabel("Context length").fill("16384");
  await page.getByLabel("KV cache type").selectOption("q4_0");
  await page.getByLabel("Unload after idle minutes").fill("0");
  await page.getByLabel("llama-server path").fill("/opt/llama-server");
  await page.getByRole("button", { name: "Add folder" }).click();
  await page.getByLabel("Model folder 2", { exact: true }).fill("/data/gguf");
  await page.getByLabel("Model folder 1", { exact: true }).fill("~/weights");
  await page.getByLabel("Codex sandbox").selectOption("read-only");
  await page.getByLabel("Claude permission mode").selectOption("plan");
  await page.getByRole("button", { name: "Save settings" }).click();
  await expect(page.getByText("Saved", { exact: true })).toBeVisible();
  const saved = (await calls(page, "settings_set"))[0].args.settings;
  expect(saved.providers).toHaveLength(4);
  expect(saved.providers[3]).toMatchObject({
    name: "My server",
    apiKey: "secret",
  });
  expect(saved).toMatchObject({
    contextLength: 16384,
    kvCacheType: "q4_0",
    idleMinutes: 0,
    llamaServerPath: "/opt/llama-server",
    modelDirs: ["~/weights", "/data/gguf"],
    codexSandbox: "read-only",
    claudePermissionMode: "plan",
  });
  await expect(page.getByText("apply to newly started tabs")).toBeVisible();
});

test("the built-in local provider cannot be removed or changed", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByTitle(/^Settings/).click();
  await page.getByRole("tab", { name: "Models & agents" }).click();
  await expect(page.getByLabel("Provider kind").first()).toBeDisabled();
  await expect(
    page.getByRole("button", { name: "Remove provider" }),
  ).toHaveCount(2);
});

test("picking a managed model loads it: Loading… then Ready, then eject", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  const pill = page.getByLabel("Model", { exact: true });
  await expect(pill).toContainText("Stopped");
  await pill.click();
  const menu = page.getByRole("listbox", { name: "Models" });
  await expect(menu.getByRole("option")).toHaveCount(6);
  await expect(menu.getByRole("option").first()).toContainText("5.9 GB");
  await page.getByRole("option", { name: /Llama-3.2-3B/ }).click();
  await expect(pill).toContainText("Loading…");
  await expect(pill).toContainText("Ready");
  expect((await calls(page, "runtime_load"))[0].args.model).toBe(
    "/models/Llama-3.2-3B.gguf",
  );
  expect(
    (await calls(page, "settings_set")).at(-1).args.settings,
  ).toMatchObject({
    defaultProvider: "local",
    defaultModel: "/models/Llama-3.2-3B.gguf",
  });
  await expect(
    page.getByRole("button", { name: "Unload local model" }),
  ).toContainText("Llama-3.2-3B · 5.9 GB");
  await page.getByRole("button", { name: "Unload model" }).click();
  await expect(pill).toContainText("Stopped");
  expect(await calls(page, "runtime_stop")).toHaveLength(1);
  await expect(
    page.getByRole("button", { name: "Unload local model" }),
  ).toHaveCount(0);
});

test("sending with the managed provider works while the model loads", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await page.getByLabel("Model", { exact: true }).click();
  await page.getByRole("option", { name: /Qwen3.5/ }).click();
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await box.fill("hi");
  await box.press("Enter");
  await expect(page.locator(".chat-working")).toContainText("Loading model…");
  await expect(page.locator(".md strong").first()).toHaveText("bold");
  expect((await calls(page, "chat_start"))[0].args.config).toMatchObject({
    provider: "local",
    model: "/models/Qwen3.5-9B-Uncensored.gguf",
  });
});

test("an empty model list explains where to put models", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    (window as any).__test.noLocalModels = true;
  });
  await page.goto("/");
  await newLocal(page);
  await expect(page.getByRole("status")).toContainText("~/models");
  await expect(page.getByRole("status")).toContainText(".gguf");
  await page
    .getByRole("status")
    .getByRole("button", { name: "Settings", exact: true })
    .click();
  await expect(
    page.getByLabel("Model folder 1", { exact: true }),
  ).toBeVisible();
});

test("a hidden terminal comes back from the top bar and the shortcut", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect
    .poll(async () => (await calls(page, "terminal_open")).length)
    .toBe(1);
  await page.getByRole("button", { name: "Hide terminal" }).click();
  await expect(page.locator(".terminal-panel")).toBeHidden();
  await page.getByRole("button", { name: "Show terminal" }).click();
  await expect(page.locator(".terminal-panel")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Hide terminal" }),
  ).toHaveAttribute("aria-pressed", "true");
  // Cmd+J works even while xterm has focus.
  await page.locator(".terminal-panel .xterm-helper-textarea").focus();
  await page.keyboard.press("Meta+j");
  await expect(page.locator(".terminal-panel")).toBeHidden();
  await page.keyboard.press("Meta+j");
  await expect(page.locator(".terminal-panel")).toBeVisible();
  expect(await calls(page, "terminal_close")).toHaveLength(0);
});

test("hidden side panels come back from the top bar", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "Hide Files" }).click();
  await expect(page.locator(".files-panel")).toHaveCount(0);
  await page.getByRole("button", { name: "Show Files" }).click();
  await expect(page.locator(".files-panel")).toBeVisible();
  await page.getByRole("button", { name: "Hide Changes" }).click();
  await page.getByRole("button", { name: "Show Changes" }).click();
  await expect(page.locator(".changes-panel")).toBeVisible();
});

test("history reopens a saved chat and deletes one", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "Reopen chat…" }).click();
  await expect(page.getByText("Earlier chat about Rust")).toBeVisible();
  await page.getByRole("button", { name: /^Earlier chat about Rust/ }).click();
  await expect(page.locator(".bubble")).toHaveText("How do lifetimes work?");
  await expect(page.locator(".md strong")).toHaveText("how long");
  expect((await calls(page, "chat_resume")).map((c) => c.args.id)).toEqual([
    "old-1",
  ]);
  expect(await calls(page, "chat_start")).toHaveLength(0);
  expect(await calls(page, "chat_load")).toHaveLength(0);
  await expect(
    page.getByRole("button", { name: "Chat", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await page.getByRole("button", { name: "Chat history" }).click();
  await page
    .getByRole("button", { name: "Delete Earlier chat about Rust" })
    .click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Delete chat" })
    .click();
  await expect(page.getByText("No saved chats yet.")).toBeVisible();
  expect(await calls(page, "chat_delete")).toHaveLength(1);
});

test("mention and diff review feed the active local chat", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.locator(".folder-label")).toBeVisible();
  await page.keyboard.press("Meta+n");
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await expect(box).toBeEnabled();
  await page.locator(".tree-line").filter({ hasText: "alpha.ts" }).hover();
  await page.getByRole("button", { name: "Mention alpha.ts in chat" }).click();
  await expect(box).toHaveValue("@alpha.ts");
  await page.getByRole("button", { name: "Claude 1", exact: true }).click();
  await page.keyboard.press("Meta+l");
  await expect(box).toBeFocused();
  await box.fill("");
  await page.locator(".change-row button").first().click();
  await page.getByRole("button", { name: "Ask agent to review" }).click();
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(1);
  expect((await calls(page, "chat_send"))[0].args.text).toContain("```diff");
});

test("a starter in an empty chat asks right away", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  const starter = page.locator(".chat-starters").getByText("Plan a feature");
  await starter.click();
  await expect
    .poll(async () => (await calls(page, "chat_send"))[0]?.args.text)
    .toMatch(/^Help me plan a feature\. Ask me first/);
  await expect(starter).toBeHidden();
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await expect(box).toBeFocused();
  await expect(box).toHaveValue("");
});
