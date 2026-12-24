import { expect, test, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

/** The size is part of the picture, so a test can tell which version is shown. */
const svg = (width: number) =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="40"><rect width="20" height="20" fill="tomato"/></svg>`;

test.beforeEach(async ({ page }) => {
  await mockDesktop(page);
  await page.addInitScript((picture) => {
    const w = window as any;
    w.__test.picture = picture;
    w.__test.onListFiles = () =>
      ["photo.png", "logo.svg", "broken.jpg", "main.ts"].map((path) => ({
        name: path,
        path,
        directory: false,
      }));
    w.__test.onReadFile = ({ path }: any) => {
      if (path.endsWith(".png"))
        throw new Error("Binary files cannot be previewed");
      return path.endsWith(".svg") ? w.__test.picture : "export const a = 1;";
    };
    w.__test.onGitStatus = () => "## main\0 M photo.png\0";
    const api = w.__TAURI_INTERNALS__;
    const invoke = api.invoke;
    api.invoke = async (command: string, args: any) => {
      if (command === "git_file_diff")
        return { path: args.path, status: "binary", hunks: [] };
      if (command !== "preview_image") return invoke(command, args);
      if (w.__test.pictureGone) throw new Error("No such file");
      if (args.path === "broken.jpg") return "data:image/jpeg;base64,YWJj";
      return `data:image/svg+xml;base64,${btoa(w.__test.picture)}`;
    };
  }, svg(60));
  await page.goto("/");
});

const open = (page: Page, name: string) =>
  page.locator(".tree-row", { hasText: name }).click();
const picture = (page: Page) => page.locator(".picture");
const width = (page: Page) =>
  picture(page).evaluate((img: HTMLImageElement) => img.width);

test("a picture opens in a tab with its size, and zooms", async ({ page }) => {
  await open(page, "photo.png");
  await expect(page.locator(".agent-tab.selected")).toContainText("photo.png");
  await expect(page.locator(".image-meta")).toHaveText("60 × 40 · 1 KB");
  await page.getByTitle("Zoom in").click();
  await expect.poll(() => width(page)).toBe(120);
  await expect(page.getByTitle("Fit to view")).toHaveText("200%");
  await picture(page).click();
  await expect(page.getByTitle("Show actual size")).toHaveText("Fit");
  // A picture has no text to edit.
  await expect(page.getByTitle("Edit as text")).toHaveCount(0);
});

test("a picture is loaded again when it changes on disk", async ({ page }) => {
  await open(page, "photo.png");
  await expect(page.locator(".image-meta")).toContainText("60 × 40");
  await page.evaluate((next) => {
    const t = (window as any).__test;
    t.picture = next;
    t.emit("fs-changed", { paths: ["photo.png"], git: false });
  }, svg(90));
  await expect(page.locator(".image-meta")).toContainText("90 × 40");
  await expect(page.locator(".viewer-message")).toHaveCount(0);
});

test("an SVG is a picture first, and can be edited as text", async ({
  page,
}) => {
  await open(page, "logo.svg");
  await expect(picture(page)).toBeVisible();
  await page.getByTitle("Edit as text").click();
  await expect(page.locator(".cm-content")).toContainText("tomato");
  await page.getByTitle("Show as picture").click();
  await expect(picture(page)).toBeVisible();
  await page.getByTitle("Edit as text").click();
  await page.locator(".cm-content").click();
  await page.keyboard.type("x");
  // Unsaved edits stay in sight.
  await expect(page.getByTitle("Show as picture")).toHaveCount(0);
});

test("a broken picture says so, and other files open as before", async ({
  page,
}) => {
  await open(page, "broken.jpg");
  await expect(page.locator(".viewer-message.error")).toContainText(
    "cannot be shown here",
  );
  await open(page, "main.ts");
  await expect(page.locator(".cm-content")).toContainText("export const a");
});

test("a changed picture is shown in its diff", async ({ page }) => {
  await page.locator(".change-row button").first().click();
  await expect(page.locator(".diff-viewer .picture")).toBeVisible();
});

test("the diff of a deleted picture has no error", async ({ page }) => {
  await page.evaluate(() => ((window as any).__test.pictureGone = true));
  await page.locator(".change-row button").first().click();
  await expect(page.locator(".diff-viewer .viewer-message")).toHaveText(
    "Binary file — no text diff to show.",
  );
  await expect(page.locator(".viewer-message.error")).toHaveCount(0);
});
