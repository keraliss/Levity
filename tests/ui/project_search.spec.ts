import { test, expect } from "@playwright/test";
import { mockDesktop } from "./mock";

test("project search carries over Quick Open text, highlights repeated words and jumps to the column", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.onReadFile = () => "// example\nlet id = id;\n";
    t.onSearchFiles = ({ query, exact }: { query: string; exact: boolean }) =>
      query === "id" && !exact
        ? [
            {
              path: "alpha.ts",
              line: 2,
              text: "let id = id;",
              column: 4,
              highlights: [
                [4, 6],
                [9, 11],
              ],
            },
          ]
        : [];
  });
  await page.goto("/");
  await page.getByRole("tab", { name: "Search" }).click();
  const modal = page.getByRole("region", { name: "Search in files" });
  await expect(modal).toBeVisible();
  await page.keyboard.press("Escape");
  await page.keyboard.press("Meta+p");
  await page.getByRole("textbox", { name: "Find a file" }).fill("id");
  await page.locator(".quick-modal").getByText("Search in files").click();
  await expect(modal.getByRole("textbox")).toHaveValue("id");
  await expect(modal.locator("mark")).toHaveText(["id", "id"]);
  const toggle = modal.getByRole("button", { name: "Exact word" });
  await toggle.click();
  await expect(modal.getByText("No matches found")).toBeVisible();
  await toggle.click();
  await expect(modal.locator(".search-row")).toBeEnabled();
  await page.keyboard.press("Enter");
  await expect(page.locator(".editor-meta")).toContainText("Ln 2, Col 5");
  await modal.locator("mark").last().click();
  await expect(page.locator(".editor-meta")).toContainText("Ln 2, Col 10");
});

test("sidebar keeps grouped matches while navigating across files and tabs", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.addInitScript(() => {
    const t = (window as any).__test;
    t.onReadFile = () => "word\n  word\n";
    t.onSearchFiles = () =>
      ["alpha.ts", "src/beta.ts"].flatMap((path) =>
        [1, 2].map((line) => ({
          path,
          line,
          column: line === 1 ? 0 : 2,
          text: "word",
          highlights: [[0, 4]],
        })),
      );
  });
  await page.goto("/");
  const search = page.getByRole("tab", { name: "Search" });
  await search.click();
  const pane = page
    .locator("aside")
    .first()
    .getByRole("region", { name: "Search in files" });
  await pane.locator("input").fill("word");
  await expect(pane.locator("summary")).toHaveCount(2);
  await expect(pane).toContainText("4 matching lines in 2 files");
  const rows = pane.locator(".search-row");
  for (const [index, path] of [
    [0, "alpha.ts"],
    [1, "alpha.ts"],
    [3, "src/beta.ts"],
  ] as const) {
    await rows.nth(index).click();
    await expect(page.locator(".editor-path:visible")).toHaveText(path);
    await expect(page.locator(".editor-meta:visible")).toContainText(
      index ? "Ln 2, Col 3" : "Ln 1, Col 1",
    );
    await expect(rows.nth(index)).toHaveAttribute("aria-current", "true");
  }
  await page.getByRole("tab", { name: "Files", exact: true }).click();
  await expect(pane).toBeHidden();
  await search.click();
  await expect(rows).toHaveCount(4);
  await expect(pane.locator("input")).toHaveValue("word");
});
