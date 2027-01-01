import { test, expect, type Page } from "@playwright/test";
import { mockDesktop, calls, expandWork } from "./mock";

const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });

async function newLocal(page: Page) {
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: /^New Local/ }).click();
  await expect(message(page)).toBeEnabled();
  await expect(page.getByLabel("Model", { exact: true })).toContainText(
    "Qwen3.5",
  );
}

/** Run one local turn to the end (the mock asks to approve `npm test`). */
async function localTurn(page: Page, text: string) {
  await message(page).fill(text);
  await message(page).press("Enter");
  await page.getByRole("button", { name: "Allow" }).click();
  await expect(page.locator(".msg-assistant").last()).toContainText("Done.");
  await expect(page.getByRole("button", { name: "Send" })).toBeVisible();
}

test("subagent calls group under their Agent block and expand", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("use a subagent to find the config");
  await message(page).press("Enter");
  await expect(page.locator(".msg-assistant").last()).toContainText(
    "loaded in",
  );
  await expandWork(page);
  const block = page.locator(".tool-row.subagent");
  await expect(block).toHaveCount(1);
  await expect(block).toContainText("Agent");
  await expect(block).toContainText("Explore");
  await expect(block).toContainText("find the config loader");
  await expect(block).toContainText("2 tool calls");
  await expect(block).toContainText("Done");
  // Nested calls never show at the top level, and are hidden until expanded.
  await expect(
    page.locator(".chat-column .work-body > .tool-group > .tool-row"),
  ).toHaveCount(1);
  await expect(page.getByText("load_config", { exact: true })).toHaveCount(0);
  await block.locator(".tool-toggle").first().click();
  const nested = block.locator(".subagent-calls .tool-row");
  await expect(nested).toHaveCount(2);
  await expect(nested.nth(0)).toContainText("Grep");
  await expect(nested.nth(1)).toContainText("src/config.rs");
  await expect(block.locator(".subagent-text")).toContainText(
    "It reads levity.toml",
  );
  await expect(block.locator(".subagent-text code").first()).toHaveText(
    "load_config",
  );
  // Subagent text is not main-chat text.
  await expect(page.locator(".msg-assistant")).toHaveCount(2);
});

test("a pending approval inside a subagent opens its block", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("subagent, approve this");
  await message(page).press("Enter");
  const block = page.locator(".tool-row.subagent");
  await expect(block.locator(".subagent-calls")).toBeVisible();
  await expect(block).toContainText("Needs approval");
  await block.getByRole("button", { name: "Allow" }).click();
  expect((await calls(page, "chat_approve"))[0].args).toMatchObject({
    callId: "sub3",
    allow: true,
  });
  await expect(page.locator(".msg-assistant").last()).toContainText(
    "loaded in",
  );
  await expandWork(page);
  await expect(block).toContainText("3 tool calls");
});

test("Enter while working queues; queued messages send when idle", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await message(page).fill("first");
  await message(page).press("Enter");
  await expect(page.getByRole("button", { name: "Allow" })).toBeVisible();
  await message(page).fill("second");
  await message(page).press("Enter");
  await message(page).fill("third, removed");
  await message(page).press("Enter");
  const chips = page.locator(".queue-chip");
  await expect(chips).toHaveCount(2);
  await expect(chips.first()).toContainText("second");
  await page
    .getByRole("button", { name: "Remove queued message third, removed" })
    .click();
  await expect(chips).toHaveCount(1);
  await expect(message(page)).toHaveValue("");
  expect(await calls(page, "chat_send")).toHaveLength(1);
  await page.getByRole("button", { name: "Allow" }).click();
  await expect
    .poll(async () => (await calls(page, "chat_send")).map((c) => c.args.text))
    .toEqual(["first", "second"]);
  await expect(chips).toHaveCount(0);
  await expect(page.locator(".bubble").last()).toHaveText("second");
});

test("Cmd+Enter while working stops and sends now", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await message(page).fill("something long");
  await message(page).press("Enter");
  await expect(page.getByRole("button", { name: "Stop" })).toBeVisible();
  await message(page).fill("never mind, do this");
  await message(page).press("Meta+Enter");
  await expect
    .poll(async () => (await calls(page, "chat_stop")).length)
    .toBe(1);
  await expect
    .poll(async () => (await calls(page, "chat_send")).at(-1)?.args.text)
    .toBe("never mind, do this");
});

test("@ opens a fuzzy file list and inserts the relative path", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await message(page).pressSequentially("look at @cfg");
  const menu = page.getByRole("listbox", { name: "Files" });
  await expect(menu).toBeVisible();
  await expect(menu.getByRole("option").first()).toContainText("config.rs");
  await message(page).press("Enter");
  await expect(message(page)).toHaveValue("look at @src/config.rs ");
  await expect(menu).toHaveCount(0);
  // Arrow keys move the selection; Escape closes without stopping anything.
  await message(page).pressSequentially("and @");
  await expect(menu.getByRole("option")).toHaveCount(4);
  await message(page).press("ArrowDown");
  await expect(menu.getByRole("option").nth(1)).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await message(page).press("Escape");
  await expect(menu).toHaveCount(0);
  expect(await calls(page, "chat_send")).toHaveLength(0);
});

test("/compact runs chat_compact; /think toggles thinking", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await localTurn(page, "hello");
  await message(page).pressSequentially("/");
  const menu = page.getByRole("listbox", { name: "Commands" });
  await expect(menu.getByRole("option")).toHaveCount(4);
  await message(page).pressSequentially("comp");
  await expect(menu.getByRole("option")).toHaveCount(1);
  await message(page).press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_compact")).length)
    .toBe(1);
  expect((await calls(page, "chat_compact"))[0].args.id).toBe("chat-1");
  await expect(message(page)).toHaveValue("");
  expect(await calls(page, "chat_send")).toHaveLength(1);
  await message(page).pressSequentially("/think");
  await message(page).press("Enter");
  await expect(
    page.getByRole("button", { name: "Think", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
});

test("Claude's / menu passes commands through as text", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).pressSequentially("/re");
  await page.getByRole("option", { name: /\/review/ }).click();
  await expect
    .poll(async () => (await calls(page, "chat_send"))[0]?.args.text)
    .toBe("/review");
  expect(await calls(page, "chat_compact")).toHaveLength(0);
});

test("/clear starts a new conversation in the same tab", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await localTurn(page, "hello");
  await message(page).pressSequentially("/clear");
  await message(page).press("Enter");
  await expect(page.locator(".bubble")).toHaveCount(0);
  await expect(page.locator(".chat-empty").last()).toBeVisible();
  await expect(page.locator(".agent-tab.selected")).toContainText("Local 1");
  expect((await calls(page, "chat_close")).at(-1).args.id).toBe("chat-1");
  await message(page).fill("fresh");
  await message(page).press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_start")).length)
    .toBe(2);
});

test("Edit on the last message rewinds, then sends the new text", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await localTurn(page, "hello there");
  await page.locator(".msg-user").last().hover();
  await page.getByRole("button", { name: "Edit message" }).click();
  await expect(message(page)).toHaveValue("hello there");
  await expect(page.locator(".composer-editing")).toBeVisible();
  await message(page).fill("hello again");
  await message(page).press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(2);
  const order = await page.evaluate(() =>
    (window as any).__test.calls
      .filter((c: any) => ["chat_rewind", "chat_send"].includes(c.command))
      .map((c: any) => c.command),
  );
  expect(order).toEqual(["chat_send", "chat_rewind", "chat_send"]);
  expect((await calls(page, "chat_rewind"))[0].args).toEqual({
    id: "chat-1",
    index: 0,
  });
  expect((await calls(page, "chat_send"))[1].args.text).toBe("hello again");
  await expect(page.locator(".bubble")).toHaveCount(1);
  await expect(page.locator(".bubble")).toHaveText("hello again");
});

test("Retry re-runs the last turn; Claude tabs have no Edit or Retry", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("fix the greeting");
  await message(page).press("Enter");
  await expect(page.locator(".msg-assistant").last()).toContainText(
    "All 3 tests pass",
  );
  await page.locator(".msg-assistant").last().hover();
  await expect(
    page.locator(".msg-assistant").last().locator(".msg-actions .copy-button"),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Retry" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Edit message" })).toHaveCount(
    0,
  );

  await newLocal(page);
  await localTurn(page, "hello");
  await page.locator(".local-live:visible .msg-assistant").last().hover();
  await page.getByRole("button", { name: "Retry" }).click();
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(3);
  expect((await calls(page, "chat_rewind"))[0].args.index).toBe(0);
  expect((await calls(page, "chat_send"))[2].args.text).toBe("hello");
});

test("the context meter shows usage and turns amber past 75%", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await expect(page.locator(".context-meter")).toHaveCount(0);
  await localTurn(page, "hello");
  const meter = page.locator(".context-meter");
  await expect(meter).toHaveAttribute("title", "1.5k / 32.8k tokens");
  await expect(meter).not.toHaveClass(/amber/);
  await page.evaluate(() => ((window as any).__test.contextTokens = 26000));
  await localTurn(page, "again");
  await expect(meter).toHaveClass(/amber/);
  await expect(meter).toHaveAttribute("title", "26k / 32.8k tokens");
  await meter.click();
  await page.getByRole("button", { name: "Compact conversation" }).click();
  await expect
    .poll(async () => (await calls(page, "chat_compact")).length)
    .toBe(1);
});

test("code blocks and diffs are syntax highlighted", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await message(page).fill("hi");
  await message(page).press("Enter");
  await expect(page.locator(".md-code code.hl .hljs-keyword")).toHaveText(
    "const",
  );
  await expect(page.locator(".md-code code.hl .hljs-number")).toHaveText("1");
  await page.locator(".change-row button").first().click();
  await expect(
    page.locator(".diff-add code.hl .hljs-keyword").first(),
  ).toHaveText("export");
});

test("markdown links open in the system browser", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await message(page).fill("hi");
  await message(page).press("Enter");
  const link = page.locator(".md a", { hasText: "the docs" });
  await expect(link).not.toHaveAttribute("target", /.+/);
  await link.click();
  expect((await calls(page, "open_url"))[0].args.url).toBe(
    "https://example.com/docs",
  );
  await expect(page).toHaveURL(/127\.0\.0\.1/);
});

test("the workspace reopens saved tabs and viewers, and saves changes", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    (window as any).__test.workspaceState = {
      version: 1,
      tabs: [
        { kind: "Claude" },
        { kind: "Local", conversation: "old-1", title: "Earlier chat" },
      ],
      active: 1,
      viewers: [{ path: "beta.ts", diff: false }],
      activeViewer: -1,
    };
  });
  await page.goto("/");
  await expect(
    page.locator(".agent-tab").getByText("Earlier chat", { exact: true }),
  ).toBeVisible();
  await expect(page.locator(".document-tab")).toContainText("beta.ts");
  await expect(page.locator(".bubble")).toHaveText("How do lifetimes work?");
  expect((await calls(page, "workspace_state_get"))[0].args.path).toBe(
    "/tmp/sample",
  );
  const resumes = await calls(page, "chat_resume");
  expect(resumes.some((c) => c.args.id === "old-1")).toBe(true);
  // Changes are saved (debounced) with the conversation ids.
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  await expect
    .poll(async () => {
      const saved = (await calls(page, "workspace_state_set")).at(-1)?.args;
      return saved?.state.tabs.map((t: any) => t.kind).join(",");
    })
    .toBe("Claude,Local,Codex");
  const saved = (await calls(page, "workspace_state_set")).at(-1).args;
  expect(saved.path).toBe("/tmp/sample");
  expect(saved.state.tabs[1]).toMatchObject({ conversation: "old-1" });
  expect(saved.state.active).toBe(2);
  expect(saved.state.viewers).toEqual([{ path: "beta.ts", diff: false }]);
});

test("recent folders open in one click from the welcome screen and menu", async ({
  page,
}) => {
  await mockDesktop(page, false);
  await page.goto("/");
  await page.getByRole("button", { name: /wallet/ }).click();
  await expect(page.locator(".folder-label")).toContainText("wallet");
  expect((await calls(page, "open_path"))[0].args.path).toBe("/tmp/wallet");
  await page.locator(".workspace-button").click();
  await page.getByRole("menuitem", { name: /coinswap/ }).click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Switch project" })
    .click();
  await expect(page.locator(".folder-label")).toContainText("coinswap");
  expect((await calls(page, "workspace_state_get")).at(-1).args.path).toBe(
    "/tmp/coinswap",
  );
});

test("fs-changed refreshes git status and the changed directory", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.locator(".folder-label")).toBeVisible();
  await page.locator(".tree-row").filter({ hasText: "src" }).click();
  await expect(
    page.locator(".tree-row").filter({ hasText: "main.rs" }),
  ).toBeVisible();
  await expect
    .poll(async () => (await calls(page, "git_status")).length)
    .toBeGreaterThan(0);
  const before = (await calls(page, "git_status")).length;
  const lists = (await calls(page, "list_files")).filter(
    (c) => c.args.path === "src",
  ).length;
  await page.evaluate(() =>
    (window as any).__test.emit("fs-changed", {
      paths: ["src/new.rs"],
      git: false,
    }),
  );
  await expect
    .poll(async () => (await calls(page, "git_status")).length)
    .toBeGreaterThan(before);
  await expect
    .poll(
      async () =>
        (await calls(page, "list_files")).filter((c) => c.args.path === "src")
          .length,
    )
    .toBe(lists + 1);
});

test("an unfocused window gets a notification when a turn ends", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    document.hasFocus = () => false;
  });
  await page.goto("/");
  await newLocal(page);
  await message(page).fill("hello");
  await message(page).press("Enter");
  await expect.poll(async () => (await calls(page, "notify")).length).toBe(1);
  expect((await calls(page, "notify"))[0].args).toMatchObject({
    title: "Local 1",
    body: expect.stringContaining("Needs approval: Bash"),
  });
  await page.getByRole("button", { name: "Allow" }).click();
  await expect.poll(async () => (await calls(page, "notify")).length).toBe(2);
  expect((await calls(page, "notify"))[1].args).toEqual({
    title: "Local 1",
    body: "Done.",
  });
});

test("no notification while the window has focus", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    document.hasFocus = () => true;
  });
  await page.goto("/");
  await newLocal(page);
  await localTurn(page, "hello");
  expect(await calls(page, "notify")).toHaveLength(0);
});

test("files touched by agents get dots, and ⚠ when two agents touched one", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const row = page.locator(".change-row").filter({ hasText: "alpha.ts" });
  await message(page).fill("touch alpha.ts");
  await message(page).press("Enter");
  await expect(row.locator(".touch-dot.claude")).toHaveCount(1);
  await expect(row.locator(".touch-warn")).toHaveCount(0);
  await expect(page.locator(".touch-status")).toContainText(
    "1 file touched by agents",
  );
  await newLocal(page);
  await message(page).fill("touch alpha.ts");
  await message(page).press("Enter");
  await expect(row.locator(".touch-dot")).toHaveCount(2);
  await expect(row.locator(".touch-dot.local")).toHaveCount(1);
  await expect(row.locator(".touch-warn")).toBeVisible();
  await expect(row.locator(".touch-marks")).toHaveAttribute(
    "title",
    "Edited by 2 agents: Claude 1, Local 1",
  );
  await expect(page.locator(".touch-status")).toContainText("⚠ 1 shared");
});

test("a background subagent's two results update one block", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("run a background subagent");
  await message(page).press("Enter");
  const block = page.locator(".tool-row.subagent");
  await expect(block).toHaveCount(1);
  await expect(block.locator(".tool-dot")).toHaveClass(/tool-running/);
  await expect(block).toContainText("Running");
  // The turn ends after the real result; finished work folds away.
  await expect(page.locator(".turn-footer")).toBeVisible();
  await expandWork(page);
  await expect(block).toContainText("Done");
  await expect(block).toHaveCount(1);
  await block.locator(".tool-toggle").first().click();
  await expect(block.locator(".subagent-calls .tool-row")).toHaveCount(2);
  await expect(page.locator(".turn-footer")).toBeVisible();
  await expect(block).toContainText("Done");
});

test("restore opens only the selected chat and pages back without losing turns", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const w = window as any;
    w.__test.workspaceState = {
      version: 1,
      tabs: [
        { kind: "Local", conversation: "old-1", title: "Earlier chat" },
        {
          kind: "Local",
          conversation: "later",
          title: "Second chat",
          touched: ["beta.ts"],
        },
      ],
      active: 0,
      viewers: [],
      activeViewer: -1,
    };
    localStorage.setItem("levity.layout", JSON.stringify({ terminal: false }));
    const api = w.__TAURI_INTERNALS__;
    const invoke = api.invoke;
    api.invoke = async (command: string, args: any) => {
      const result = await invoke(command, args);
      if (command === "chat_resume" && args.id === "old-1")
        result.items = Array.from({ length: 30 }, (_, n) => ({
          type: "user",
          text: "Turn " + n,
        }));
      return result;
    };
  });
  await page.goto("/");
  const bubbles = page.locator(".bubble");
  await expect(bubbles).toHaveCount(12);
  expect((await calls(page, "chat_resume")).map((c) => c.args.id)).toEqual([
    "old-1",
  ]);
  expect(await calls(page, "terminal_open")).toHaveLength(0);
  const earlier = page.getByRole("button", { name: "Show earlier messages" });
  await earlier.click();
  await expect(bubbles).toHaveCount(24);
  await earlier.click();
  await expect(bubbles).toHaveText(
    Array.from({ length: 30 }, (_, n) => "Turn " + n),
  );
  await expect(earlier).toHaveCount(0);
  const tabs = page.locator(".agent-tab");
  await tabs.last().click();
  await expect(bubbles).toHaveText("How do lifetimes work?");
  await tabs.first().click();
  await expect(bubbles).toHaveCount(30);
  expect((await calls(page, "chat_resume")).map((c) => c.args.id)).toEqual([
    "old-1",
    "later",
  ]);
  expect(await calls(page, "chat_close")).toHaveLength(0);
  await page.getByRole("button", { name: "Show terminal" }).click();
  await expect
    .poll(async () => (await calls(page, "terminal_open")).length)
    .toBe(1);
  await page.getByRole("button", { name: "Hide terminal" }).click();
  expect(await calls(page, "terminal_close")).toHaveLength(0);
});
