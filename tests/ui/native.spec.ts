import { test, expect, type Page } from "@playwright/test";
import { mockDesktop, calls, expandWork } from "./mock";

const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });

async function newLocal(page: Page) {
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: /^New Local/ }).click();
  await expect(message(page)).toBeEnabled();
}

/** Paste a generated PNG of the given size into the composer. */
async function pasteImage(page: Page, width = 40, height = 30) {
  await message(page).focus();
  await page.evaluate(
    async ({ width, height }) => {
      const canvas = document.createElement("canvas");
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext("2d")!;
      ctx.fillStyle = "#4a7";
      ctx.fillRect(0, 0, width, height);
      const blob: Blob = await new Promise((r) =>
        canvas.toBlob((b) => r(b!), "image/png"),
      );
      const data = new DataTransfer();
      data.items.add(new File([blob], "shot.png", { type: "image/png" }));
      const event = new ClipboardEvent("paste", {
        clipboardData: data,
        bubbles: true,
        cancelable: true,
      });
      document.activeElement!.dispatchEvent(event);
    },
    { width, height },
  );
}

test("a Claude tab is a native chat that streams tools, and can open the CLI", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const panel = page.locator(".local-live").first();
  await expect(panel.locator(".chat-head")).toContainText("Claude Code");
  await expect(page.locator(".chat-area .xterm")).toHaveCount(0);
  await expect(page.getByLabel("Claude model")).toHaveValue("");
  await page.getByLabel("Claude model").selectOption("sonnet");
  await message(page).fill("fix the greeting");
  await message(page).press("Enter");
  await expect(page.locator(".msg-assistant").last()).toContainText(
    "All 3 tests pass",
  );
  const start = (await calls(page, "chat_start"))[0].args.config;
  expect(start).toMatchObject({
    agent: "claude",
    provider: "claude",
    model: "sonnet",
    think: false,
  });
  // Consecutive tool calls are grouped compact rows.
  await expect(page.locator(".msg-assistant").last()).toContainText("Fixed.");
  await expandWork(page);
  const rows = page.locator(".tool-group .tool-row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("Read");
  await expect(rows.nth(0)).toContainText("src/main.rs");
  await expect(rows.nth(1)).toContainText("+2");
  await expect(rows.nth(1)).toContainText("−1");
  await expect(rows.nth(2)).toContainText("cargo test");
  await expect(rows.locator(".tool-dot.tool-ok")).toHaveCount(3);
  await rows.nth(2).locator(".tool-toggle").click();
  await expect(rows.nth(2).locator(".tool-output")).toContainText("3 passed");
  await rows.nth(1).locator(".tool-toggle").click();
  await expect(rows.nth(1).locator(".mini-add")).toHaveCount(2);
  await expect(rows.nth(1).locator(".mini-del")).toHaveCount(1);
  await expect(page.locator(".md-code-head")).toContainText("rust");
  await expect(page.locator(".turn-footer")).toContainText("18.8k tokens");
  await expect(page.locator(".turn-footer")).toContainText("14.3s");

  await page.getByRole("button", { name: "Open in terminal" }).click();
  await expect
    .poll(async () =>
      (await calls(page, "terminal_open")).some(
        (c) => c.args.kind === "claude",
      ),
    )
    .toBe(true);
  await expect(page.locator(".agent-live")).toBeVisible();
  // The chat tab survives next to the terminal tab.
  await page.locator(".agent-tab").getByText("fix the greeting").click();
  await expect(panel).toBeVisible();
  expect(await calls(page, "chat_close")).toHaveLength(0);
});

test("the + menu creates native Codex chats", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await expect(page.getByRole("button", { name: "New Claude" })).toBeVisible();
  await page.getByRole("button", { name: "New Codex" }).click();
  await expect(page.locator(".chat-head").last()).toContainText("Codex");
  await expect(page.getByLabel("Codex model")).toBeVisible();
  await message(page).fill("hi");
  await message(page).press("Enter");
  await expect(page.locator(".turn-footer")).toBeVisible();
  expect((await calls(page, "chat_start"))[0].args.config).toMatchObject({
    agent: "codex",
  });
  expect(await calls(page, "terminal_open")).toHaveLength(1); // shell only
});

test("pasted and picked images show thumbnails and are sent as base64", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(message(page)).toBeEnabled();
  await pasteImage(page);
  await expect(page.locator(".composer .thumb")).toHaveCount(1);
  await page.getByLabel("Image files").setInputFiles({
    name: "tiny.png",
    mimeType: "image/png",
    buffer: Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
      "base64",
    ),
  });
  await expect(page.locator(".composer .thumb")).toHaveCount(2);
  await page.getByRole("button", { name: "Remove tiny.png" }).click();
  await expect(page.locator(".composer .thumb")).toHaveCount(1);
  await message(page).fill("what is this?");
  await message(page).press("Enter");
  await expect(page.locator(".composer .thumb")).toHaveCount(0);
  await expect(page.locator(".bubble .thumb")).toHaveCount(1);
  const send = (await calls(page, "chat_send"))[0].args;
  expect(send.text).toBe("what is this?");
  expect(send.images).toHaveLength(1);
  expect(send.images[0]).toMatchObject({ mime: "image/png", name: "shot.png" });
  expect(send.images[0].data.startsWith("data:")).toBe(false);
  expect(send.images[0].data.length).toBeGreaterThan(20);
  // Click to enlarge.
  await page.locator(".bubble .thumb-image").click();
  await expect(page.locator(".lightbox img")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.locator(".lightbox")).toHaveCount(0);
});

test("very large images are downscaled before sending", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(message(page)).toBeEnabled();
  await pasteImage(page, 3200, 1000);
  await expect(page.locator(".composer .thumb")).toHaveCount(1);
  await message(page).press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_send")).length)
    .toBe(1);
  const width = await page.evaluate(async () => {
    const image = (window as any).__test.calls.find(
      (c: any) => c.command === "chat_send",
    ).args.images[0];
    const img = new Image();
    img.src = `data:${image.mime};base64,${image.data}`;
    await img.decode();
    return Math.max(img.naturalWidth, img.naturalHeight);
  });
  expect(width).toBe(1568);
});

test("a local model without vision warns on attach", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  await page.getByLabel("Model", { exact: true }).click();
  await page.getByRole("option", { name: /Llama-3.2-3B/ }).click();
  await expect(page.getByRole("button", { name: "Attach images" })).toHaveClass(
    /warn/,
  );
  await pasteImage(page);
  await expect(page.locator(".vision-warning")).toBeVisible();
  await page.getByLabel("Model", { exact: true }).click();
  await expect(page.getByRole("option", { name: /Qwen3.5/ })).toContainText(
    "vision",
  );
  await page.getByRole("option", { name: /Qwen3.5/ }).click();
  await expect(page.locator(".vision-warning")).toHaveCount(0);
});

test("Think toggle goes into chat_start and chat_update", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  const think = page.getByRole("button", { name: "Think" });
  await expect(think).toHaveAttribute("aria-pressed", "false");
  await think.click();
  await expect(think).toHaveAttribute("aria-pressed", "true");
  await message(page).fill("something long");
  await message(page).press("Enter");
  await expect
    .poll(async () => (await calls(page, "chat_start")).at(-1)?.args.config)
    .toMatchObject({ agent: "local", think: true });
  await think.click();
  await expect
    .poll(async () => (await calls(page, "chat_update")).at(-1)?.args.config)
    .toMatchObject({ think: false });
});

test("memory shows model size before load and footprint after", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await newLocal(page);
  const pill = page.getByLabel("Model", { exact: true });
  await expect(pill).toContainText("Stopped · 5.9 GB");
  await pill.click();
  await page.getByRole("option", { name: /Llama-3.2-3B/ }).click();
  await expect(pill).toContainText("Loading… · 2.0 GB");
  await expect(pill).toContainText("Ready · 5.9 GB");
});

test("clicking a change opens a diff with gutters and colored lines", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.locator(".change-row button").first().click();
  const view = page.locator(".diff-viewer");
  await expect(view.locator(".diff-badge")).toHaveText("Modified");
  await expect(view.locator(".diff-hunk-header")).toContainText(
    "@@ -1,4 +1,5 @@",
  );
  // Before on the left and after on the right, each with its own numbers.
  const last = view.locator(".diff-split-row").last().locator(".diff-no");
  await expect(last).toHaveText(["4", "5"]);
  await view.getByRole("button", { name: "Unified" }).click();
  await expect(view.locator(".diff-add")).toHaveCount(2);
  await expect(view.locator(".diff-del")).toHaveCount(1);
  const del = view.locator(".diff-del").first();
  await expect(del.locator(".diff-no").first()).toHaveText("2");
  await expect(del.locator(".diff-no").nth(1)).toHaveText("");
  const add = view.locator(".diff-add").last();
  await expect(add.locator(".diff-no").nth(1)).toHaveText("3");
  const color = await view
    .locator(".diff-add")
    .first()
    .evaluate((el) => getComputedStyle(el).backgroundColor);
  expect(color).not.toBe("rgba(0, 0, 0, 0)");
  expect((await calls(page, "git_file_diff"))[0].args).toEqual({
    path: "alpha.ts",
    staged: false,
    projectPath: "/tmp/sample",
  });
  await expect(view.getByRole("button", { name: "Split" })).toHaveCount(1);
  await view.getByRole("button", { name: "Stage", exact: true }).click();
  await expect
    .poll(async () => (await calls(page, "git_file_diff")).at(-1)?.args)
    .toEqual({ path: "alpha.ts", staged: true, projectPath: "/tmp/sample" });
  expect((await calls(page, "git_action"))[0].args).toMatchObject({
    action: "stage",
    path: "alpha.ts",
  });
  await expect(
    view.getByRole("button", { name: "Unstage", exact: true }),
  ).toBeVisible();
});

test("an untracked file shows as all added", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => ((window as any).__test.untracked = true));
  await page.goto("/");
  await page
    .locator(".change-row button")
    .filter({ hasText: "new.ts" })
    .click();
  const view = page.locator(".diff-viewer");
  await expect(view.locator(".diff-badge")).toHaveText("Untracked");
  await expect(view.locator(".diff-add")).toHaveCount(3);
  await expect(view.locator(".diff-del, .diff-context")).toHaveCount(0);
  expect(await calls(page, "read_file")).toHaveLength(0);
});

test("diff and file errors stay inside the viewer", async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => ((window as any).__test.diffFails = true));
  await page.goto("/");
  await page.locator(".change-row button").first().click();
  await expect(page.locator(".viewer-message.error")).toContainText(
    "git exploded",
  );
  await expect(page.locator(".error-banner")).toHaveCount(0);
});

test("history rows show the agent and reopen Claude chats as Claude tabs", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() =>
    (window as any).__test.history.unshift({
      id: "claude-1",
      title: "Refactor the parser",
      model: "opus",
      updatedAt: Date.now(),
      agent: "claude",
    }),
  );
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "Reopen chat…" }).click();
  const row = page.locator(".history-row").first();
  await expect(row).toContainText("Claude");
  await expect(page.locator(".history-row").nth(1)).toContainText("Local");
  await row.getByRole("button", { name: /^Refactor the parser/ }).click();
  await expect(page.locator(".agent-tab.selected .agent-dot")).toHaveClass(
    /claude/,
  );
  expect((await calls(page, "chat_start")).at(-1).args).toMatchObject({
    resume: "claude-1",
  });
});

test("the diff marks only the changed words within a line", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => ((window as any).__test.tor = true));
  await page.goto("/");
  await page
    .locator(".change-row button")
    .filter({ hasText: "tor.sh" })
    .click();
  const view = page.locator(".diff-viewer");
  await expect(view.locator(".diff-del")).toHaveCount(1);
  const del = view.locator(".diff-del .diff-word");
  const add = view.locator(".diff-add .diff-word");
  await expect(del).toHaveText(["dist"]);
  await expect(add).toHaveCount(2);
  await expect(add.first()).toHaveText("archive");
  await expect(add.nth(1)).toHaveText(/^\/?tor-package-archive\/?$/);
});
