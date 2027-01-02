import { test, expect } from "@playwright/test";
import { mockDesktop, calls } from "./mock";
test("native project picker is invoked and cancellation preserves the workspace", async ({
  page,
}) => {
  await mockDesktop(page, false);
  await page.goto("/");
  await page.getByRole("button", { name: "Open your project" }).click();
  await expect(page.locator(".folder-label")).toContainText("sample");
  expect((await calls(page, "pick_folder")).length).toBe(1);
  expect((await calls(page, "open_path"))[0].args.path).toBe("/tmp/sample");
  await page.locator(".workspace-button").click();
  await page.getByRole("menuitem", { name: "Open folder…" }).click();
  await page
    .getByRole("alertdialog", { name: "Switch project?" })
    .getByRole("button", { name: "Cancel" })
    .click();
  expect((await calls(page, "open_path")).length).toBe(1);
});
test("terminal close cancels and confirms, kills the correct session, and supports closing the last tab", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect
    .poll(async () => (await calls(page, "terminal_open")).length)
    .toBe(1);
  await page.getByRole("button", { name: "New terminal", exact: true }).click();
  await expect
    .poll(async () => (await calls(page, "terminal_open")).length)
    .toBe(2);
  const tabs = page.locator(".terminal-tab");
  await expect(tabs).toHaveCount(2);
  await tabs.last().getByRole("button", { name: "Close terminal" }).click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Cancel" })
    .click();
  await expect(tabs).toHaveCount(2);
  expect(await calls(page, "terminal_close")).toHaveLength(0);
  await tabs.last().getByRole("button", { name: "Close terminal" }).click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Close terminal", exact: true })
    .click();
  await expect(tabs).toHaveCount(1);
  await expect
    .poll(async () => (await calls(page, "terminal_close"))[0]?.args.id)
    .toBe(2);
  await tabs.first().getByRole("button", { name: "Close terminal" }).click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Close terminal", exact: true })
    .click();
  await expect(tabs).toHaveCount(0);
  await expect(page.getByText("No terminal sessions open.")).toBeVisible();
});
test("files get separate tabs and opening them preserves the agent chat", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const claude = page.locator(".local-live").first();
  await expect(claude.locator(".chat-panel")).toBeVisible();
  await page.locator(".tree-row").filter({ hasText: "alpha.ts" }).click();
  await expect(page.locator(".document-tab")).toHaveCount(1);
  await expect(page.locator(".viewer")).toContainText("// alpha.ts");
  await expect(claude).toBeHidden();
  await page.locator(".tree-row").filter({ hasText: "beta.ts" }).click();
  await expect(page.locator(".document-tab")).toHaveCount(2);
  await page.getByRole("button", { name: "Claude 1", exact: true }).click();
  await expect(claude).toBeVisible();
  await page.locator(".tree-row").filter({ hasText: "alpha.ts" }).click();
  await expect(page.locator(".document-tab")).toHaveCount(2);
  await page.keyboard.press("Meta+w");
  await expect(page.locator(".document-tab")).toHaveCount(1);
  await page.getByRole("button", { name: "Claude 1", exact: true }).click();
  await expect(claude).toBeVisible();
  expect(await calls(page, "chat_close")).toHaveLength(0);
});
test("terminal-mode agents launch independent CLIs and close only after confirmation", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "Codex in terminal" }).click();
  await expect
    .poll(async () =>
      (await calls(page, "terminal_open")).some((c) => c.args.kind === "codex"),
    )
    .toBe(true);
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "Claude in terminal" }).click();
  await expect(page.locator(".agent-live")).toHaveCount(2);
  await page
    .locator(".agent-tab")
    .filter({ has: page.getByRole("button", { name: /Codex 1/ }) })
    .getByRole("button", { name: "Close agent tab" })
    .click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Close session" })
    .click();
  await expect(page.locator(".agent-live")).toHaveCount(1);
  await expect
    .poll(async () => (await calls(page, "terminal_close")).length)
    .toBe(1);
});
test("terminal keyboard input, exit state and restart are connected", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const input = page.locator(".terminal-panel .xterm-helper-textarea");
  await input.focus();
  await input.pressSequentially("echo hello");
  await input.press("Enter");
  await expect
    .poll(async () =>
      (await calls(page, "terminal_write")).map((c) => c.args.data).join(""),
    )
    .toContain("echo hello\r");
  await page.evaluate(() =>
    (window as any).__test.emit("pty-exit", { id: 1, code: 0 }),
  );
  await expect(
    page.getByRole("button", { name: "Restart shell" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Restart shell" }).click();
  await expect
    .poll(async () => (await calls(page, "terminal_open")).length)
    .toBe(2);
});
test("git controls stage, unstage, commit and sync through IPC", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "Stage file", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Unstage file", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Unstage file", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Stage file", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Stage file", exact: true }).click();
  await page
    .getByRole("textbox", { name: "COMMIT MESSAGE" })
    .fill("Test change");
  await page.getByRole("button", { name: /Commit changes/ }).click();
  await page.getByRole("button", { name: "Pull", exact: true }).click();
  await page.getByRole("button", { name: "Push", exact: true }).click();
  expect((await calls(page, "git_action")).map((c) => c.args.action)).toEqual([
    "stage",
    "unstage",
    "stage",
    "commit",
    "pull",
    "push",
  ]);
});

test("a late shell startup leaves the keyboard in the chat", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const w = window as any;
    const api = w.__TAURI_INTERNALS__;
    const invoke = api.invoke;
    api.invoke = async (command: string, args: any) => {
      if (command === "terminal_open")
        await new Promise<void>((resolve) => (w.__test.startShell = resolve));
      return invoke(command, args);
    };
  });
  await page.goto("/");
  await page.waitForFunction(() => Boolean((window as any).__test.startShell));
  const box = page.getByRole("textbox", { name: "Message", exact: true });
  await box.fill("stuck");
  await page.evaluate(() => (window as any).__test.startShell());
  await expect
    .poll(async () => (await calls(page, "terminal_resize")).length)
    .toBeGreaterThan(0);
  await expect(box).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator(".chat-working")).toBeVisible();
  expect(await calls(page, "terminal_write")).toHaveLength(0);
});

test("hiding terminals preserves their processes and shell control keys reach the shell", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect
    .poll(async () => (await calls(page, "terminal_open")).length)
    .toBe(1);
  await page.getByRole("button", { name: "Hide terminal" }).click();
  await page.getByRole("button", { name: "Show terminal" }).click();
  expect(await calls(page, "terminal_close")).toHaveLength(0);
  expect(await calls(page, "terminal_open")).toHaveLength(1);
  await expect(
    page.locator(".terminal-panel .xterm-helper-textarea"),
  ).toBeFocused();
  await page.keyboard.press("Control+p");
  await expect
    .poll(async () =>
      (await calls(page, "terminal_write")).map((c) => c.args.data).join(""),
    )
    .toContain("\x10");
  await expect(page.getByRole("textbox", { name: "Find a file" })).toHaveCount(
    0,
  );
});

test("quick open, file refresh and external editor controls are connected", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("sample");
  await page.keyboard.press("Meta+p");
  await page.getByRole("textbox", { name: "Find a file" }).fill("beta");
  await page
    .locator(".quick-modal")
    .getByRole("button", { name: "beta.ts", exact: true })
    .click();
  await expect(page.locator(".viewer")).toContainText("// beta.ts");
  await page.getByRole("button", { name: "Refresh file", exact: true }).click();
  await expect
    .poll(async () => (await calls(page, "read_file")).length)
    .toBe(2);
  await page.getByRole("button", { name: "Open in external editor" }).click();
  expect((await calls(page, "open_in_editor"))[0].args.path).toBe("beta.ts");
});

test("picker errors are shown and can be dismissed without changing the project", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.evaluate(() => ((window as any).__test.failPick = true));
  await page.locator(".workspace-button").click();
  await page.getByRole("menuitem", { name: "Open folder…" }).click();
  await expect(page.getByRole("alert")).toContainText("Picker unavailable");
  await page.getByRole("button", { name: "Dismiss error" }).click();
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(await calls(page, "open_path")).toHaveLength(0);
});

test("with nothing staged, commit offers to commit all changes", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const commit = page.getByRole("button", { name: /Commit all changes/ });
  await expect(commit).toBeDisabled();
  await page
    .getByRole("textbox", { name: "COMMIT MESSAGE" })
    .fill("Fix the Tor bundle URL");
  await expect(commit).toBeEnabled();
  await commit.click();
  expect(
    (await calls(page, "git_action")).map((c) => [
      c.args.action,
      c.args.message,
    ]),
  ).toEqual([["commit", "Fix the Tor bundle URL"]]);
});
