import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const calls = (page: Page, command: string) =>
  page.evaluate(
    (cmd) =>
      (window as any).__test.calls.filter((c: any) => c.command === cmd),
    command,
  );

test("two projects with identical filenames isolate viewers and reject delayed/stale reads", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.pickFolderResult = "/tmp/wallet";
    t.pendingReads = [] as {
      args: any;
      resolve: (value: string) => void;
    }[];
    t.onListFiles = (args: any) =>
      args.path
        ? []
        : [{ name: "README.md", path: "README.md", directory: false }];
    t.onReadFile = (args: any) => {
      if (args.projectPath === "/tmp/sample" && args.path === "README.md") {
        return new Promise<string>((resolve) => {
          t.pendingReads.push({ args, resolve });
        });
      }
      if (args.projectPath === "/tmp/wallet" && args.path === "README.md") {
        return "# Wallet Project\ninitial wallet content\n";
      }
      return `// ${args.projectPath}/${args.path}`;
    };
  });
  await page.goto("/");

  // Start a delayed read of README.md in project A (/tmp/sample).
  await page.locator(".tree-row", { hasText: "README.md" }).click();
  await expect
    .poll(() => page.evaluate(() => (window as any).__test.pendingReads.length))
    .toBe(1);

  // Open project B (/tmp/wallet) in a new project tab and open its README.md.
  await page.getByRole("button", { name: "Open another project in a new tab" }).click();
  await expect(page.getByRole("tab", { name: "wallet" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await page.locator(".tree-row", { hasText: "README.md" }).click();
  const editor = page.locator(".cm-content");
  await expect(editor).toContainText("# Wallet Project");

  // Make a dirty edit in project B's README.md.
  await editor.click();
  await page.keyboard.type("DIRTY_WALLET_EDIT ");
  await expect(page.locator(".editor-dirty")).toBeVisible();

  // Now resolve project A's delayed read AND trigger a watcher event on README.md.
  await page.evaluate(() => {
    const t = (window as any).__test;
    t.pendingReads[0].resolve("# Sample Project\nfrom project A\n");
    t.emit("fs-changed", { paths: ["README.md"], git: false });
  });

  // Project B's active viewer and dirty draft must remain completely untouched.
  await expect(editor).toContainText("DIRTY_WALLET_EDIT");
  await expect(editor).toContainText("# Wallet Project");
  await expect(editor).not.toContainText("# Sample Project");

  // Switching back to project A shows project A's independent README.md tab.
  await page.getByRole("tab", { name: "sample" }).click();
  await page.locator(".document-tab button", { hasText: "README.md" }).click();
  await expect(editor).toContainText("# Sample Project");
});

test("project close and workspace replacement confirm dirty buffers, and save checks base version", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.pickFolderResult = "/tmp/wallet";
    t.conflictOnce = true;
    t.onWriteFile = (args: any) => {
      if (t.conflictOnce && args.expectedSha256) {
        t.conflictOnce = false;
        throw new Error(
          "CONFLICT: File has changed on disk since you opened it.",
        );
      }
      return null;
    };
  });
  await page.goto("/");

  // Open project B as a second tab and dirty alpha.ts inside project B.
  await page.getByRole("button", { name: "Open another project in a new tab" }).click();
  await page.locator(".tree-row", { hasText: "alpha.ts" }).click();
  const editor = page.locator(".cm-content");
  await editor.click();
  await page.keyboard.type("unsaved ");
  await expect(page.locator(".editor-dirty")).toBeVisible();

  // Attempting to close project B tab prompts about unsaved edits; cancel preserves the draft.
  await page.getByRole("button", { name: "Close wallet" }).click();
  const closeDialog = page.getByRole("alertdialog");
  await expect(closeDialog).toContainText("unsaved edits");
  await closeDialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("tab", { name: "wallet" })).toBeVisible();
  await expect(editor).toContainText("unsaved ");

  // Attempting to replace the workspace via recent project also warns about unsaved edits.
  await page.locator(".workspace-button").click();
  await page.getByRole("menuitem", { name: /coinswap/ }).click();
  const switchDialog = page.getByRole("alertdialog");
  await expect(switchDialog).toContainText("unsaved edits");
  await switchDialog.getByRole("button", { name: "Cancel" }).click();
  await expect(editor).toContainText("unsaved ");

  // Saving when disk changed triggers conflict confirmation; cancelling keeps buffer dirty.
  await page.locator(".editor-save").click();
  const conflictDialog = page.getByRole("alertdialog");
  await expect(conflictDialog).toContainText("modified on disk");
  await conflictDialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.locator(".editor-dirty")).toBeVisible();

  // Re-trigger conflict and confirm overwrite -> retries write_file without expectedSha256.
  await page.evaluate(() => {
    (window as any).__test.conflictOnce = true;
  });
  await page.locator(".editor-save").click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Overwrite file" })
    .click();
  await expect(page.locator(".editor-dirty")).toHaveCount(0);
  const writes = await calls(page, "write_file");
  expect(writes.length).toBe(3);
  expect(writes[0].args.expectedSha256).toBeTruthy();
  expect(writes[2].args.expectedSha256).toBeUndefined();
});

test("amend shortcut runs amend, preserves form on error, clears on success, and scopes per project", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.pickFolderResult = "/tmp/wallet";
    t.failAmendOnce = true;
    t.onGitAction = (args: any) => {
      if (args.action === "amend" && t.failAmendOnce) {
        t.failAmendOnce = false;
        throw new Error("amend rejected by hook");
      }
      return "";
    };
  });
  await page.goto("/");

  const commitBox = page.locator("#commit");
  const amendCheck = page.locator(".amend-check input[type=checkbox]");
  await commitBox.fill("fix: tighten commit flow");
  await amendCheck.check();

  // Cmd+Enter with Amend checked must invoke action:"amend", NOT "commit".
  await commitBox.press("Meta+Enter");
  await expect
    .poll(async () => (await calls(page, "git_action")).length)
    .toBe(1);
  expect((await calls(page, "git_action"))[0].args.action).toBe("amend");

  // Because the first amend failed, checkbox stays checked and message stays populated.
  await expect(amendCheck).toBeChecked();
  await expect(commitBox).toHaveValue("fix: tighten commit flow");

  // Switching to a second project tab has its own independent (unchecked) amend state.
  await page.getByRole("button", { name: "Open another project in a new tab" }).click();
  await expect(amendCheck).not.toBeChecked();

  // Switch back to sample -> amend is still checked; pressing Cmd+Enter succeeds and clears both.
  await page.getByRole("tab", { name: "sample" }).click();
  await expect(amendCheck).toBeChecked();
  await commitBox.press("Meta+Enter");
  await expect(amendCheck).not.toBeChecked();
  await expect(commitBox).toHaveValue("");
});

test("runtime listener survives mounting a second subscriber before listener resolves", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.onListen = (args: any) => {
      if (args.event === "runtime-status") {
        return new Promise<void>((resolve) => window.setTimeout(resolve, 40));
      }
    };
  });
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("sample");

  // Open a Local chat tab so both RuntimeFooter and ChatPanel subscribe to useRuntime() concurrently.
  await page.keyboard.press("Meta+n");
  await page.waitForTimeout(80);

  // Emit a live runtime-status event; footer chip must reflect it.
  await page.evaluate(() => {
    (window as any).__test.emit("runtime-status", {
      state: "ready",
      model: "/models/Qwen3.5-9B.gguf",
      memoryBytes: 4 * 1024 ** 3,
    });
  });
  await expect(page.locator(".runtime-chip")).toContainText("Qwen3.5-9B");
});

test("search disables stale actions, jumps to match line, and adds matches to a chat of the current project", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.pickFolderResult = "/tmp/wallet";
    t.pendingSearch = null as null | ((rows: any[]) => void);
    t.onReadFile = () => "line 1\nline 2\nline 3 match here\nline 4\n";
    t.onSearchFiles = (args: any) => {
      if (args.query === "first") {
        return [
          { path: "alpha.ts", line: 3, text: "line 3 match here" },
        ];
      }
      return new Promise<any[]>((resolve) => {
        t.pendingSearch = resolve;
      });
    };
  });
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("sample");

  // Open search sidebar and run first query.
  await page.keyboard.press("Meta+Shift+f");
  const modal = page.getByRole("region", { name: "Search in files" });
  const input = modal.locator("input");
  await input.fill("first");
  const askBtn = modal.getByRole("button", { name: "Add to chat" });
  await expect(askBtn).toBeEnabled();

  // Type a replacement query -> Add to chat and result rows become disabled while stale.
  await input.fill("second");
  await expect(askBtn).toBeDisabled();
  await expect(modal.locator(".search-row").first()).toBeDisabled();

  // Wait for the debounced search request to start, then resolve it and click the match.
  await expect
    .poll(() =>
      page.evaluate(() => Boolean((window as any).__test.pendingSearch)),
    )
    .toBe(true);
  await page.evaluate(() => {
    (window as any).__test.pendingSearch?.([
      { path: "alpha.ts", line: 3, text: "line 3 match here" },
    ]);
  });
  await expect(askBtn).toBeEnabled();
  await modal.locator(".search-row").first().click();
  await expect(page.locator(".editor-meta")).toContainText("Ln 3, Col 1");

  // Open project B, close its default chat tab and open a terminal-mode agent tab so active tab is a terminal.
  await page
    .getByRole("button", { name: "Open another project in a new tab" })
    .click();
  await expect(page.getByRole("tab", { name: "wallet" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await page.locator(".agent-tab button[title='Close agent tab']").first().click();
  await page.locator(".new-agent > button").click();
  await page.getByRole("button", { name: "Claude in terminal" }).click();

  // Search in project B and click Add to chat -> must create/use a chat in project B, NOT jump to project A.
  await page.keyboard.press("Meta+Shift+f");
  const modalB = page.getByRole("region", { name: "Search in files" });
  await modalB.locator("input").fill("first");
  const askBtnB = modalB.getByRole("button", { name: "Add to chat" });
  await expect(askBtnB).toBeEnabled();
  await askBtnB.click();

  // Project B remains selected, and the prompt was inserted into project B's chat composer.
  await expect(page.getByRole("tab", { name: "wallet" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(
    page.locator(".local-live:visible textarea").first(),
  ).toHaveValue(/Search results for `first`:/);
});

test("secondary projects persist workspace state and reject stale git status responses", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.pickFolderResult = "/tmp/wallet";
    t.slowSampleStatus = [] as ((raw: string) => void)[];
    t.onGitStatus = (args: any) => {
      if (args.projectPath === "/tmp/sample") {
        return new Promise<string>((resolve) => {
          t.slowSampleStatus.push(resolve);
        });
      }
      return "## feat-wallet\0 M alpha.ts\0";
    };
  });
  await page.goto("/");

  // Open secondary project /tmp/wallet while /tmp/sample's git_status is still pending.
  await page.getByRole("button", { name: "Open another project in a new tab" }).click();
  await expect(page.locator(".branch-btn")).toContainText("feat-wallet");

  // Resolve the stale /tmp/sample git_status response -> must NOT overwrite feat-wallet!
  await page.evaluate(() => {
    for (const resolve of (window as any).__test.slowSampleStatus) {
      resolve("## stale-sample\0");
    }
  });
  await page.waitForTimeout(50);
  await expect(page.locator(".branch-btn")).toContainText("feat-wallet");

  // Open a file in the secondary project (/tmp/wallet), then switch back to sample.
  await page.locator(".tree-row", { hasText: "alpha.ts" }).click();
  await expect(page.locator(".editor-path")).toHaveText("alpha.ts");
  await page.getByRole("tab", { name: "sample" }).click();

  // Workspace state for the secondary project must have been persisted.
  await expect
    .poll(() =>
      page.evaluate(() => (window as any).__test.saved["/tmp/wallet"]),
    )
    .toBeTruthy();
  const savedWallet = await page.evaluate(
    () => (window as any).__test.saved["/tmp/wallet"],
  );
  expect(savedWallet.viewers.some((v: any) => v.path === "alpha.ts")).toBe(
    true,
  );
});
