import { expect, test } from "@playwright/test";
import { mockDesktop } from "./mock";

test.beforeEach(async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    const files: Record<string, string> = {
      "build.sh":
        '#!/usr/bin/env bash\n# build\nif true; then\n  echo "hello $USER"\nfi',
      "Cargo.toml": '[package]\nname = "levity"\nversion = "1"',
      "README.md": "# Overview\n\n**Hello**",
    };
    t.onListFiles = () =>
      Object.keys(files).map((path) => ({
        name: path,
        path,
        directory: false,
      }));
    t.onReadFile = ({ path }: { path: string }) => files[path];
  });
  await page.goto("/");
});

test("shell and config syntax colors and persistent editor size", async ({
  page,
}) => {
  const open = (name: string) =>
    page.locator(".tree-row", { hasText: name }).click();
  const colors = () =>
    page
      .locator(".cm-line span")
      .evaluateAll(
        (nodes) => new Set(nodes.map((n) => getComputedStyle(n).color)).size,
      );
  await open("build.sh");
  await expect.poll(colors).toBeGreaterThanOrEqual(4);
  await expect(page.locator(".cm-line span", { hasText: "$USER" })).toHaveCSS(
    "color",
    "rgb(97, 175, 239)",
  );
  await page.getByTitle("Increase font size").click();
  await expect(page.locator(".cm-content")).toHaveCSS("font-size", "14px");
  await open("Cargo.toml");
  await expect.poll(colors).toBeGreaterThanOrEqual(2);
  await expect(page.locator(".cm-content")).toHaveCSS("font-size", "14px");
  await page.getByTitle("Decrease font size").click();
  await expect(page.locator(".cm-content")).toHaveCSS("font-size", "13px");
});

test("Markdown preview renders the draft and preserves undo", async ({
  page,
}) => {
  await page.locator(".tree-row", { hasText: "README.md" }).click();
  const editor = page.locator(".cm-content");
  await editor.focus();
  await page.keyboard.insertText("# Draft\n\n");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  const preview = page.locator(".editor-preview");
  await expect(preview.getByRole("heading", { name: "Draft" })).toBeVisible();
  await expect(preview.locator("strong")).toHaveText("Hello");
  await expect(editor).toBeHidden();
  await page.getByTitle("Increase font size").click();
  await expect(preview).toHaveCSS("font-size", "14px");
  await page.getByRole("button", { name: "Code", exact: true }).click();
  await expect(editor).toContainText("# Draft");
  await editor.focus();
  await page.keyboard.press("ControlOrMeta+z");
  await expect(editor).not.toContainText("Draft");
  await expect(editor).toContainText("# Overview");
});
