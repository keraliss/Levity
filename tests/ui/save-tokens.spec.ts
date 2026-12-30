import { test, expect } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

test("saving tokens in long conversations is on and can be switched off", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "Layout settings" }).click();
  await page.getByRole("tab", { name: "Models & agents" }).click();
  const save = page.getByRole("switch", {
    name: "Save tokens in long conversations",
  });
  await expect(save).toBeChecked();
  await save.scrollIntoViewIfNeeded();
  if (process.env.SHOTS)
    await page.screenshot({ path: `${process.env.SHOTS}/save-tokens.png` });
  await save.click();
  await page.getByRole("button", { name: "Save settings" }).click();
  await expect
    .poll(
      async () =>
        (await calls(page, "settings_set")).at(-1)?.args.settings.saveTokens,
    )
    .toBe(false);
});
