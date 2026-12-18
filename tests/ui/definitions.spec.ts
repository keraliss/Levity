import { test, expect, type Page } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

async function open(page: Page, files: Record<string, string>) {
  await mockDesktop(page);
  await page.addInitScript((files) => {
    const t = (window as any).__test;
    t.onListFiles = () =>
      Object.keys(files).map((path) => ({
        path,
        name: path,
        directory: false,
      }));
    t.onReadFile = ({ path }: { path: string }) => files[path];
    t.onSearchFiles = ({ query }: { query: string }) =>
      Object.entries(files)
        .filter(([, text]) => text.includes(query))
        .map(([path, text]) => ({ path, line: 1, text }));
  }, files);
  await page.goto("/");
  await page.locator(".tree-row").first().click();
  await expect(page.locator(".cm-line span").first()).toBeVisible();
}
test("Command-click picks the nearest Rust binding, then back returns to the use", async ({
  page,
}) => {
  await open(page, {
    "main.rs":
      "fn run() {\n let size = 1;\n {\n  let size = 2;\n  print(size);\n }\n}",
  });
  const usage = page
    .locator(".cm-line")
    .nth(4)
    .getByText("size", { exact: true });
  await usage.hover({ modifiers: ["Meta"] });
  await usage.click({ modifiers: ["Meta"] });
  await expect(page.locator(".editor-meta")).toContainText("Ln 4, Col 7");
  await page.getByTitle(/Go back/).click();
  await expect(page.locator(".editor-meta")).toContainText("Ln 5, Col 9");
  expect(await calls(page, "search_files")).toHaveLength(0);
});
test("Ctrl-click resolves an aliased import, preserving the unsaved source", async ({
  page,
}) => {
  await open(page, {
    "main.ts": 'import { total as sum } from "./math";\nsum(5);',
    "other.ts": "export function total() {}",
    "math.ts": "// total\nexport function total(x:number){return x;}",
  });
  await page.locator(".cm-content").focus();
  await page.keyboard.insertText("// draft\n");
  await page
    .locator(".cm-line")
    .last()
    .getByText("sum", { exact: true })
    .click({ modifiers: ["Control"] });
  await expect(page.locator(".editor-path")).toHaveText("math.ts");
  await expect(page.locator(".editor-meta")).toContainText("Ln 2, Col 17");
  await page.keyboard.press("Control+-");
  await expect(page.locator(".editor-path")).toHaveText("main.ts");
  await expect(page.locator(".cm-content")).toContainText("// draft");
  await expect(page.locator(".editor-meta")).toContainText("Ln 3, Col 1");
});
test("F12 offers competing definitions and skips comments", async ({
  page,
}) => {
  await open(page, {
    "main.rs": "pub fn run() { build(); }",
    "a.rs": "fn build() {}",
    "b.rs": "// fn build()\npub fn build() {}",
    "c.rs": "// fn build() {}",
  });
  await page.locator(".cm-line").getByText("build", { exact: true }).click();
  await page.keyboard.press("F12");
  await expect(page.locator(".definition-results > button")).toHaveCount(2);
  await page.locator(".definition-results button", { hasText: "b.rs" }).click();
  await expect(page.locator(".editor-meta")).toContainText("Ln 2, Col 8");
});
test("F12 navigates a shell expansion to its assignment", async ({ page }) => {
  await open(page, { "build.sh": 'TARGET=mac\necho "$TARGET"' });
  await page
    .locator(".cm-line")
    .last()
    .getByText("$TARGET", { exact: true })
    .click();
  await page.keyboard.press("F12");
  await expect(page.locator(".editor-meta")).toContainText("Ln 1, Col 1");
});

test("F12 follows Rust module aliases without picking a local variable in a different function", async ({
  page,
}) => {
  await open(page, {
    "main.rs":
      "use crate::math::total as sum;\nfn other(){ let sum=0; }\nfn run(){ sum(); }",
    "src/extra.rs": "fn total() {}",
    "src/math.rs": "pub fn total() {}",
  });
  await page
    .locator(".cm-line")
    .last()
    .getByText("sum", { exact: true })
    .click();
  await page.keyboard.press("F12");
  await expect(page.locator(".editor-path")).toHaveText("src/math.rs");
});
test("missing symbols can be dismissed without closing the file", async ({
  page,
}) => {
  await open(page, { "main.py": "print(unknown)" });
  await page.locator(".cm-line").getByText("unknown", { exact: true }).click();
  await page.keyboard.press("F12");
  await expect(page.locator(".definition-results")).toContainText(
    "No definition found for unknown",
  );
  await page.keyboard.press("Escape");
  await expect(page.locator(".definition-results")).toHaveCount(0);
  await expect(page.locator(".editor-path")).toHaveText("main.py");
});
