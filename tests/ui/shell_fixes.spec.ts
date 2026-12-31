import { test, expect, type Page } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

/** The props main.tsx passes to a chat panel, whatever the panel does with them. */
const chatProps = `(index) => {
  const el = document.querySelectorAll(".local-live")[index];
  const key = Object.keys(el).find((k) => k.startsWith("__reactProps$"));
  return el[key].children.props;
}`;
const reportState = (page: Page, state: string, index = 0) =>
  page.evaluate(`(${chatProps})(${index}).onState(${JSON.stringify(state)})`);
/** Extra backend behaviour on top of the shared mock: \`__test.on[command]\`. */
const wrapBackend = (page: Page) =>
  page.addInitScript(() => {
    const w = window as any;
    const invoke = w.__TAURI_INTERNALS__.invoke;
    w.__test.on = {};
    w.__TAURI_INTERNALS__.invoke = async (command: string, args: any) => {
      const own = w.__test.on[command];
      if (!own) return invoke(command, args);
      w.__test.calls.push({ command, args });
      return own(args);
    };
  });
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
const dialog = (page: Page) => page.getByRole("alertdialog");

test("closing a project's last terminal leaves other projects' terminals running", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const opened = async () => (await calls(page, "terminal_open")).length;
  await expect.poll(opened).toBe(1);
  await openWallet(page);
  await expect.poll(opened).toBe(2);
  await page.getByRole("button", { name: "New terminal", exact: true }).click();
  await expect.poll(opened).toBe(3);

  const tabs = page.locator(".terminal-tab");
  const closeLast = async () => {
    await tabs.last().getByRole("button", { name: "Close terminal" }).click();
    await dialog(page)
      .getByRole("button", { name: "Close terminal", exact: true })
      .click();
  };
  // The next selected terminal belongs to this project, not to the first one.
  await closeLast();
  await expect(tabs).toHaveCount(1);
  await expect(tabs).toHaveClass(/selected/);
  await expect(page.locator(".terminal-instance:visible")).toHaveCount(1);

  await closeLast();
  await expect(page.getByText("No terminal sessions open.")).toBeVisible();
  await expect
    .poll(async () =>
      (await calls(page, "terminal_close")).map((c: any) => c.args.id),
    )
    .toEqual([3, 2]);

  await page.getByRole("tab", { name: "sample" }).click();
  await expect(page.locator(".terminal-instance:visible")).toHaveCount(1);
  expect(await opened()).toBe(3);
  expect(await calls(page, "terminal_close")).toHaveLength(2);
});

test("refreshing a file with unsaved edits asks first", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.locator(".tree-row", { hasText: "alpha.ts" }).click();
  const editor = page.locator(".cm-content");
  await editor.click();
  await page.keyboard.type("KEEP_ME ");
  const refresh = page.getByRole("button", {
    name: "Refresh file",
    exact: true,
  });
  await refresh.click();
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await expect(editor).toContainText("KEEP_ME");
  expect(await calls(page, "read_file")).toHaveLength(1);
  await refresh.click();
  await dialog(page).getByRole("button", { name: "Discard & reload" }).click();
  await expect(editor).not.toContainText("KEEP_ME");
  await expect(page.locator(".editor-dirty")).toHaveCount(0);
});

test("closing a project forgets its working chats", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await openWallet(page);
  await reportState(page, "working", 1);
  const footer = page.locator(".footer-agents");
  await expect(footer).toContainText("1 working");
  await page.getByRole("button", { name: "Close wallet" }).click();
  await expect(dialog(page)).toContainText("An agent is still working");
  await dialog(page).getByRole("button", { name: "Close project" }).click();
  await expect(page.getByRole("tab", { name: "wallet" })).toHaveCount(0);
  await expect(footer).not.toContainText("working");
  await expect(footer).toContainText("1 agent session open");
});

test("Cmd+W asks before closing an agent that started working", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.locator(".chat-panel")).toBeVisible();
  await reportState(page, "working");
  await expect(page.locator(".agent-tab .state-working")).toBeVisible();
  await page.keyboard.press("Meta+w");
  await expect(dialog(page)).toContainText("The agent is still working");
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await expect(page.locator(".agent-tab")).toHaveCount(1);
});

test("closing a project or the window mentions running agent terminals", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await openWallet(page);
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "Codex in terminal" }).click();
  await expect(page.locator(".agent-live")).toContainText("running");
  await page.getByRole("button", { name: "Close wallet" }).click();
  await expect(dialog(page)).toContainText(
    "An agent terminal is still running in this project",
  );
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await page.evaluate(() =>
    (window as any).__test.emit("tauri://close-requested", null),
  );
  await expect(dialog(page)).toContainText(
    "An agent terminal is still running in this window",
  );
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await expect(page.locator(".agent-live")).toHaveCount(1);
});

test("CRLF files keep their line endings and stay clean when reloaded", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.file = "one\r\ntwo\r\n";
    t.onReadFile = () => t.file;
  });
  await page.goto("/");
  await page.locator(".tree-row", { hasText: "alpha.ts" }).click();
  const editor = page.locator(".cm-content");
  await expect(editor).toContainText("two");

  await page.evaluate(() => {
    const t = (window as any).__test;
    t.file = "one\r\nchanged on disk\r\n";
    t.emit("fs-changed", { paths: ["alpha.ts"], git: false });
  });
  await expect(editor).toContainText("changed on disk");
  await expect(page.locator(".editor-dirty")).toHaveCount(0);

  await page.locator(".cm-line").first().click();
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await page.keyboard.type("new");
  await page.locator(".editor-save").click();
  await expect(page.locator(".editor-dirty")).toHaveCount(0);
  expect((await calls(page, "write_file"))[0].args.content).toBe(
    "one\r\nnew\r\nchanged on disk\r\n",
  );
});

test("mixed line endings survive around an edit", async ({ page }) => {
  await page.goto("/");
  const result = await page.evaluate(async () => {
    const path = "/ui/files.ts";
    const { withEndings } = await import(/* @vite-ignore */ path);
    return [
      withEndings("a\nb\nNEW\nc\nd\n", "a\r\nb\nc\r\nd\r\n"),
      withEndings("a\nb", "a\nc"),
      withEndings("a\nb\nc", "a\r\nb\nc"),
      withEndings("", "a\r\nb\n"),
    ];
  });
  expect(result).toEqual([
    "a\r\nb\nNEW\r\nc\r\nd\r\n",
    "a\nb",
    "a\r\nb\nc",
    "",
  ]);
});

test("staging a hunk follows it when the file changed, or refuses", async ({
  page,
}) => {
  await mockDesktop(page);
  await wrapBackend(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    const hunk = (at: number, text: string) => ({
      header: `@@ -${at},1 +${at},1 @@`,
      oldStart: at,
      oldLines: 1,
      newStart: at,
      newLines: 1,
      lines: [{ kind: "add", text, newNo: at }],
    });
    t.hunk = hunk;
    t.hunks = [hunk(10, "mine")];
    t.on.git_file_diff = (args: any) => ({
      path: args.path,
      status: "modified",
      hunks: t.hunks,
    });
    t.on.git_stage_hunk = () => null;
  });
  await page.goto("/");
  await page.locator(".change-row button", { hasText: "alpha.ts" }).click();
  const diff = page.locator(".diff-viewer");
  await expect(diff).toContainText("mine");

  // An agent adds a hunk above while the watcher has not reported it yet.
  await page.evaluate(() => {
    const t = (window as any).__test;
    t.hunks = [t.hunk(1, "theirs"), t.hunk(12, "mine")];
  });
  await diff.getByRole("button", { name: "Stage hunk" }).click();
  await expect
    .poll(async () =>
      (await calls(page, "git_stage_hunk")).map((c: any) => c.args.hunkIndex),
    )
    .toEqual([1]);
  await expect(diff).toContainText("theirs");

  // The hunk itself changed: nothing is staged and the diff is refreshed.
  await page.evaluate(() => {
    const t = (window as any).__test;
    t.hunks = [t.hunk(1, "rewritten")];
  });
  await diff.getByRole("button", { name: "Stage hunk" }).first().click();
  await expect(page.getByRole("alert")).toContainText("nothing was staged");
  await expect(diff).toContainText("rewritten");
  expect(await calls(page, "git_stage_hunk")).toHaveLength(1);

  // Open diffs follow the watcher.
  await page.evaluate(() => {
    const t = (window as any).__test;
    t.hunks = [t.hunk(1, "from the watcher")];
    t.emit("fs-changed", { paths: ["alpha.ts"], git: false });
  });
  await expect(diff).toContainText("from the watcher");
});

test("the status poll runs once, pauses while hidden and never overlaps", async ({
  page,
}) => {
  await page.clock.install();
  await mockDesktop(page);
  await page.goto("/");
  const count = async () => (await calls(page, "git_status")).length;
  await expect(page.locator(".branch-btn")).toContainText("main");
  const start = await count();
  await page.clock.runFor(15_100);
  await expect.poll(count).toBe(start + 1);

  const setHidden = (hidden: boolean) =>
    page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", {
        configurable: true,
        value: hidden,
      });
      document.dispatchEvent(new Event("visibilitychange"));
    }, hidden);
  await setHidden(true);
  await page.clock.runFor(60_000);
  expect(await count()).toBe(start + 1);
  await setHidden(false);
  await expect.poll(count).toBe(start + 2);

  // Requests during a slow run collapse into one run afterwards.
  await page.evaluate(() => {
    const t = (window as any).__test;
    t.pending = [];
    t.onGitStatus = () => new Promise((resolve) => t.pending.push(resolve));
  });
  const refresh = page.getByRole("button", { name: "Refresh changes" });
  for (let i = 0; i < 4; i++) await refresh.click();
  expect(await count()).toBe(start + 3);
  await page.evaluate(() => (window as any).__test.pending[0]("## slow\0"));
  await expect.poll(count).toBe(start + 4);
  await page.evaluate(() => (window as any).__test.pending[1]("## last\0"));
  await expect(page.locator(".branch-btn")).toContainText("last");
  expect(await count()).toBe(start + 4);
});

test("quick open is fuzzy and works from the keyboard", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("sample");
  await page.keyboard.press("Meta+p");
  const input = page.getByRole("textbox", { name: "Find a file" });
  const selected = page.locator(".quick-modal button.selected");
  await input.fill("srcmn");
  await expect(selected).toHaveText("src/main.rs");
  await input.fill("");
  await expect(selected).toHaveText("alpha.ts");
  await input.press("ArrowDown");
  await expect(selected).toHaveText("beta.ts");
  await input.press("ArrowUp");
  await input.press("ArrowUp");
  await expect(selected).toHaveText("src/main.rs");
  await input.press("Enter");
  await expect(page.locator(".quick-modal")).toHaveCount(0);
  await expect(page.locator(".viewer")).toContainText("// src/main.rs");
  // Escape closes only quick open, not the file behind it.
  await page.keyboard.press("Meta+p");
  await input.press("Escape");
  await expect(page.locator(".quick-modal")).toHaveCount(0);
  await expect(page.locator(".viewer")).toBeVisible();
});

test("Cmd+number picks from the current project's tabs", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("sample");
  await page.keyboard.press("Meta+n");
  await expect(page.locator(".agent-tab")).toHaveCount(2);
  await openWallet(page);
  await page.keyboard.press("Meta+n");
  await expect(page.locator(".agent-tab")).toHaveCount(2);
  await expect(page.locator(".agent-tab").nth(1)).toHaveClass(/selected/);
  await page.keyboard.press("Meta+1");
  await expect(page.locator(".agent-tab").nth(0)).toHaveClass(/selected/);
  await page.keyboard.press("Meta+2");
  await expect(page.locator(".agent-tab").nth(1)).toHaveClass(/selected/);
});

test("typing keeps chat panel props stable, and the commit box is on its own", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.locator(".tree-row", { hasText: "alpha.ts" }).click();
  await page.locator(".cm-content").click();
  await page.keyboard.type("a");
  const remember = () =>
    page.evaluate(`window.__before = (${chatProps})(0); undefined`);
  const changed = () =>
    page.evaluate(`(() => {
      const now = (${chatProps})(0);
      return {
        rendered: now !== window.__before,
        props: Object.keys(now).filter((k) => now[k] !== window.__before[k]),
      };
    })()`);
  await remember();
  await page.keyboard.type("bc");
  expect(await changed()).toEqual({ rendered: true, props: [] });

  await remember();
  const commit = page.getByRole("textbox", { name: "COMMIT MESSAGE" });
  await commit.fill("Keep this message");
  expect(await changed()).toEqual({ rendered: false, props: [] });
  await expect(
    page.getByRole("button", { name: /Commit all changes/ }),
  ).toBeEnabled();
  // The message outlives a hidden panel.
  await page.getByRole("button", { name: "Hide Changes" }).click();
  await expect(commit).toHaveCount(0);
  await page.getByRole("button", { name: "Show Changes" }).click();
  await expect(commit).toHaveValue("Keep this message");
});

test("background agents get a calm dot, a footer count and a close warning", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await mockDesktop(page);
  await page.goto("/");
  await openWallet(page);
  await reportState(page, "background", 1);
  const dot = page.locator(".agent-tab .agent-dot.state-background");
  await expect(dot).toBeVisible();
  await expect(dot).toHaveCSS("animation-name", "none");
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await expect(dot).toHaveCSS("animation-name", "pulse-dot");
  await expect(
    page.locator(".project-tab .project-working-dot.state-background"),
  ).toBeVisible();
  await expect(page.locator(".footer-agents")).toContainText("1 in background");
  await expect(page.locator(".footer-agents")).not.toContainText("working");

  const warning = /background agents are still running/i;
  await page.keyboard.press("Meta+w");
  await expect(dialog(page)).toContainText(warning);
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Close wallet" }).click();
  await expect(dialog(page)).toContainText(warning);
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await page.evaluate(() =>
    (window as any).__test.emit("tauri://close-requested", null),
  );
  await expect(dialog(page)).toContainText(warning);
});

test("session sidebar and top tabs share the same open projects", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  const nav = page.getByRole("navigation", { name: "Project sessions" });
  await nav.getByRole("button", { name: "New", exact: true }).click();
  const sessions = nav.locator(".session-link");
  await expect(sessions).toHaveCount(2);
  await sessions.first().click();
  await openWallet(page);
  // The sessions of every open project stay in view, and a click goes there.
  await expect(sessions).toHaveCount(3);
  await expect(sessions.last()).toHaveAttribute("aria-current", "true");
  await sessions.first().click();
  await expect(page.getByRole("tab", { name: "sample" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(sessions.first()).toHaveAttribute("aria-current", "true");
  await expect(page.getByRole("tab", { name: "wallet" })).toBeVisible();
});
