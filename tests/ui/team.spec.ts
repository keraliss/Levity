import { test, expect } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

test("Solo applies to one message and restores the project team", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  const team = page.getByRole("button", { name: "Team Mode", exact: true });
  await team.click();
  await page.getByRole("checkbox", { name: /Claude/ }).check();
  await page.getByLabel("Team strategy").selectOption("economy");
  await page.getByLabel("Solo for next message").check();
  await team.click();
  const input = page.getByRole("textbox", { name: "Message", exact: true });
  for (const [index, helpers] of [[], ["claude"]].entries()) {
    await input.fill("hi " + index);
    await input.press("Enter");
    await expect
      .poll(async () => (await calls(page, "chat_send"))[index]?.args.team)
      .toEqual({ mode: "economy", helpers });
  }
});
