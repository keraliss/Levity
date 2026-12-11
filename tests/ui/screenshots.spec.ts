import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

// Visual check only: `LEVITY_SHOTS=<dir> npx playwright test screenshots`.
const dir = process.env.LEVITY_SHOTS;
test.skip(!dir, "set LEVITY_SHOTS to a folder to take screenshots");

const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });
const shot = (page: Page, name: string) =>
  page.screenshot({ path: `${dir}/v4-${name}.png` });

async function newLocal(page: Page) {
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: /^New Local/ }).click();
  await expect(page.getByLabel("Model", { exact: true })).toContainText(
    "Qwen3.5",
  );
}

test("screenshots", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("Use a subagent to find where the config is loaded");
  await message(page).press("Enter");
  await expect(page.locator(".msg-assistant").last()).toContainText(
    "loaded in",
  );
  await page.locator(".tool-row.subagent .tool-toggle").first().click();
  await page
    .locator(".tool-row.subagent .subagent-calls .tool-toggle")
    .first()
    .click();
  await shot(page, "subagent");

  await newLocal(page);
  await page.evaluate(() => ((window as any).__test.contextTokens = 26000));
  await message(page).fill("Refactor the helper and run the tests");
  await message(page).press("Enter");
  await page.getByRole("button", { name: "Allow" }).click();
  await expect(page.locator(".context-meter:visible")).toBeVisible();
  await message(page).fill("Also update the README");
  await message(page).press("Enter");
  await message(page).fill("then bump the version");
  await message(page).press("Enter");
  await message(page).fill("Then commit with a good message");
  await message(page).press("Enter");
  await expect(page.locator(".queue-chip")).toHaveCount(2);
  await shot(page, "queue");

  await page.getByRole("button", { name: "Allow" }).click();
  await page.getByRole("button", { name: "Allow" }).click();
  await page.getByRole("button", { name: "Allow" }).click();
  await expect(page.locator(".queue-chip")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Send" })).toBeVisible();
  await page.locator(".context-meter:visible").click();
  await shot(page, "context");
  await page.keyboard.press("Escape");
  await page
    .locator(".chat-scroll:visible")
    .click({ position: { x: 5, y: 5 } });

  await message(page).fill("");
  await message(page).pressSequentially("Explain @");
  await expect(page.getByRole("listbox", { name: "Files" })).toBeVisible();
  await shot(page, "mention");
  await message(page).fill("");
  await message(page).pressSequentially("/");
  await expect(page.getByRole("listbox", { name: "Commands" })).toBeVisible();
  await shot(page, "commands");
});

test("screenshots: changes, diff, recents", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("touch alpha.ts");
  await message(page).press("Enter");
  await newLocal(page);
  await message(page).fill("touch alpha.ts");
  await message(page).press("Enter");
  await expect(page.locator(".touch-warn")).toBeVisible();
  await page.locator(".change-row button").first().click();
  await expect(page.locator(".diff-line code.hl").first()).toBeVisible();
  await shot(page, "changes-diff");
});

test("screenshots: welcome recents", async ({ page }) => {
  await mockDesktop(page, false);
  await page.goto("/");
  await expect(page.locator(".welcome-recents")).toBeVisible();
  await shot(page, "welcome");
  await page.locator(".workspace-button").click();
  await shot(page, "folder-menu");
});
