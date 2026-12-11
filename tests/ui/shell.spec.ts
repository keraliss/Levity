import { test, expect } from "@playwright/test";
test("dark shell, docking, terminal visibility and agent tabs", async ({
  page,
}) => {
  await page.goto("/");
  await expect(
    page.getByRole("heading", { name: "Room to build." }),
  ).toBeVisible();
  await expect(page.getByText("Ready to start")).toBeVisible();
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  await expect(
    page.getByRole("button", { name: "Codex 1", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Layout settings" }).click();
  await page
    .getByRole("combobox", { name: "files panel side" })
    .selectOption("right");
  await page.keyboard.press("Escape");
  await expect(
    page.locator("aside").last().getByText("FILES", { exact: true }),
  ).toBeVisible();
  await page.reload();
  await expect(
    page.locator("aside").last().getByText("FILES", { exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Hide terminal" }).click();
  await expect(
    page.getByText("Open a local folder to start your shell."),
  ).not.toBeVisible();
  await page
    .getByRole("button", { name: "Toggle terminal", exact: true })
    .click();
  await expect(
    page.getByText("Open a local folder to start your shell."),
  ).toBeVisible();
  await page.screenshot({ path: "test-results/levity-shell.png" });
});
test("browser preview explains local access requirement", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Open your project" }).click();
  await expect(page.getByRole("alert")).toContainText("Open the desktop app");
});
