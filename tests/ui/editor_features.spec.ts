import { test, expect } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

test.beforeEach(async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const w = window as any;
    const files: Record<string, string> = {
      "main.ts":
        "function first() {\n  return [foo(1)];\n}\n" +
        "// text\n".repeat(150) +
        "function second() {}",
      "README.md":
        "# Example\n\n- [x] ready\n\n[Source](./main.ts)\n\n![Logo](./logo.png)\n\n```mermaid\nflowchart LR\nA --> B\n```",
    };
    w.__test.onListFiles = () =>
      Object.keys(files).map((path) => ({
        name: path,
        path,
        directory: false,
      }));
    w.__test.onReadFile = ({ path }: { path: string }) => files[path];
    const api = w.__TAURI_INTERNALS__,
      invoke = api.invoke;
    api.invoke = async (cmd: string, args: any) => {
      if (cmd === "editor_head")
        return files[args.path].replace("foo(1)", "foo(2)");
      if (cmd === "preview_image")
        return "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
      if (cmd === "chat_send" && args.text.includes("replacement text")) {
        const send = (event: any) =>
          w.__test.emit("chat-event", { session: args.id, event });
        send({ type: "delta", text: "function updated() {" });
        send({ type: "turn_end" });
        return null;
      }
      return invoke(cmd, args);
    };
  });
  await page.goto("/");
});
test("file outline, cursor, scroll, wrapping, focus and syntax markers", async ({
  page,
}) => {
  await page.locator(".tree-row", { hasText: "main.ts" }).click();
  await expect(page.locator(".change-mark.modified")).toBeVisible();
  await expect(
    page.locator(".cm-line span[style*=color]").first(),
  ).toBeVisible();
  await page.getByTitle("Wrap lines (⌥Z)").click();
  await expect(page.locator(".cm-content")).toHaveClass(/cm-lineWrapping/);
  await page.keyboard.press("Meta+=");
  await expect(page.locator(".cm-content")).toHaveCSS("font-size", "14px");
  await page.keyboard.press("Meta+Shift+m");
  await expect(page.locator(".tree-row").first()).toBeHidden();
  await page.keyboard.press("Meta+Shift+m");
  await page.getByTitle("File outline").click();
  await page.locator(".editor-menu button", { hasText: "second" }).click();
  await expect(page.locator(".editor-meta")).toContainText("Ln 154");
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  await page.locator(".tree-row", { hasText: "README.md" }).click();
  await page
    .locator(".document-tab")
    .getByTitle("main.ts", { exact: true })
    .click();
  await expect(page.locator(".editor-meta")).toContainText("Ln 154");
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
});
test("live split preview, task list, project image, diagram and relative link", async ({
  page,
}) => {
  await page.locator(".tree-row", { hasText: "README.md" }).click();
  await page.getByRole("button", { name: "Split", exact: true }).click();
  const preview = page.locator(".editor-preview");
  await expect(preview.getByRole("checkbox")).toBeChecked();
  await expect(preview.getByAltText("Logo")).toBeVisible();
  await page.locator(".cm-content").focus();
  await page.keyboard.insertText("# Live\n\n");
  await expect(preview.getByRole("heading", { name: "Live" })).toBeVisible();
  await expect(preview.getByAltText("Mermaid diagram")).toBeVisible({
    timeout: 15000,
  });
  await expect
    .poll(() =>
      preview
        .getByAltText("Mermaid diagram")
        .evaluate((img: HTMLImageElement) => img.naturalWidth),
    )
    .toBeGreaterThan(1);
  await preview.getByRole("link", { name: "Source" }).click();
  await expect(page.locator(".editor-path")).toHaveText("main.ts");
});
test("inline edit is reviewed and applied without saving", async ({ page }) => {
  await page.locator(".tree-row", { hasText: "main.ts" }).click();
  await page.locator(".cm-content").focus();
  await page.keyboard.press("Meta+i");
  await page.getByPlaceholder("Describe the edit…").fill("rename to updated");
  await page.getByText("Suggest edit").click();
  await expect(page.locator(".inline-edit .after")).toContainText("updated");
  await expect(page.locator(".cm-content")).toContainText("first");
  await page.getByText("Apply to draft").click();
  await expect(page.locator(".cm-content")).toContainText("updated");
  await expect(page.locator(".change-mark.agent")).toBeVisible();
  expect(await calls(page, "write_file")).toHaveLength(0);
});

test("Explain asks right away, and Add to chat only adds the selected code", async ({
  page,
}) => {
  await page.locator(".tree-row", { hasText: "README.md" }).click();
  await page.getByTitle("Browse sibling files").click();
  await page.locator(".editor-menu button", { hasText: "main.ts" }).click();
  await page.locator(".cm-content").focus();
  await page.keyboard.press("Shift+ArrowRight");
  await page.getByRole("button", { name: "Add to chat" }).click();
  await expect(
    page.locator(".local-live:visible textarea[aria-label='Message']").first(),
  ).toHaveValue(/^`@.*main\.ts` \(L1\):\n```/);
  expect(await calls(page, "chat_send")).toHaveLength(0);
  await page.locator(".document-tab").getByText("main.ts").click();
  await page.locator(".cm-content").focus();
  await page.keyboard.press("Shift+ArrowRight");
  await page.getByRole("button", { name: "Explain" }).click();
  await expect
    .poll(async () => (await calls(page, "chat_send"))[0]?.args.text)
    .toMatch(/^Explain this selection.*main\.ts.*L1/);
});
